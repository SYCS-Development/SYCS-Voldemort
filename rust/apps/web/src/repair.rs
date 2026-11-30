//! 相場の表の修復（30 分ごと）。Python の `webapp/repair_service.py` の `repair_metalprice_integrity`（と
//! `_missing_today`・`_refill_today`・`_repair_rows`・`_refresh_forecast_if_needed`・`_forecast_has_drift`）。計画の 4.2。
//!
//! 1. 今日（JST）の行が 3 つの金属ぶん揃っていなければ、クールダウン（`METAL_REPAIR_RETRY_COOLDOWN_HOURS`、既定
//!    6 時間。このプロセスの中で、前に取り直しを試みた時刻から）が明けていれば、API から取り直す
//!    （`store_snapshot(今日, skip_if_exists=False)`。取り直しの書き込みはそこで commit する）。試みた時刻は、
//!    取り直しが失敗しても残る（Python と同じ。失敗の繰り返しで無料枠を使い切らない）
//! 2. 全部の行を金属・日付の順に見て、金属のコード（記録する金属だけ）と前日差（1 つ前の行との差。最初の行は
//!    null）を直す（API は呼ばない）
//! 3. 今日の行を数え直す
//! 4. 記録する金属の最新の日付が全部同じなら、保存済みの予測の `as_of_date` と比べ、ずれ（日付が違う・必須の項目が
//!    無い）があるか `force_forecast_refresh` なら予測を作り直す（[`Forecasts`]。差していなければ何もしない）
//! 5. commit（2. の直しは、4. が失敗すると書かれない。Python も、予測の保存の commit より前に失敗すると
//!    rollback する）
//!
//! 突き合わせは基準 `store_pg` の修復の step（空の Postgres に本物の `repair_metalprice_integrity` を回した前後の表と数）。

use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, PoisonError};

use chrono::{NaiveDate, TimeDelta};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use tracing::{debug, info};

use crate::clock::Clock;
use crate::dates::iso;
use crate::ingest::{self, PriceSource, Scaled4, TRACKED};
use crate::jobs::{Forecasts, JobError};
use crate::scheduler::{Jst, isoformat, now_jst};

/// 今日の行の金属（Python の `_missing_today` の `select(MetalPriceDaily).where(snapshot_date == today)`）。
const TODAY_KEYS_SQL: &str =
    "SELECT metal_key FROM metal_price_daily WHERE snapshot_date = ($1)::text::date";
/// 全部の行（Python の `_repair_rows`。金属・日付の順）。
const ALL_ROWS_SQL: &str = "SELECT id, metal_key, metal_code, price_per_gram::text, \
    delta_from_previous::text FROM metal_price_daily ORDER BY metal_key ASC, snapshot_date ASC";
/// 1 行を直す（ORM が変えた列を UPDATE にするのと同じ値になる）。
const FIX_SQL: &str = "UPDATE metal_price_daily SET metal_code = $2, \
    delta_from_previous = ($3)::text::numeric WHERE id = $1";
/// 金属ごとの最新の日付（Python の `load_latest_rows` の日付。`max(snapshot_date)` の行の日付と同じ）。
const LATEST_DATES_SQL: &str = "SELECT metal_key, to_char(max(snapshot_date), 'YYYY-MM-DD') \
    FROM metal_price_daily GROUP BY metal_key";

/// 修復の数（Python の `stats`。ログに残す。並びは Python の辞書と同じ）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RepairStats {
    /// 見た行の数。
    pub rows_scanned: u64,
    /// 直した行の数。
    pub rows_fixed: u64,
    /// 金属のコードを直した数。
    pub metal_code_fixed: u64,
    /// 前日差を直した数。
    pub delta_fixed: u64,
    /// 直す前に、今日の行が無かった金属の数。
    pub missing_today_before: u64,
    /// 直したあとに、今日の行が無い金属の数。
    pub missing_today_after: u64,
    /// 予測を作り直したら 1。
    pub forecast_refreshed: u64,
    /// API からの取り直しを試みたら 1。
    pub missing_data_repair_attempted: u64,
    /// クールダウン中で取り直しを見送ったら 1。
    pub missing_data_repair_skipped_cooldown: u64,
}

