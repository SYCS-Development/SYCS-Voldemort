//! 値段の置き場の口（Python の `webapp/snapshot_service.py` の読む関数）。本物（Postgres の `metal_price_daily`）は
//! W3-3 が差す。この塊ではテストの偽物と、まだつながっていない口（[`Unconfigured`]）だけ。
//!
//! W3-3 で `load_history`・`load_earliest_snapshot_date` を足すときは、既定の実装（[`not_connected`] を返す）つきで
//! 足すと、テストの偽物を書き直さずに済む。

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use chrono::NaiveDate;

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

/// 置き場の答えの future。
pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, Crash>> + Send + 'a>>;

/// 値段の置き場。
pub trait PriceStore: Send + Sync {
    /// `load_latest_rows(session)`（金属ごとの最大の日付の行）。
    fn load_latest_rows(&self) -> StoreFuture<'_, LatestRows>;
}

/// まだつながっていないときの誤り（呼ばれたら 500。Python なら DB に届かない例外）。
pub fn not_connected() -> Crash {
    Crash::new(
        "RuntimeError",
        "値段の置き場（Postgres）がまだつながっていません（W3-3 で差す）",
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
