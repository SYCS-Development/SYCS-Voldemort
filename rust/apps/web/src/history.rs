//! 値段の履歴の API（`GET /api/prices/history`）。Python の `webapp/app.py` の `price_history`。計画の 2.。
//!
//! - 入力（FastAPI の `Query`。検証は書いた順に `days`・`all`・`start`・`end`。422 は最初の誤り）:
//!   `days` int 7〜3650（既定 365）・`all` bool（既定 false）・`start`・`end` date（既定なし。[`crate::dates`]）
//! - **範囲**（[`custom_range`]・[`preset_range`]）: `start` か `end` があれば任意の範囲（`days`・`all` は範囲に効かない。
//!   ただし `days` の検証は効く）。無ければ今日（JST）までの `days` 日。`all` なら最古の行から今日まで（7〜3650 日に
//!   丸める。最古の行が無ければ `days` のまま）
//! - 呼ぶ順（基準の「呼び出し」が見ている）: `all` で任意の範囲でないときだけ、**キャッシュを見る前に**
//!   `load_earliest_snapshot_date`。キャッシュに無ければ `load_history(days, end_date=範囲の終わり)` →
//!   最新の値段（[`crate::prices::latest_prices`]。こちらのキャッシュに無ければ `load_latest_rows`）
//! - キャッシュ（`history:<今日>:<custom:<始め>:<終わり>｜all｜<日数>>`。期限 20 秒）。鍵は `all` を区別しないものが
//!   あるので、`all=true` の任意の範囲のあとの `all=false` の同じ範囲は、1 回目の答え（`all_time` が true）を返す
//!   （Python のまま。基準 `custom_key_ignores_all`）
//! - 答え: `timezone`・`snapshot_policy`・`range_start`・`range_end`・`days`・`all_time`・`custom_range`・`metals`
//!   （金属ごとの日次。値段は float）・`latest`（最新の値段を float にしたもの。[`crate::prices::public_latest`]）
//!
//! Python と違うところ: 値段に NaN が入っていると、Python は答えをキャッシュに入れてから JSON にできずに 500 にする
//! （次の要求もキャッシュから読んで 500）。Rust はキャッシュに入れる前に 500 にする（次の要求は読み直す）。NaN は
//! numeric の列に入れない限り出てこない。

use std::sync::Arc;

use chrono::NaiveDate;
use serde_json::{Map, Value, json};
use sycs_core::python_json::finite_float;
use sycs_web::reply::Reply;

use crate::app::{Req, WebApp};
use crate::dates::{iso, minus_days};
use crate::errors::{Crash, Failure};
use crate::params::{self, Field, IntBounds};
use crate::prices::{latest_prices, public_latest};
use crate::security::cache_control;
use crate::store::History;

/// `days` の既定（`Query(default=365)`）。
pub const DEFAULT_DAYS: i64 = 365;
/// `days` の下限（`ge=7`）。`all` の日数もこれより短くしない。
pub const MIN_DAYS: i64 = 7;
/// `days` の上限（`le=3650`）。`all` の日数もこれより長くしない。
pub const MAX_DAYS: i64 = 3650;
/// 終わりだけの任意の範囲の長さ（終わりの 364 日前から）。
pub const CUSTOM_DEFAULT_SPAN: i64 = 364;
/// 任意の範囲の長さの上限（始めは終わりの 3649 日前より前にしない）。
pub const CUSTOM_MAX_SPAN: i64 = 3649;

/// 読む範囲（始め・終わり・日数）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    /// 始め（`range_start`）。
    pub start: NaiveDate,
    /// 終わり（`range_end`。`load_history` の `end_date`）。
    pub end: NaiveDate,
    /// 日数（`days`。`load_history` に渡す数）。
    pub days: i64,
}

/// 任意の範囲（`start` か `end` があるとき）。未来の日は今日にし、逆なら入れ替え、長すぎれば始めを詰める。
/// Python の `date - timedelta` が 0001-01-01 より前になるときは `OverflowError`（500）。
pub fn custom_range(
    today: NaiveDate,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
) -> Result<Range, Crash> {
    let mut range_end = end.map_or(today, |end| end.min(today));
    let mut range_start = match start {
        Some(start) => start,
        None => minus_days(range_end, CUSTOM_DEFAULT_SPAN)?,
    };
    if range_start > range_end {
        std::mem::swap(&mut range_start, &mut range_end);
    }
    range_end = range_end.min(today);
    let earliest_allowed = minus_days(range_end, CUSTOM_MAX_SPAN)?;
    if range_start < earliest_allowed {
        range_start = earliest_allowed;
    }
    let days = range_end.signed_duration_since(range_start).num_days() + 1;
    Ok(Range {
        start: range_start,
        end: range_end,
        days,
    })
}

