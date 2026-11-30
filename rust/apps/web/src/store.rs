//! 値段の置き場の口（Python の `webapp/snapshot_service.py` の読む関数）。本物（Postgres の `metal_price_daily`）は
//! [`crate::store_pg`]（W3-3）。テストは偽物を差す。どれも差していないときは、まだつながっていない口（[`Unconfigured`]）。
//!
//! W3-1 のあとに足した読み方（`load_history`・`load_earliest_snapshot_date`、W3-6 の予測の
//! `load_stored_weekly_forecast`）は、既定の実装（[`not_connected`] を返す）
//! つきで足した。値段の計算しか使わないテストの偽物を書き直さずに済む。

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use chrono::NaiveDate;
use serde_json::Value;

use crate::errors::Crash;

/// `load_latest_rows` の 1 行（Python の `MetalPriceDaily` の、Web が使う列）。値段と前日差は numeric(18,4) の文字
/// （SQL で `::text` にしたもの。Python の `str(Decimal)` と同じ桁）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LatestRow {
    /// その金属の最新の日付。
    pub snapshot_date: NaiveDate,
    /// 1 グラムあたりの値段。
    pub price_per_gram: String,
    /// 前の日との差（無ければ `None`）。
    pub delta_from_previous: Option<String>,
}

/// 金属の鍵 → 最新の行（Python の `{metal_key: row}`。表に無い金属の鍵が入っていてもよい）。
pub type LatestRows = BTreeMap<String, LatestRow>;

/// `load_history` の 1 日（Python の `{"date", "price_per_gram", "delta_from_previous"}`。値段は `float(Decimal)`）。
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryPoint {
    /// 日付（`snapshot_date`）。
    pub date: NaiveDate,
    /// 1 グラムあたりの値段。
    pub price_per_gram: f64,
    /// 前の日との差（無ければ `None`）。
    pub delta_from_previous: Option<f64>,
}

/// 金属の鍵 → その金属の日次（日付の昇順）。並びは Python の dict と同じ（gold・silver・platinum のあとに、表にだけ
/// ある金属を、出てきた順に）。
pub type History = Vec<(String, Vec<HistoryPoint>)>;

/// 置き場の答えの future。
pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, Crash>> + Send + 'a>>;

/// 値段の置き場。
pub trait PriceStore: Send + Sync {
    /// `load_latest_rows(session)`（金属ごとの最大の日付の行）。
    fn load_latest_rows(&self) -> StoreFuture<'_, LatestRows>;

    /// `load_history(session, days, end_date=end_date)`（`end_date` の `days - 1` 日前から `end_date` までの行）。
    fn load_history(&self, _days: i64, _end_date: NaiveDate) -> StoreFuture<'_, History> {
        Box::pin(async { Err(not_connected()) })
    }

    /// `load_earliest_snapshot_date(session)`（いちばん古い日付。行が無ければ `None`）。
    fn load_earliest_snapshot_date(&self) -> StoreFuture<'_, Option<NaiveDate>> {
        Box::pin(async { Err(not_connected()) })
    }

    /// `load_stored_weekly_forecast(session, days=days)`（保存済みの予測を days 日で切ったもの。無ければ `None`。
    /// W3-6。本物は `crate::forecast::store::load_stored_json`）。
    fn load_stored_weekly_forecast(&self, _days: i64) -> StoreFuture<'_, Option<Value>> {
        Box::pin(async { Err(not_connected()) })
    }
}

/// まだつながっていないときの誤り（呼ばれたら 500。Python なら DB に届かない例外）。
pub fn not_connected() -> Crash {
    Crash::new(
        "RuntimeError",
        "値段の置き場（Postgres）がつながっていません",
    )
}

/// まだつながっていない置き場（読むたびに [`not_connected`]）。
#[derive(Clone, Copy, Debug, Default)]
pub struct Unconfigured;

impl PriceStore for Unconfigured {
    fn load_latest_rows(&self) -> StoreFuture<'_, LatestRows> {
        Box::pin(async { Err(not_connected()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 差していない置き場は、どの読み方でも「つながっていない」（足した読み方は既定の実装のまま）。
    #[tokio::test]
    async fn the_unconfigured_store_refuses_every_read() {
        let store = Unconfigured;
        let day = NaiveDate::from_ymd_opt(2026, 11, 28).unwrap();
        assert_eq!(store.load_latest_rows().await, Err(not_connected()));
        assert_eq!(store.load_history(365, day).await, Err(not_connected()));
        assert_eq!(
            store.load_stored_weekly_forecast(7).await,
            Err(not_connected())
        );
        let earliest = store.load_earliest_snapshot_date().await;
        assert_eq!(earliest, Err(not_connected()));
    }
}
