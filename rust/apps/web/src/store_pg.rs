//! 値段の置き場の本物（Postgres の `metal_price_daily`）。Python の `webapp/snapshot_service.py` の
//! `load_latest_rows`・`load_history`・`load_earliest_snapshot_date`。計画の 1.7 と 4.3。
//!
//! - numeric（値段と前日差。numeric(18,4)）は SQL で `::text` にして読む。Postgres の numeric の文字は桁を保つので、
//!   Python（asyncpg が読んだ Decimal を `str()` にしたもの）と同じ `21345.6789`・`7123.0000` になる。履歴は Python と
//!   同じく、その文字から最も近い float にする（`float(Decimal)`）
//! - 日付は `to_char(…, 'YYYY-MM-DD')` で読み、日付の引数は文字で渡して SQL で `date` にする（sqlx の chrono の
//!   機能を足さないため。`to_char` は接続の DateStyle に左右されない）
//! - 履歴の並びは日付の昇順（Python の `order_by(snapshot_date.asc())`）。同じ日の中の並びは Python では決まって
//!   いないので、ここでは `id`（入れた順）で決める。答えの形（金属ごとの並び）に効くのは、表にだけある金属が
//!   同じ日に初めて 2 つ以上出てくるときだけ
//! - 読めなかったら拾えなかった例外（500）。Python の API も、DB の誤りは素の 500（自己修復は定期の仕事だけ）
//!
//! 突き合わせは基準 `store_pg`（空の Postgres に Alembic で表を作り、行を入れて Python の 3 つを呼んだ答え）。

use chrono::NaiveDate;
use serde_json::Value;
use sqlx::PgPool;

use crate::dates::{iso, minus_days};
use crate::errors::Crash;
use crate::metals::METALS;
use crate::store::{History, HistoryPoint, LatestRow, LatestRows, PriceStore, StoreFuture};

/// 金属ごとの最大の日付の行（Python の `load_latest_rows`。GROUP BY のサブクエリと JOIN）。
const LATEST_SQL: &str = "SELECT m.metal_key, to_char(m.snapshot_date, 'YYYY-MM-DD'), \
    m.price_per_gram::text, m.delta_from_previous::text \
    FROM metal_price_daily AS m \
    JOIN (SELECT metal_key, max(snapshot_date) AS latest_date \
    FROM metal_price_daily GROUP BY metal_key) AS latest \
    ON m.metal_key = latest.metal_key AND m.snapshot_date = latest.latest_date";
/// 期間の行（Python の `load_history`）。`$1` 始め、`$2` 終わり（どちらも `YYYY-MM-DD` の文字）。
const HISTORY_SQL: &str = "SELECT metal_key, to_char(snapshot_date, 'YYYY-MM-DD'), \
    price_per_gram::text, delta_from_previous::text \
    FROM metal_price_daily \
    WHERE snapshot_date >= $1::date AND snapshot_date <= $2::date \
    ORDER BY snapshot_date ASC, id ASC";
/// いちばん古い日付（Python の `load_earliest_snapshot_date`）。
const EARLIEST_SQL: &str =
    "SELECT to_char(min(snapshot_date), 'YYYY-MM-DD') FROM metal_price_daily";

/// 1 行（金属・日付・値段・前日差。どれも文字）。
type Row = (String, String, String, Option<String>);

/// sqlx の失敗を、拾えなかった例外にする（型の名前は、Python で同じことが起きたときに近いもの。ログにだけ出る）。
pub fn crash_of(error: &sqlx::Error) -> Crash {
    let kind = match error {
        sqlx::Error::Io(_) => "OSError",
        sqlx::Error::PoolTimedOut => "TimeoutError",
        sqlx::Error::Database(_) => "DBAPIError",
        _ => "InterfaceError",
    };
    Crash::new(kind, error.to_string())
}

/// 列の文字が読めなかったとき（Postgres が書いた形なので、ふつうは起きない）。
fn unreadable(what: &str, text: &str, error: impl std::fmt::Display) -> Crash {
    Crash::new(
        "ValueError",
        format!("{what}として読めません（{text:?}）: {error}"),
    )
}

/// `YYYY-MM-DD` の文字（`to_char` が書いたもの）を日付に。
fn date_of(text: &str) -> Result<NaiveDate, Crash> {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").map_err(|e| unreadable("日付", text, e))
}

/// numeric の文字を float に（Python の `float(Decimal)`。どちらも 10 進の文字から最も近い倍精度にする）。
fn float_of(text: &str) -> Result<f64, Crash> {
    text.parse::<f64>().map_err(|e| unreadable("数", text, e))
}

/// Postgres から読む値段の置き場（[`PriceStore`] の本番）。
#[derive(Clone, Debug)]
pub struct PgPriceStore {
    pool: PgPool,
}