impl RepairStats {
    /// Python の `stats` と同じ鍵・同じ並びの JSON（基準と比べる）。
    pub fn to_json(&self) -> Value {
        json!({
            "rows_scanned": self.rows_scanned,
            "rows_fixed": self.rows_fixed,
            "metal_code_fixed": self.metal_code_fixed,
            "delta_fixed": self.delta_fixed,
            "missing_today_before": self.missing_today_before,
            "missing_today_after": self.missing_today_after,
            "forecast_refreshed": self.forecast_refreshed,
            "missing_data_repair_attempted": self.missing_data_repair_attempted,
            "missing_data_repair_skipped_cooldown": self.missing_data_repair_skipped_cooldown,
        })
    }
}

/// 保存済みの予測が、直近の値段と噛み合っていないか（Python の `_forecast_has_drift`）。
///
/// 予測が無い・`as_of_date` が最新の日付と違う（最新の日付が決まるときだけ）・`forecast` が辞書でない・記録する金属の
/// どれかの `daily` が空か無い・最初の日の `date` が文字でない、のどれかなら真。
pub fn forecast_has_drift(payload: Option<&Value>, latest_snapshot_date: Option<&str>) -> bool {
    let Some(payload) = payload.and_then(Value::as_object) else {
        return true;
    };
    if let Some(latest) = latest_snapshot_date.filter(|latest| !latest.is_empty())
        && payload.get("as_of_date").and_then(Value::as_str) != Some(latest)
    {
        return true;
    }
    let Some(forecast) = payload.get("forecast").and_then(Value::as_object) else {
        return true;
    };
    for (key, _) in TRACKED {
        let Some(item) = forecast.get(key).and_then(Value::as_object) else {
            return true;
        };
        let Some(first) = item
            .get("daily")
            .and_then(Value::as_array)
            .and_then(|daily| daily.first())
        else {
            return true;
        };
        if !first.get("date").is_some_and(Value::is_string) {
            return true;
        }
    }
    false
}

/// sqlx の失敗を、定期の仕事の失敗にする。
fn db(error: sqlx::Error) -> JobError {
    JobError::from_sqlx(&error)
}

/// 今日の行が無い、記録する金属の数（Python の `_missing_today`。補完の前後で同じ数え方）。
async fn missing_today(conn: &mut PgConnection, today: NaiveDate) -> Result<u64, JobError> {
    let keys: Vec<String> = sqlx::query_scalar(TODAY_KEYS_SQL)
        .bind(iso(today))
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
    let missing = TRACKED
        .iter()
        .filter(|(key, _)| !keys.iter().any(|present| present == key))
        .count();
    Ok(u64::try_from(missing).unwrap_or(u64::MAX))
}

/// 修復の係（クールダウンの「前に取り直しを試みた時刻」を、このプロセスの中で持つ。Python のモジュールの変数）。
#[derive(Debug)]
pub struct Repairer {
    cooldown: TimeDelta,
    last_attempt: Mutex<Option<Jst>>,
}

impl Repairer {
    /// 作る（クールダウンは時間。`METAL_REPAIR_RETRY_COOLDOWN_HOURS`）。
    pub fn new(cooldown_hours: i64) -> Self {
        Self {
            cooldown: TimeDelta::try_hours(cooldown_hours).unwrap_or(TimeDelta::MAX),
            last_attempt: Mutex::new(None),
        }
    }

