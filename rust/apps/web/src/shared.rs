//! プロセスをまたいで共有するキャッシュ（Valkey）。Python の `services/shared_cache.py` の `SharedCache` のうち、Web が
//! 使うもの（`get_json`・`set_json`・`clear_namespace`・`sliding_window_hit`・`sliding_window_undo`）の写し。
//!
//! **鍵も値の形も Python と同じにする**（計画 11. の 8）。切り替えの間に Python の Web と Rust の Web が同時に動いても、
//! 互いが書いたキャッシュを読め、レート制限は同じ窓を数える。
//!
//! - 鍵は `sycs:<名前空間>:<鍵>`。値は JSON（`ensure_ascii=False`・`separators=(",", ":")`）、`SET … EX <秒>`
//! - レート制限は ZSET。古いものを `ZREMRANGEBYSCORE` で落とし、`ZCARD`、`ZADD`（member は `<時刻>:<uuid4 の hex>`）、
//!   `EXPIRE <窓+1>` を 1 往復（MULTI にはしない。Python の `pipeline(transaction=False)`）。数は自分を含めたもの
//! - **落ちても動く**: 例外を外へ出さない（読めなければ `None`、書けなければ黙る）、待たない（`VALKEY_TIMEOUT_SECONDS`、
//!   既定 0.5 秒）、死んでいる相手に毎回試さない（失敗したら `VALKEY_BREAKER_COOLDOWN_SECONDS`、既定 30 秒は行かない）。
//!   失敗した接続は捨てて、次はつなぎ直す
//!
//! Python と違うところ: 遮断器の時計は Rust の `Instant`（Python は `time.monotonic()`。同じ時計の別の読み方）。

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use serde_json::Value;
use sycs_core::env::Env;
use sycs_core::python_json::{self, COMPACT};
use sycs_core::python_repr::repr_float;
use tracing::{debug, info, warn};

/// 鍵の頭（Python の `KEY_PREFIX`）。
pub const KEY_PREFIX: &str = "sycs";
/// 待つ時間の既定（秒。Python の `_DEFAULT_TIMEOUT_SECONDS`）。
pub const DEFAULT_TIMEOUT_SECONDS: f64 = 0.5;
/// 遮断器を開いておく時間の既定（秒。Python の `_DEFAULT_BREAKER_COOLDOWN_SECONDS`）。
pub const DEFAULT_COOLDOWN_SECONDS: f64 = 30.0;
/// 1 回の `SCAN` で頼む数（Python の `count=256`）。
pub const SCAN_COUNT: u32 = 256;

/// 遮断器（`_blocked_until` と、落ちた時刻 `_down_since`）。
#[derive(Debug, Default)]
struct Breaker {
    blocked_until: Option<Instant>,
    down_since: Option<Instant>,
}

/// Valkey（Redis 互換）の共有キャッシュ。つなぐのは最初に使うとき。
pub struct SharedCache {
    url: String,
    timeout: Duration,
    cooldown: Duration,
    conn: tokio::sync::Mutex<Option<ConnectionManager>>,
    breaker: Mutex<Breaker>,
}

impl std::fmt::Debug for SharedCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedCache")
            .field("configured", &self.configured())
            .field("timeout", &self.timeout)
            .field("cooldown", &self.cooldown)
            .finish_non_exhaustive()
    }
}

/// 実際に Valkey へ渡す鍵（Python の `_compose_key`）。
pub fn compose_key(namespace: &str, key: &str) -> String {
    format!("{KEY_PREFIX}:{namespace}:{key}")
}

impl SharedCache {
    /// 作る（`url` が空なら、何もしない入れ物）。
    pub fn new(url: &str, timeout: Duration, cooldown: Duration) -> Self {
        Self {
            url: url.trim().to_string(),
            timeout,
            cooldown,
            conn: tokio::sync::Mutex::new(None),
            breaker: Mutex::new(Breaker::default()),
        }
    }

    /// 何もしない入れ物（`VALKEY_URL` が無いとき。テストもこれで一次だけにする）。
    pub fn disabled() -> Self {
        Self::new("", Duration::from_millis(500), Duration::from_secs(30))
    }

    /// 環境変数から作る（`VALKEY_URL`・`VALKEY_TIMEOUT_SECONDS`〔下限 0.05〕・`VALKEY_BREAKER_COOLDOWN_SECONDS`
    /// 〔下限 1〕。Python の `shared_cache()` と同じ読み方）。
    pub fn from_env(env: &Env) -> Self {
        let timeout = env
            .float(
                "VALKEY_TIMEOUT_SECONDS",
                DEFAULT_TIMEOUT_SECONDS,
                Some(0.05),
                None,
            )
            .max(0.05);
        let cooldown = env
            .float(
                "VALKEY_BREAKER_COOLDOWN_SECONDS",
                DEFAULT_COOLDOWN_SECONDS,
                Some(1.0),
                None,
            )
            .max(1.0);
        Self::new(
            &env.raw("VALKEY_URL").unwrap_or_default(),
            Duration::from_secs_f64(timeout),
            Duration::from_secs_f64(cooldown),
        )
    }

