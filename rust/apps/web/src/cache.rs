//! 応答のキャッシュ。一次＝プロセス内、二次＝Valkey。Python の `webapp/cache.py` の `TTLCache` と、`webapp/app.py` の
//! 4 つのキャッシュ（計画の 1.5）。
//!
//! | 名前 | 名前空間 | 期限 | 件数 |
//! |---|---|---|---|
//! | history | `web:history` | `API_RESPONSE_CACHE_SECONDS`（20 秒） | 64 |
//! | latest | `web:latest` | 同上 | 8 |
//! | calculate | `web:calculate` | 同上 | 1024 |
//! | forecast | `web:forecast` | `FORECAST_CACHE_SECONDS`（1800 秒） | 32 |
//!
//! - 読む: 一次を見て（期限が切れていれば取り除く。当たれば「最近使った」側へ）、無ければ二次。二次で見つかれば一次へ
//!   既定の期限で書き戻す
//! - 書く: 一次 → 二次の順（二次を先にすると、Valkey が固まっている間は一次にも入らない）。一次は件数の上限を超えたら、
//!   最後に使われたのが古いものから捨てる（期限切れの掃除は読んだときだけ。件数のゲージは掃除していないものも数える）
//! - 消す: 一次を全部と、二次の名前空間（W3-5 の取り込み・修復のあと）
//!
//! `sycs_core::ttl_cache`（Python の `services/ttl_cache.py`。書くたびに期限切れを掃除する）とは掃除の仕方と期限の
//! 持ち方が違うので、別に写した。

use std::sync::{Arc, Mutex, PoisonError};

use indexmap::IndexMap;
use serde_json::Value;

use crate::clock::Clock;
use crate::shared::SharedCache;

/// 期限と件数の上限がある、2 段のキャッシュ（値は JSON）。
pub struct TtlCache {
    namespace: &'static str,
    default_ttl: u64,
    max_items: usize,
    /// 並びが「最後に使われた順」（先頭がいちばん古い）。値と、期限の時刻（単調な時計の秒）。
    data: Mutex<IndexMap<String, (Value, f64)>>,
    shared: Arc<SharedCache>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for TtlCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TtlCache")
            .field("namespace", &self.namespace)
            .field("default_ttl", &self.default_ttl)
            .field("max_items", &self.max_items)
            .finish_non_exhaustive()
    }
}

impl TtlCache {
    /// 作る（期限と件数は 1 へ切り上げる。Python と同じく、0 を許すとキャッシュが黙って空のまま動く）。
    pub fn new(
        namespace: &'static str,
        default_ttl_seconds: u64,
        max_items: usize,
        shared: Arc<SharedCache>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            namespace,
            default_ttl: default_ttl_seconds.max(1),
            max_items: max_items.max(1),
            data: Mutex::new(IndexMap::new()),
            shared,
            clock,
        }
    }

    /// 二次の名前空間（`web:latest` など）。
    pub fn namespace(&self) -> &'static str {
        self.namespace
    }

    /// 読む（`get`）。
    pub async fn get(&self, key: &str) -> Option<Value> {
        if let Some(hit) = self.get_local(key) {
            return Some(hit);
        }
        let value = self.shared.get_json(self.namespace, key).await?;
        // 二次の残り時間は分からないので、一次には既定の期限で入れる（Python と同じ）。
        self.set_local(key, value.clone(), self.default_ttl);
        Some(value)
    }

    /// 書く（`set`。`ttl_seconds` が無ければ既定の期限）。
    pub async fn set(&self, key: &str, value: Value, ttl_seconds: Option<u64>) {
        let ttl = ttl_seconds.map_or(self.default_ttl, |ttl| ttl.max(1));
        self.set_local(key, value.clone(), ttl);
        self.shared.set_json(self.namespace, key, &value, ttl).await;
    }

    /// 全部を捨てる（`clear`。二次の名前空間も）。
    pub async fn clear(&self) {
        self.data
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.shared.clear_namespace(self.namespace).await;
    }

    /// 一次に入っている件数（期限切れでまだ取り除いていないものも数える。Python の `len(cache._data)`）。
    pub fn len(&self) -> usize {
        self.data
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// 一次が空か。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 一次だけを見る（`_get_local`。期限が来ていれば取り除く）。
    fn get_local(&self, key: &str) -> Option<Value> {
        let now = self.clock.monotonic();
        let mut data = self.data.lock().unwrap_or_else(PoisonError::into_inner);
        let index = data.get_index_of(key)?;
        if data[index].1 <= now {
            data.shift_remove_index(index);
            return None;
        }
        let last = data.len() - 1;
        data.move_index(index, last);
        Some(data[last].0.clone())
    }

    /// 一次へ書き、上限を超えたぶんを古いものから捨てる（`_set_local`）。
    fn set_local(&self, key: &str, value: Value, ttl: u64) {
        let expires_at = self.clock.monotonic() + ttl as f64;
        let mut data = self.data.lock().unwrap_or_else(PoisonError::into_inner);
        let (index, _) = data.insert_full(key.to_string(), (value, expires_at));
        let last = data.len() - 1;
        data.move_index(index, last);
        while data.len() > self.max_items {
            data.shift_remove_index(0);
        }
    }
}

/// `webapp/app.py` の 4 つのキャッシュ。
#[derive(Debug)]
pub struct Caches {
    /// `history_cache`（`/api/prices/history`。W3-3）。
    pub history: TtlCache,
    /// `latest_prices_cache`（最新の値段。値段は文字のまま）。
    pub latest: TtlCache,
    /// `calculate_cache`（`/api/prices/calculate`）。
    pub calculate: TtlCache,
    /// `forecast_cache`（`/api/prices/forecast-weekly`。W3-6）。
    pub forecast: TtlCache,
}