/// 日数の範囲（`start` も `end` も無いとき）。`earliest` は `all` のときに読んだ最古の日（読まなかった・行が無ければ
/// `None`。`days` のまま）。
pub fn preset_range(
    today: NaiveDate,
    days: i64,
    earliest: Option<NaiveDate>,
) -> Result<Range, Crash> {
    let days = match earliest {
        Some(earliest) => {
            let span = today.signed_duration_since(earliest).num_days();
            span.saturating_add(1).clamp(MIN_DAYS, MAX_DAYS)
        }
        None => days,
    };
    Ok(Range {
        start: minus_days(today, days - 1)?,
        end: today,
        days,
    })
}

/// `load_history` の答えを JSON に（Python の dict と同じ並び。値段は float、前日差は float か null）。
fn history_json(history: &History) -> Result<Value, Crash> {
    let mut metals = Map::new();
    for (metal, points) in history {
        let mut list = Vec::with_capacity(points.len());
        for point in points {
            let price = float_json(point.price_per_gram)?;
            let delta = match point.delta_from_previous {
                Some(delta) => float_json(delta)?,
                None => Value::Null,
            };
            list.push(json!({
                "date": iso(point.date),
                "price_per_gram": price,
                "delta_from_previous": delta,
            }));
        }
        metals.insert(metal.clone(), Value::Array(list));
    }
    Ok(Value::Object(metals))
}

/// 小数を JSON の数に（NaN・無限大は starlette の `JSONResponse` と同じく 500）。
fn float_json(value: f64) -> Result<Value, Crash> {
    finite_float(value).ok_or_else(|| {
        Crash::new(
            "ValueError",
            "Out of range float values are not JSON compliant",
        )
    })
}

/// `GET /api/prices/history`（Python の `price_history`）。
pub async fn price_history(app: Arc<WebApp>, req: Req) -> Result<Reply, Failure> {
    let query = req.query_params();
    let mut errors = Vec::new();
    let bounds = IntBounds {
        ge: Some(i128::from(MIN_DAYS)),
        le: Some(i128::from(MAX_DAYS)),
    };
    let days = params::int_value(
        &mut errors,
        Field::query("days"),
        query.get("days"),
        Some(i128::from(DEFAULT_DAYS)),
        bounds,
    );
    let all_time = params::bool_value(
        &mut errors,
        Field::query("all"),
        query.get("all"),
        Some(false),
    );
    let start = params::date_value(&mut errors, Field::query("start"), query.get("start"))?;
    let end = params::date_value(&mut errors, Field::query("end"), query.get("end"))?;
    // 範囲の中に収まった `days` は `i64` に入る（入らなければ、上の検証で誤りになっている）。
    let days = days
        .and_then(|days| days.get())
        .and_then(|days| i64::try_from(days).ok());
    let (Some(days), Some(all_time), true) = (days, all_time, errors.is_empty()) else {
        return Err(Failure::Validation(errors));
    };
    let today = app.clock().today_jst();
    let custom = start.is_some() || end.is_some();
    let (range, cache_key) = if custom {
        let range = custom_range(today, start, end)?;
        let key = format!(
            "history:{}:custom:{}:{}",
            iso(today),
            iso(range.start),
            iso(range.end)
        );
        (range, key)
    } else {
        let earliest = if all_time {
            app.prices().load_earliest_snapshot_date().await?
        } else {
            None
        };
        let range = preset_range(today, days, earliest)?;
        let label = if all_time {
            "all".to_string()
        } else {
            range.days.to_string()
        };
        (range, format!("history:{}:{label}", iso(today)))
    };
    let cache = cache_control(app.config().api_response_cache_seconds);
    let headers = [("Cache-Control", cache.as_str())];
    if let Some(cached) = app.caches().history.get(&cache_key).await {
        return Ok(Reply::json_with_headers(200, &cached, &headers));
    }
    let history = app.prices().load_history(range.days, range.end).await?;
    let latest_snapshot = latest_prices(&app).await?;
    let latest = public_latest(&latest_snapshot)?;
    let metals = history_json(&history)?;
    let payload = json!({
        "timezone": "Asia/Tokyo",
        "snapshot_policy": "daily_at_jst_midnight",
        "range_start": iso(range.start),
        "range_end": iso(range.end),
        "days": range.days,
        "all_time": all_time,
        "custom_range": custom,
        "metals": metals,
        "latest": latest,
    });
    app.caches()
        .history
        .set(&cache_key, payload.clone(), None)
        .await;
    Ok(Reply::json_with_headers(200, &payload, &headers))
}

#[cfg(test)]
mod tests {
    use crate::store::HistoryPoint;