    /// つなぐ先が決まっているか（`configured`）。
    pub fn configured(&self) -> bool {
        !self.url.is_empty()
    }

    /// 今この瞬間に使ってよいか（`available`。決まっていて、遮断器が閉じている）。
    pub fn available(&self) -> bool {
        if !self.configured() {
            return false;
        }
        let breaker = self.breaker.lock().unwrap_or_else(PoisonError::into_inner);
        breaker
            .blocked_until
            .is_none_or(|until| Instant::now() >= until)
    }

    /// 値を取り出す（`get_json`）。無い・壊れている・つながらない、のどれも `None`。
    pub async fn get_json(&self, namespace: &str, key: &str) -> Option<Value> {
        if !self.available() {
            return None;
        }
        let composed = compose_key(namespace, key);
        let raw = self
            .run(|mut conn| async move {
                let raw: Option<String> = redis::cmd("GET")
                    .arg(&composed)
                    .query_async(&mut conn)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>(raw)
            })
            .await??;
        match serde_json::from_str(&raw) {
            Ok(value) => Some(value),
            Err(_) => {
                // 別の版の自分が書いた、あるいは他人が同じ鍵を使った。作り直せるので捨てる（Python と同じ）。
                debug!(
                    "共有キャッシュの値を復号できませんでした（捨てて作り直します）: {namespace}/{key}"
                );
                None
            }
        }
    }

    /// 値を書き込む（`set_json`）。つながらなければ黙って諦める（呼ぶ側は一次に書いたあとで来る）。
    pub async fn set_json(&self, namespace: &str, key: &str, value: &Value, ttl_seconds: u64) {
        if !self.available() {
            return;
        }
        let composed = compose_key(namespace, key);
        let raw = python_json::dumps(value, COMPACT);
        let ttl = ttl_seconds.max(1);
        self.run(|mut conn| async move {
            let () = redis::cmd("SET")
                .arg(&composed)
                .arg(&raw)
                .arg("EX")
                .arg(ttl)
                .query_async(&mut conn)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(())
        })
        .await;
    }