impl PgPriceStore {
    /// 作る（つなぐのは最初に読むとき。束は [`crate::db::connect_lazy`]）。
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// `load_latest_rows`。
    pub async fn latest_rows(&self) -> Result<LatestRows, Crash> {
        let rows: Vec<Row> = sqlx::query_as(LATEST_SQL)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| crash_of(&e))?;
        let mut latest = LatestRows::new();
        for (metal_key, date, price, delta) in rows {
            let row = LatestRow {
                snapshot_date: date_of(&date)?,
                price_per_gram: price,
                delta_from_previous: delta,
            };
            latest.insert(metal_key, row);
        }
        Ok(latest)
    }

    /// `load_history(days, end_date=end_date)`。始めは `end_date - (days - 1)` 日（Python の `timedelta` と同じく、
    /// 0001-01-01 より前になるなら `OverflowError`）。
    pub async fn history(&self, days: i64, end_date: NaiveDate) -> Result<History, Crash> {
        let start = minus_days(end_date, days - 1)?;
        let rows: Vec<Row> = sqlx::query_as(HISTORY_SQL)
            .bind(iso(start))
            .bind(iso(end_date))
            .fetch_all(&self.pool)
            .await
            .map_err(|e| crash_of(&e))?;
        let mut history: History = METALS
            .iter()
            .map(|metal| (metal.key.to_string(), Vec::new()))
            .collect();
        for (metal_key, date, price, delta) in rows {
            let point = HistoryPoint {
                date: date_of(&date)?,
                price_per_gram: float_of(&price)?,
                delta_from_previous: delta.as_deref().map(float_of).transpose()?,
            };
            // Python の `history.setdefault(metal_key, []).append(…)`（表にだけある金属は、出てきた順に後ろへ）。
            match history.iter().position(|(key, _)| *key == metal_key) {
                Some(at) => history[at].1.push(point),
                None => history.push((metal_key, vec![point])),
            }
        }
        Ok(history)
    }

    /// `load_earliest_snapshot_date`。
    pub async fn earliest_snapshot_date(&self) -> Result<Option<NaiveDate>, Crash> {
        let earliest: Option<String> = sqlx::query_scalar(EARLIEST_SQL)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| crash_of(&e))?;
        earliest.as_deref().map(date_of).transpose()
    }
}

impl PriceStore for PgPriceStore {
    fn load_latest_rows(&self) -> StoreFuture<'_, LatestRows> {
        Box::pin(self.latest_rows())
    }

    fn load_history(&self, days: i64, end_date: NaiveDate) -> StoreFuture<'_, History> {
        Box::pin(self.history(days, end_date))
    }

    fn load_earliest_snapshot_date(&self) -> StoreFuture<'_, Option<NaiveDate>> {
        Box::pin(self.earliest_snapshot_date())
    }

    fn load_stored_weekly_forecast(&self, days: i64) -> StoreFuture<'_, Option<Value>> {
        Box::pin(crate::forecast::store::load_stored_json(&self.pool, days))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 読む文が Python の snapshot_service.py と同じ表・同じ列・同じ並びを使っていること（片方だけ直すと、基準
    /// `store_pg` でしか気づけない）。
    #[test]
    fn the_queries_follow_snapshot_service() {
        let python = include_str!("../../../../webapp/snapshot_service.py");
        for line in [
            "func.max(MetalPriceDaily.snapshot_date).label(\"latest_date\")",
            ".group_by(MetalPriceDaily.metal_key)",
            "MetalPriceDaily.snapshot_date == latest_date_subq.c.latest_date",
            "MetalPriceDaily.snapshot_date >= start_date,",
            "MetalPriceDaily.snapshot_date <= end,",
            ".order_by(MetalPriceDaily.snapshot_date.asc())",
            "start_date = end - timedelta(days=days - 1)",
            "select(func.min(MetalPriceDaily.snapshot_date))",
        ] {
            assert!(python.contains(line), "{line}");
        }
        let models = include_str!("../../../../webapp/models.py");
        assert!(models.contains("__tablename__ = \"metal_price_daily\""));
        assert!(models.contains("mapped_column(Numeric(18, 4), nullable=False)"));
        assert!(HISTORY_SQL.contains("ORDER BY snapshot_date ASC"));
        assert!(LATEST_SQL.contains("GROUP BY metal_key"));
        assert!(EARLIEST_SQL.contains("min(snapshot_date)"));
    }

    /// numeric の文字は最も近い float に、日付は `YYYY-MM-DD` だけを読むこと。
    #[test]
    fn columns_are_read_like_python() {
        assert_eq!(float_of("21345.6789").unwrap(), 21345.6789);
        assert_eq!(float_of("-123.4500").unwrap(), -123.45);
        assert_eq!(float_of("7123.0000").unwrap(), 7123.0);
        assert!(float_of("").is_err());
        let day = NaiveDate::from_ymd_opt(2026, 11, 27).unwrap();
        assert_eq!(date_of("2026-11-27").unwrap(), day);
        assert_eq!(date_of("27/11/2026").unwrap_err().kind, "ValueError");
        assert_eq!(crash_of(&sqlx::Error::PoolTimedOut).kind, "TimeoutError");
    }
}