    /// 1 回直す（Python の `repair_metalprice_integrity(session, force_forecast_refresh=…)`）。
    pub async fn repair(
        &self,
        pool: &PgPool,
        prices: &dyn PriceSource,
        forecasts: Option<&dyn Forecasts>,
        clock: &dyn Clock,
        force_forecast_refresh: bool,
    ) -> Result<RepairStats, JobError> {
        let today = clock.today_jst();
        let mut stats = RepairStats::default();
        let mut conn = pool.acquire().await.map_err(db)?;
        stats.missing_today_before = missing_today(&mut conn, today).await?;
        drop(conn);
        if stats.missing_today_before > 0 {
            self.refill_today(pool, prices, clock, today, &mut stats)
                .await?;
        }
        let mut tx = pool.begin().await.map_err(db)?;
        repair_rows(&mut tx, &mut stats).await?;
        // 補完のあとに数え直す（前の結果を使い回すと、直ったのに直っていないと記録される）。
        stats.missing_today_after = missing_today(&mut tx, today).await?;
        match forecasts {
            Some(forecasts) => {
                refresh_forecast_if_needed(&mut tx, forecasts, &mut stats, force_forecast_refresh)
                    .await?;
            }
            None => debug!("予測を作り直す口はまだ無い（W3-6 で入る）。修復では予測を見ない。"),
        }
        tx.commit().await.map_err(db)?;
        Ok(stats)
    }

    /// 今日の足りない値段を API から取り直す（Python の `_refill_today`）。クールダウン中なら見送る。
    async fn refill_today(
        &self,
        pool: &PgPool,
        prices: &dyn PriceSource,
        clock: &dyn Clock,
        today: NaiveDate,
        stats: &mut RepairStats,
    ) -> Result<(), JobError> {
        let now = now_jst(clock);
        {
            let mut last = self
                .last_attempt
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(previous) = *last {
                // 明ける時刻が表せないほど先なら、明けていないものとする。
                let until = previous.checked_add_signed(self.cooldown);
                if until.is_none_or(|until| now < until) {
                    stats.missing_data_repair_skipped_cooldown = 1;
                    info!(
                        "本日データ欠損({}件)を検知したがクールダウン中のため再取得をスキップ。次回試行可能: {}",
                        stats.missing_today_before,
                        until.as_ref().map_or_else(|| "-".to_string(), isoformat)
                    );
                    return Ok(());
                }
            }
            *last = Some(now);
        }
        stats.missing_data_repair_attempted = 1;
        ingest::store_snapshot(pool, prices, today, false).await?;
        Ok(())
    }
}

/// 金属のコードと前日差の食い違いを、全部の行について直す（Python の `_repair_rows`。前の値段は金属ごとに持つ）。
async fn repair_rows(conn: &mut PgConnection, stats: &mut RepairStats) -> Result<(), JobError> {
    let rows: Vec<(i32, String, String, String, Option<String>)> = sqlx::query_as(ALL_ROWS_SQL)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
    let mut previous: HashMap<String, Scaled4> = HashMap::new();
    for (id, key, code, price, delta) in rows {
        stats.rows_scanned += 1;
        let mut changed = false;
        let mut fixed_code = code;
        if let Some((_, expected)) = TRACKED.iter().find(|(tracked, _)| *tracked == key)
            && fixed_code != *expected
        {
            fixed_code = (*expected).to_string();
            changed = true;
            stats.metal_code_fixed += 1;
        }
        let price = Scaled4::parse(&price)?;
        let expected_delta = previous.get(&key).map(|before| price.minus(*before));
        let current = delta.as_deref().map(Scaled4::parse).transpose()?;
        if current != expected_delta {
            changed = true;
            stats.delta_fixed += 1;
        }
        previous.insert(key, price);
        if changed {
            stats.rows_fixed += 1;
            sqlx::query(FIX_SQL)
                .bind(id)
                .bind(fixed_code)
                .bind(expected_delta.map(Scaled4::text))
                .execute(&mut *conn)
                .await
                .map_err(db)?;
        }
    }
    Ok(())
}