    /// その名前空間の鍵を全部消す（`clear_namespace`。`SCAN` をカーソルが 0 に戻るまで回して `DEL`）。
    pub async fn clear_namespace(&self, namespace: &str) {
        if !self.available() {
            return;
        }
        let pattern = compose_key(namespace, "*");
        self.run(|mut conn| async move {
            let mut cursor: u64 = 0;
            loop {
                let (next, keys): (u64, Vec<String>) = redis::cmd("SCAN")
                    .arg(cursor)
                    .arg("MATCH")
                    .arg(&pattern)
                    .arg("COUNT")
                    .arg(SCAN_COUNT)
                    .query_async(&mut conn)
                    .await
                    .map_err(|e| e.to_string())?;
                if !keys.is_empty() {
                    let _: i64 = redis::cmd("DEL")
                        .arg(&keys)
                        .query_async(&mut conn)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                if next == 0 {
                    break;
                }
                cursor = next;
            }
            Ok::<_, String>(())
        })
        .await;
    }

    /// 1 件記録して、直近 `window_seconds` に入っている件数（自分を含む）を返す（`sliding_window_hit`。失敗なら `None`）。
    ///
    /// score と境目は Python の redis-py と同じ書き方（小数の `repr`）で送る。
    pub async fn sliding_window_hit(
        &self,
        namespace: &str,
        key: &str,
        window_seconds: f64,
        now: f64,
        member: &str,
    ) -> Option<i64> {
        if !self.available() {
            return None;
        }
        let composed = compose_key(namespace, key);
        let cutoff = repr_float(now - window_seconds.max(0.001));
        let score = repr_float(now);
        let member = member.to_string();
        // Python の `int(max(1.0, float(window_seconds))) + 1`。
        let expire = window_seconds.max(1.0).trunc() as i64 + 1;
        self.run(|mut conn| async move {
            let (_, count, _, _): (i64, i64, i64, i64) = redis::pipe()
                .cmd("ZREMRANGEBYSCORE")
                .arg(&composed)
                .arg("-inf")
                .arg(&cutoff)
                .cmd("ZCARD")
                .arg(&composed)
                .cmd("ZADD")
                .arg(&composed)
                .arg(&score)
                .arg(&member)
                .cmd("EXPIRE")
                .arg(&composed)
                .arg(expire)
                .query_async(&mut conn)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(count + 1)
        })
        .await
    }

    /// `sliding_window_hit` で足した 1 件を取り消す（`sliding_window_undo`。断った回を窓に残さない）。
    pub async fn sliding_window_undo(&self, namespace: &str, key: &str, member: &str) {
        if !self.available() {
            return;
        }
        let composed = compose_key(namespace, key);
        let member = member.to_string();
        self.run(|mut conn| async move {
            let _: i64 = redis::cmd("ZREM")
                .arg(&composed)
                .arg(&member)
                .query_async(&mut conn)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(())
        })
        .await;
    }

    /// Valkey への 1 操作を、例外を外へ出さずに行う（`_run`）。つなげない・失敗したら遮断器を開いて `None`。
    async fn run<T, F, Fut>(&self, operation: F) -> Option<T>
    where
        F: FnOnce(ConnectionManager) -> Fut,
        Fut: std::future::Future<Output = Result<T, String>>,
    {
        let conn = match self.connection().await {
            Ok(conn) => conn,
            Err(e) => {
                self.trip("接続を作れませんでした", &e);
                return None;
            }
        };
        match operation(conn).await {
            Ok(value) => {
                self.recovered();
                Some(value)
            }
            Err(e) => {
                // 壊れた接続を使い回さない（Python も捨てて、次は作り直す）。
                *self.conn.lock().await = None;
                self.trip("操作に失敗しました", &e);
                None
            }
        }
    }

    async fn connection(&self) -> Result<ConnectionManager, String> {
        let mut guard = self.conn.lock().await;
        if let Some(conn) = guard.as_ref() {
            return Ok(conn.clone());
        }
        let client = redis::Client::open(self.url.as_str()).map_err(|e| e.to_string())?;
        let config = ConnectionManagerConfig::new()
            .set_connection_timeout(Some(self.timeout))
            .set_response_timeout(Some(self.timeout));
        let connect = ConnectionManager::new_with_config(client, config);
        match tokio::time::timeout(self.timeout * 2, connect).await {
            Ok(Ok(conn)) => {
                *guard = Some(conn.clone());
                Ok(conn)
            }
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err("つなぐのに時間がかかりすぎた".to_string()),
        }
    }

    /// 遮断器を開く（`_trip`。開くときだけ警告を残す）。
    fn trip(&self, what: &str, error: &str) {
        let now = Instant::now();
        let mut breaker = self.breaker.lock().unwrap_or_else(PoisonError::into_inner);
        let already_open = breaker.blocked_until.is_some_and(|until| now < until);
        breaker.blocked_until = Some(now + self.cooldown);
        if already_open {
            return;
        }
        let cooldown = self.cooldown.as_secs_f64();
        let down_since = breaker.down_since;
        match down_since {
            None => {
                breaker.down_since = Some(now);
                warn!(
                    "共有キャッシュを {cooldown:.0} 秒間使いません（{what}: {error}）。一次キャッシュだけで動作を続けます。"
                );
            }
            Some(since) => warn!(
                "共有キャッシュにまだ繋がりません（落ちてから {:.0} 秒。{what}: {error}）。あと {cooldown:.0} 秒は一次キャッシュだけで動作します。",
                now.duration_since(since).as_secs_f64()
            ),
        }
    }

    /// 落ちていたあとに 1 回通った（`_recovered`。そのときだけ 1 行残す）。
    fn recovered(&self) {
        let mut breaker = self.breaker.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(since) = breaker.down_since.take() {
            info!(
                "共有キャッシュが戻りました（{:.0} 秒ぶり）。",
                since.elapsed().as_secs_f64()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 鍵の形（`sycs:<名前空間>:<鍵>`）が、本番の Valkey に残っている鍵と同じこと（Python の頃の `shared_cache.py`
    /// の `KEY_PREFIX` と同じ）。待ちと遮断の既定も Python の頃と同じ値。
    #[test]
    fn keys_are_composed_like_python() {
        assert_eq!(
            compose_key("web:latest", "latest:2026-11-28"),
            "sycs:web:latest:latest:2026-11-28"
        );
        assert_eq!(
            compose_key("ratelimit:api", "calculate:203.0.113.5"),
            "sycs:ratelimit:api:calculate:203.0.113.5"
        );
        assert_eq!(KEY_PREFIX, "sycs");
        assert_eq!(
            (DEFAULT_TIMEOUT_SECONDS, DEFAULT_COOLDOWN_SECONDS),
            (0.5, 30.0)
        );
    }

    /// つなぐ先が無ければ何もしない。つながらなければ panic せず、遮断器を開いて間は行かない。
    #[tokio::test]
    async fn an_unreachable_valkey_trips_the_breaker() {
        let disabled = SharedCache::disabled();
        assert!(!disabled.available());
        assert_eq!(disabled.get_json("web:latest", "x").await, None);
        let cache = SharedCache::new(
            "redis://127.0.0.1:1/0",
            Duration::from_millis(200),
            Duration::from_secs(30),
        );
        assert!(cache.available());
        assert_eq!(cache.get_json("web:latest", "x").await, None);
        assert!(!cache.available());
        assert_eq!(
            cache
                .sliding_window_hit("ratelimit:api", "default:x", 60.0, 1.0, "m")
                .await,
            None
        );
        let broken = SharedCache::new(
            "not-a-url",
            Duration::from_millis(50),
            Duration::from_secs(30),
        );
        broken.set_json("web:latest", "x", &Value::Null, 20).await;
        assert!(!broken.available());
    }
}