impl Caches {
    /// 作る（期限は `API_RESPONSE_CACHE_SECONDS` と `FORECAST_CACHE_SECONDS`）。
    pub fn new(
        response_ttl: u64,
        forecast_ttl: u64,
        shared: &Arc<SharedCache>,
        clock: &Arc<dyn Clock>,
    ) -> Self {
        let cache = |namespace, ttl, max_items| {
            TtlCache::new(
                namespace,
                ttl,
                max_items,
                Arc::clone(shared),
                Arc::clone(clock),
            )
        };
        Self {
            history: cache("web:history", response_ttl, 64),
            latest: cache("web:latest", response_ttl, 8),
            calculate: cache("web:calculate", response_ttl, 1024),
            forecast: cache("web:forecast", forecast_ttl, 32),
        }
    }

    /// Netdata へ出すゲージ（Python の `_web_gauges`。一次の件数）。
    pub fn gauges(&self) -> Vec<(&'static str, f64)> {
        vec![
            ("web_cache_items_history", self.history.len() as f64),
            ("web_cache_items_latest", self.latest.len() as f64),
            ("web_cache_items_calculate", self.calculate.len() as f64),
            ("web_cache_items_forecast", self.forecast.len() as f64),
        ]
    }

    /// 4 つとも捨てる（Python の `_clear_response_caches`。W3-5 の取り込み・修復のあとに呼ぶ）。
    pub async fn clear_all(&self) {
        self.history.clear().await;
        self.latest.clear().await;
        self.calculate.clear().await;
        self.forecast.clear().await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use chrono::{DateTime, Utc};
    use serde_json::json;

    use super::*;

    /// 進められる単調な時計。
    struct Ticking(AtomicU64);

    impl Clock for Ticking {
        fn now(&self) -> DateTime<Utc> {
            Utc::now()
        }

        fn monotonic(&self) -> f64 {
            self.0.load(Ordering::SeqCst) as f64
        }
    }

    fn cache(max_items: usize) -> (TtlCache, Arc<Ticking>) {
        let clock = Arc::new(Ticking(AtomicU64::new(100)));
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        let shared = Arc::new(SharedCache::disabled());
        (
            TtlCache::new("web:test", 20, max_items, shared, dyn_clock),
            clock,
        )
    }

    /// 期限ちょうどで切れ、読んだときに取り除くこと（書いただけでは掃除しない）。
    #[tokio::test]
    async fn entries_expire_at_the_ttl() {
        let (cache, clock) = cache(8);
        cache.set("a", json!(1), None).await;
        cache.set("b", json!(2), Some(5)).await;
        clock.0.store(104, Ordering::SeqCst);
        assert_eq!(cache.get("b").await, Some(json!(2)));
        clock.0.store(105, Ordering::SeqCst);
        cache.set("c", json!(3), None).await;
        assert_eq!(cache.len(), 3, "書いたときに期限切れの b を掃除した");
        assert_eq!(cache.get("b").await, None);
        assert_eq!(cache.len(), 2);
        clock.0.store(119, Ordering::SeqCst);
        assert_eq!(cache.get("a").await, Some(json!(1)));
        clock.0.store(120, Ordering::SeqCst);
        assert_eq!(cache.get("a").await, None);
    }

    /// 上限を超えたら、最後に使われたのが古いものから捨てること（読んでも使ったことになる。上書きも）。
    #[tokio::test]
    async fn the_least_recently_used_goes_first() {
        let (cache, _clock) = cache(2);
        cache.set("a", json!(1), None).await;
        cache.set("b", json!(2), None).await;
        assert_eq!(cache.get("a").await, Some(json!(1)));
        cache.set("c", json!(3), None).await;
        assert_eq!(cache.get("b").await, None, "最近使っていない b が残った");
        cache.set("a", json!(10), None).await;
        cache.set("d", json!(4), None).await;
        assert_eq!(
            cache.get("c").await,
            None,
            "上書きした a より古い c が残った"
        );
        assert_eq!(cache.get("a").await, Some(json!(10)));
        assert!(!cache.is_empty());
        cache.clear().await;
        assert!(cache.is_empty());
    }

    /// 4 つのキャッシュの名前空間・上限とゲージの名前が Python と同じこと。
    #[test]
    fn the_four_caches_match_webapp() {
        let shared = Arc::new(SharedCache::disabled());
        let clock: Arc<dyn Clock> = Arc::new(Ticking(AtomicU64::new(0)));
        let caches = Caches::new(20, 1800, &shared, &clock);
        let python = include_str!("../../../../webapp/app.py");
        for (cache, name) in [
            (&caches.history, "history_cache"),
            (&caches.latest, "latest_prices_cache"),
            (&caches.calculate, "calculate_cache"),
            (&caches.forecast, "forecast_cache"),
        ] {
            let ttl = if name == "forecast_cache" {
                "FORECAST_CACHE_SECONDS"
            } else {
                "API_RESPONSE_CACHE_SECONDS"
            };
            let line = format!(
                "default_ttl_seconds={ttl}, max_items={}, namespace=\"{}\"",
                cache.max_items,
                cache.namespace()
            );
            assert!(python.contains(&line), "{name}: {line}");
        }
        let names: Vec<&str> = caches.gauges().iter().map(|(name, _)| *name).collect();
        for name in names {
            assert!(
                python.contains(&format!("\"{name}\": float(len(")),
                "{name}"
            );
        }
    }
}