    use super::*;

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    fn range(start: &str, end: &str, days: i64) -> Range {
        Range {
            start: day(start),
            end: day(end),
            days,
        }
    }

    /// `"始め..終わり"`（どちらかは空でよい）を、任意の範囲の入力として読む。
    fn optional_pair(text: &str) -> (Option<NaiveDate>, Option<NaiveDate>) {
        let (start, end) = text.split_once("..").unwrap();
        let read = |part: &str| (!part.is_empty()).then(|| day(part));
        (read(start), read(end))
    }

    /// 任意の範囲の丸め（未来の日・逆の順・長すぎる範囲・始めだけ・終わりだけ）が Python と同じこと。
    #[test]
    fn custom_ranges_are_clamped_like_python() {
        let today = day("2026-11-28");
        for (given, want, days) in [
            ("2026-11-01..2026-11-20", "2026-11-01..2026-11-20", 20),
            ("2026-10-01..", "2026-10-01..2026-11-28", 59),
            ("..2026-06-30", "2025-07-01..2026-06-30", 365),
            ("2026-11-01..2027-01-01", "2026-11-01..2026-11-28", 28),
            ("2026-11-20..2026-11-01", "2026-11-01..2026-11-20", 20),
            ("2027-02-01..2026-11-01", "2026-11-01..2026-11-28", 28),
            ("2027-01-01..2027-02-01", "2026-11-28..2026-11-28", 1),
            ("2000-01-01..2026-11-28", "2016-12-01..2026-11-28", 3650),
            ("2016-12-01..", "2016-12-01..2026-11-28", 3650),
            ("0001-01-01..0020-01-01", "0010-01-04..0020-01-01", 3650),
        ] {
            let (start, end) = optional_pair(given);
            let (want_start, want_end) = want.split_once("..").unwrap();
            let got = custom_range(today, start, end).unwrap();
            assert_eq!(got, range(want_start, want_end, days), "{given}");
        }
    }

    /// 0001-01-01 より前を指す引き算は OverflowError（Python は 500）。
    #[test]
    fn ranges_before_year_one_overflow() {
        let today = day("2026-11-28");
        for (start, end) in [(None, "0001-06-30"), (Some("0001-01-01"), "0005-01-01")] {
            let got = custom_range(today, start.map(day), Some(day(end)));
            assert_eq!(got.unwrap_err().kind, "OverflowError", "{start:?} {end}");
        }
    }

    /// 日数の範囲と、最古の日から決める日数（7〜3650 に丸める。未来の最古の日も 7）。
    #[test]
    fn preset_ranges_follow_the_earliest_row() {
        let today = day("2026-11-28");
        let preset = |days: i64, earliest: Option<&str>| {
            preset_range(today, days, earliest.map(day)).unwrap()
        };
        assert_eq!(preset(365, None), range("2025-11-29", "2026-11-28", 365));
        assert_eq!(preset(7, None), range("2026-11-22", "2026-11-28", 7));
        assert_eq!(
            preset(365, Some("2024-01-15")),
            range("2024-01-15", "2026-11-28", 1049)
        );
        assert_eq!(preset(30, Some("2026-11-25")).days, 7);
        assert_eq!(preset(30, Some("2026-12-05")).days, 7);
        assert_eq!(preset(30, Some("2000-01-01")).days, 3650);
        assert_eq!(preset(30, Some("2026-11-22")).days, 7);
        assert_eq!(preset(30, Some("2026-11-21")).days, 8);
    }

    /// 履歴の JSON は並びのまま、値段は repr の小数、前日差の無いものは null。NaN は 500。
    #[test]
    fn history_is_written_in_order() {
        let point = |date: &str, price: f64, delta: Option<f64>| HistoryPoint {
            date: day(date),
            price_per_gram: price,
            delta_from_previous: delta,
        };
        let history: History = vec![
            ("gold".to_string(), vec![point("2026-11-27", 7123.0, None)]),
            ("silver".to_string(), Vec::new()),
            (
                "copper".to_string(),
                vec![point("2026-11-26", 0.0001, Some(-1.5))],
            ),
        ];
        let text = sycs_core::python_json::dumps(
            &history_json(&history).unwrap(),
            sycs_core::python_json::COMPACT,
        );
        assert_eq!(
            text,
            concat!(
                r#"{"gold":[{"date":"2026-11-27","price_per_gram":7123.0,"delta_from_previous":null}],"#,
                r#""silver":[],"#,
                r#""copper":[{"date":"2026-11-26","price_per_gram":0.0001,"delta_from_previous":-1.5}]}"#
            )
        );
        let nan = vec![point("2026-11-27", f64::NAN, None)];
        let broken: History = vec![("gold".to_string(), nan)];
        assert_eq!(history_json(&broken).unwrap_err().kind, "ValueError");
    }
}