/// 保存済みの予測が最新の値段と噛み合っていなければ作り直す（Python の `_refresh_forecast_if_needed`）。比べる基準日は、
/// 記録する金属の最新の日付が全部同じときだけ決める。
async fn refresh_forecast_if_needed(
    conn: &mut PgConnection,
    forecasts: &dyn Forecasts,
    stats: &mut RepairStats,
    force_forecast_refresh: bool,
) -> Result<(), JobError> {
    let latest: Vec<(String, String)> = sqlx::query_as(LATEST_DATES_SQL)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
    let dates: BTreeSet<String> = latest
        .into_iter()
        .filter(|(key, _)| TRACKED.iter().any(|(tracked, _)| tracked == key))
        .map(|(_, date)| date)
        .collect();
    let latest_snapshot_date = if dates.len() == 1 {
        dates.into_iter().next()
    } else {
        None
    };
    let payload = forecasts.load_stored(7).await?;
    if force_forecast_refresh
        || forecast_has_drift(payload.as_ref(), latest_snapshot_date.as_deref())
    {
        forecasts.refresh(7).await?;
        stats.forecast_refreshed = 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn daily(date: Value) -> Value {
        json!({"daily": [{"date": date}]})
    }

    fn complete(as_of: &str) -> Value {
        json!({
            "as_of_date": as_of,
            "forecast": {"gold": daily(json!("2027-01-12")), "silver": daily(json!("2027-01-12")),
                         "platinum": daily(json!("2027-01-12"))},
        })
    }

    /// ずれの見方が Python の `_forecast_has_drift` と同じこと。
    #[test]
    fn drift_is_detected_like_python() {
        let latest = Some("2027-01-11");
        assert!(forecast_has_drift(None, latest));
        assert!(!forecast_has_drift(Some(&complete("2027-01-11")), latest));
        assert!(forecast_has_drift(Some(&complete("2027-01-10")), latest));
        // 最新の日付が決まらない（金属でばらけている）ときは、日付では比べない。
        assert!(!forecast_has_drift(Some(&complete("2027-01-10")), None));
        let mut missing = complete("2027-01-11");
        missing["forecast"]
            .as_object_mut()
            .unwrap()
            .remove("platinum");
        assert!(forecast_has_drift(Some(&missing), latest));
        let mut empty = complete("2027-01-11");
        empty["forecast"]["silver"] = json!({"daily": []});
        assert!(forecast_has_drift(Some(&empty), latest));
        let mut not_text = complete("2027-01-11");
        not_text["forecast"]["gold"] = daily(json!(20270112));
        assert!(forecast_has_drift(Some(&not_text), latest));
        assert!(forecast_has_drift(
            Some(&json!({"as_of_date": "2027-01-11"})),
            latest
        ));
        assert!(forecast_has_drift(Some(&json!({})), None));
        let python = include_str!("../../../../webapp/repair_service.py");
        for line in [
            "if latest_snapshot_date_iso and as_of_date != latest_snapshot_date_iso:",
            "if not isinstance(daily, list) or len(daily) == 0:",
            "if not isinstance(first.get(\"date\"), str):",
            "latest_snapshot_date_iso = next(iter(latest_dates)).isoformat() if len(latest_dates) == 1 else None",
            "stmt = select(MetalPriceDaily).order_by(MetalPriceDaily.metal_key.asc(), MetalPriceDaily.snapshot_date.asc())",
            "if cooldown_until is not None and now < cooldown_until:",
        ] {
            assert!(python.contains(line), "{line}");
        }
    }

    /// 数の JSON の鍵と並びが Python の stats と同じこと。
    #[test]
    fn stats_are_written_in_python_order() {
        let stats = RepairStats {
            rows_scanned: 3,
            delta_fixed: 1,
            ..RepairStats::default()
        };
        let keys: Vec<String> = stats
            .to_json()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(
            keys,
            [
                "rows_scanned",
                "rows_fixed",
                "metal_code_fixed",
                "delta_fixed",
                "missing_today_before",
                "missing_today_after",
                "forecast_refreshed",
                "missing_data_repair_attempted",
                "missing_data_repair_skipped_cooldown"
            ]
        );
        assert_eq!(stats.to_json()["rows_scanned"], 3);
    }
}
