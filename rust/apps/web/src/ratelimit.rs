//! レート制限。Python の `webapp/security.py` の `RateLimitMiddleware` の写し（計画の 1.6）。
//!
//! - `request.url.path` が `/api/` で始まる要求だけ。`/api/prices/calculate` は calculate の枠
//!   （`API_CALCULATE_RATE_LIMIT_PER_MINUTE`、既定 60）、ほかは default の枠（`API_RATE_LIMIT_PER_MINUTE`、既定 120）
//! - 窓は 60 秒の移動窓。**断った回は窓に残さない**（Valkey は足した 1 件を `ZREM`、プロセス内は積まない）
//! - 数える相手（[`RateLimiter::client_ip`]）: 接続元（uvicorn が転送の見出しで直したあと）を [`parse_ip_token`] で
//!   読み（読めなければ `unknown`）、それが信頼するプロキシの帯域に入るときだけ、`TRUST_CF_HEADERS` なら
//!   CF-Connecting-IP → X-Real-IP → X-Forwarded-For の先頭、の順に見る。帯域の外から X-Forwarded-For が来たら、
//!   接続元ごとに 1 回だけログ（Python の `warn_if_forwarded_ignored`）。警告にするのは接続元が私用・ループバックの
//!   帯域のときだけ（入れ忘れたプロキシ）。グローバルの IP（nginx の後ろの訪問者）は debug
//! - 数える場所: Valkey が使えれば ZSET（[`crate::shared`]。鍵 `sycs:ratelimit:api:<calculate|default>:<IP>`）、
//!   使えなければプロセス内（Valkey が落ちた瞬間に制限が無くならないように）
//!
//! Python と違うところ: 警告を出した接続元の覚え（Python は際限なく覚える。nginx の後ろでは、ふつうの訪問者もみな
//! 「帯域の外から X-Forwarded-For が来た」に当たる）を [`MAX_WARNED_PEERS`] 件までにした。超えたら、それより後の新しい
//! 接続元には警告を出さない（ログが訪問者の数だけ増え続けないように）。

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use axum::http::HeaderMap;
use sycs_core::python_repr::repr_float;
use sycs_web::proxy::{Network, ip_address, latin1, python_strip};
use tracing::{debug, warn};

use crate::shared::SharedCache;

/// 窓の長さ（秒。Python の `window_seconds=60`）。
pub const WINDOW_SECONDS: i64 = 60;
/// Valkey の名前空間（Python の `RATE_LIMIT_NAMESPACE`）。
pub const NAMESPACE: &str = "ratelimit:api";
/// calculate の枠を使う経路（`request.url.path` と比べる）。
pub const CALCULATE_PATH: &str = "/api/prices/calculate";
/// 警告を出した接続元を覚えておく数（モジュールの説明）。
pub const MAX_WARNED_PEERS: usize = 4096;
/// 接続元が IP として読めないときの数える相手（読めない接続元はみな同じ枠になる）。
pub const UNKNOWN_CLIENT: &str = "unknown";

/// 設定（環境変数）。
#[derive(Clone, Debug, PartialEq)]
pub struct RateLimitConfig {
    /// default の枠（`API_RATE_LIMIT_PER_MINUTE`、既定 120。下限なし）。
    pub per_minute: i64,
    /// calculate の枠（`API_CALCULATE_RATE_LIMIT_PER_MINUTE`、既定 60。下限なし）。
    pub calculate_per_minute: i64,
    /// `TRUST_CF_HEADERS`（既定 false）。
    pub trust_cf_headers: bool,
    /// `REQUIRE_CF_CONNECTING_IP`（既定 false。真なら CF-Connecting-IP を使えなかった `/api/` は 403）。
    pub require_cf_connecting_ip: bool,
    /// 信頼するプロキシの帯域（`TRUSTED_PROXY_CIDRS` を `ip_network(…, strict=False)` で読んだもの。読めないものは捨てる）。
    pub trusted_networks: Vec<Network>,
    /// 警告の文に出す、uvicorn の信頼する一覧（Python の `trusted_proxies()`）。
    pub trusted_setting: String,
}

/// プロセス内の窓（Python の `_hits` と `_last_cleanup`）。
#[derive(Debug, Default)]
struct Local {
    hits: HashMap<String, VecDeque<f64>>,
    last_cleanup: f64,
}

/// レート制限の数え口。
#[derive(Debug)]
pub struct RateLimiter {
    config: RateLimitConfig,
    local: Mutex<Local>,
    warned: Mutex<HashSet<String>>,
    fallback_ids: AtomicU64,
}

/// ヘッダや接続元の値から IP だけを取り出す（Python の `_parse_ip_token`）。読めなければ `None`。
///
/// 前後の空白を落とし、`[` で始まり `]` があれば括弧の中、`:` がちょうど 1 つで `.` があれば（IPv4 とポート）`:` の
/// 後が数字（`str.isdigit()`）のときだけ前を取る。そのうえで Python の `ipaddress.ip_address` の書き方（IPv6 は小文字・
/// 短縮）に揃える。
pub fn parse_ip_token(token: Option<&str>) -> Option<String> {
    let raw = python_strip(token?);
    if raw.is_empty() {
        return None;
    }
    let mut candidate = raw;
    if let Some(inner) = raw.strip_prefix('[')
        && let Some(end) = inner.find(']')
    {
        candidate = &inner[..end];
    } else if raw.matches(':').count() == 1
        && raw.contains('.')
        && let Some((host, port)) = raw.rsplit_once(':')
        && !host.is_empty()
        && is_python_digits(port)
    {
        candidate = host;
    }
    ip_address(candidate).map(|ip| match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => v6.to_string(),
    })
}

/// Python の `str.isdigit()`（空なら偽）。見出しの値は latin-1 なので、ASCII の数字と上付きの `¹²³` を見ればよい。
fn is_python_digits(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '\u{b2}' | '\u{b3}' | '\u{b9}'))
}

/// その名前の最初の見出し（latin-1 として読む。starlette の `request.headers.get`）。
fn first_header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).map(|value| latin1(value.as_bytes()))
}

impl RateLimiter {
    /// 作る（`now` は単調な時計の秒。Python はミドルウェアを作ったときの `time.monotonic()` を掃除の起点にする）。
    pub fn new(config: RateLimitConfig, now: f64) -> Self {
        Self {
            config,
            local: Mutex::new(Local {
                hits: HashMap::new(),
                last_cleanup: now,
            }),
            warned: Mutex::new(HashSet::new()),
            fallback_ids: AtomicU64::new(0),
        }
    }

    /// 設定。
    pub fn config(&self) -> &RateLimitConfig {
        &self.config
    }

    /// 接続元が信頼するプロキシの帯域に入るか（Python の `_is_trusted_proxy`）。
    fn is_trusted_proxy(&self, remote: &str) -> bool {
        let Some(ip) = parse_ip_token(Some(remote)).and_then(|text| ip_address(&text)) else {
            return false;
        };
        self.config
            .trusted_networks
            .iter()
            .any(|network| network.contains(ip))
    }

    /// 数える相手の IP と、CF-Connecting-IP を使えたか（Python の `_extract_client_ip`）。
    pub fn client_ip(&self, client: Option<&str>, headers: &HeaderMap) -> (String, bool) {
        let parsed = parse_ip_token(client);
        let remote = parsed.unwrap_or_else(|| UNKNOWN_CLIENT.to_string());
        let trusted = self.is_trusted_proxy(&remote);
        if !trusted {
            self.warn_if_forwarded_ignored(&remote, first_header(headers, "x-forwarded-for"));
            return (remote, false);
        }
        if self.config.trust_cf_headers
            && let Some(ip) = parse_ip_token(first_header(headers, "cf-connecting-ip").as_deref())
        {
            return (ip, true);
        }
        if let Some(ip) = parse_ip_token(first_header(headers, "x-real-ip").as_deref()) {
            return (ip, false);
        }
        if let Some(forwarded) = first_header(headers, "x-forwarded-for").filter(|v| !v.is_empty())
        {
            let first_hop = forwarded.split(',').next().unwrap_or_default();
            if let Some(ip) = parse_ip_token(Some(first_hop)) {
                return (ip, false);
            }
        }
        (remote, false)
    }

    /// 信頼していない相手から X-Forwarded-For が来たら、1 回だけ警告する（Python の `warn_if_forwarded_ignored`）。
    fn warn_if_forwarded_ignored(&self, peer: &str, forwarded_for: Option<String>) {
        if peer.is_empty() || forwarded_for.as_deref().is_none_or(str::is_empty) {
            return;
        }
        let mut warned = self.warned.lock().unwrap_or_else(PoisonError::into_inner);
        if warned.contains(peer) || warned.len() >= MAX_WARNED_PEERS {
            return;
        }
        warned.insert(peer.to_string());
        // nginx の後ろでは、接続元はもう訪問者（グローバルの IP）に直してあり、その要求に X-Forwarded-For が付いているのは
        // ふつうのこと（数える相手もずれていない）。警告にするのは、接続元が私用・ループバックの帯域のとき（信じる帯域に
        // 入れ忘れたプロキシのしるし）だけ。ほかは debug に落とす（本番の WARNING が訪問者ごとに出て紛らわしかった）。
        let looks_like_proxy = peer.parse::<IpAddr>().is_ok_and(|ip| match ip {
            IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
            IpAddr::V6(v6) => {
                v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local()
            }
        });
        if !looks_like_proxy {
            debug!(
                "[proxy] {peer} から X-Forwarded-For が来ましたが、信頼していないので無視しました（訪問者の要求）"
            );
            return;
        }
        warn!(
            "[proxy] {peer} から X-Forwarded-For が来ましたが、信頼していないので無視しました。アクセス元はこのIPとして記録されます。プロキシならば TRUSTED_PROXY_CIDRS に {peer}/32 を足してください（現在の設定: {}）",
            self.config.trusted_setting
        );
    }

    /// 通すか（Python の `_allow_shared` → 使えなければ `_allow_local`）。`bucket` は `<calculate|default>:<IP>`。
    pub async fn allow(&self, shared: &SharedCache, bucket: &str, now: f64, limit: i64) -> bool {
        if shared.available() {
            let member = format!("{}:{}", repr_float(now), self.uuid4_hex());
            let window = WINDOW_SECONDS as f64;
            if let Some(count) = shared
                .sliding_window_hit(NAMESPACE, bucket, window, now, &member)
                .await
            {
                if count > limit {
                    shared.sliding_window_undo(NAMESPACE, bucket, &member).await;
                    return false;
                }
                return true;
            }
        }
        self.allow_local(bucket, now, limit)
    }

    /// プロセス内の窓で数える（Python の `_allow_local`。上限に達していたら積まずに断る）。
    fn allow_local(&self, bucket: &str, now: f64, limit: i64) -> bool {
        let window = WINDOW_SECONDS as f64;
        let mut local = self.local.lock().unwrap_or_else(PoisonError::into_inner);
        // 掃除は窓に 1 回だけ（毎回だと、多くの相手に叩かれるときほど重くなる）。
        if now - local.last_cleanup >= window {
            local.last_cleanup = now;
            local.hits.retain(|_, queue| {
                while queue.front().is_some_and(|first| now - first > window) {
                    queue.pop_front();
                }
                !queue.is_empty()
            });
        }
        let queue = local.hits.entry(bucket.to_string()).or_default();
        while queue.front().is_some_and(|first| now - first > window) {
            queue.pop_front();
        }
        if i64::try_from(queue.len()).unwrap_or(i64::MAX) >= limit {
            return false;
        }
        queue.push_back(now);
        true
    }

    /// `uuid.uuid4().hex`（同じ時刻に来た要求を別のものとして数えるための印）。OS の乱数が取れなければ、このプロセスの
    /// 中で重ならない番号で代える（印は区別に使うだけなので、乱数でなくてもよい）。
    fn uuid4_hex(&self) -> String {
        let mut bytes = [0u8; 16];
        if getrandom::fill(&mut bytes).is_err() {
            let n = self.fallback_ids.fetch_add(1, Ordering::Relaxed);
            bytes[..8].copy_from_slice(&n.to_be_bytes());
        }
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let mut hex = String::with_capacity(32);
        for byte in bytes {
            let _ = write!(hex, "{byte:02x}");
        }
        hex
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;
    use sycs_web::proxy::DEFAULT_TRUSTED_PROXIES;

    use super::*;

    fn config(trust_cf_headers: bool) -> RateLimitConfig {
        RateLimitConfig {
            per_minute: 120,
            calculate_per_minute: 60,
            trust_cf_headers,
            require_cf_connecting_ip: false,
            trusted_networks: DEFAULT_TRUSTED_PROXIES
                .split(',')
                .filter_map(Network::parse_loose)
                .collect(),
            trusted_setting: DEFAULT_TRUSTED_PROXIES.to_string(),
        }
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    /// IP の読み方（ポート・角括弧・IPv6 の短縮と小文字・数字でないポート・読めないもの）。
    #[test]
    fn ip_tokens_are_parsed_like_python() {
        for (raw, want) in [
            (" 203.0.113.70:443 ", Some("203.0.113.70")),
            ("203.0.113.70", Some("203.0.113.70")),
            ("[2001:db8::7]:8443", Some("2001:db8::7")),
            ("[2001:DB8:0:0::7]", Some("2001:db8::7")),
            ("2001:DB8::7", Some("2001:db8::7")),
            ("203.0.113.80:http", None),
            ("203.0.113.81:\u{b2}", Some("203.0.113.81")),
            (":443", None),
            ("not-an-ip", None),
            ("[]", None),
            ("", None),
            ("   ", None),
            ("010.1.2.3", None),
        ] {
            assert_eq!(parse_ip_token(Some(raw)).as_deref(), want, "{raw:?}");
        }
        assert_eq!(parse_ip_token(None), None);
    }

    /// 信頼するプロキシからだけ、CF（設定が真のとき）→ X-Real-IP → X-Forwarded-For の先頭の順に見ること。
    #[test]
    fn the_client_is_picked_like_python() {
        let limiter = RateLimiter::new(config(true), 0.0);
        let proxy = Some("172.18.0.2");
        let cf = headers(&[
            ("cf-connecting-ip", "203.0.113.9"),
            ("x-real-ip", "203.0.113.10"),
        ]);
        assert_eq!(
            limiter.client_ip(proxy, &cf),
            ("203.0.113.9".to_string(), true)
        );
        let real = headers(&[
            ("x-real-ip", "garbage"),
            ("x-forwarded-for", "203.0.113.50, 172.18.0.2"),
        ]);
        assert_eq!(
            limiter.client_ip(proxy, &real),
            ("203.0.113.50".to_string(), false)
        );
        let outside = Some("198.51.100.7");
        assert_eq!(
            limiter.client_ip(outside, &cf),
            ("198.51.100.7".to_string(), false)
        );
        assert_eq!(
            limiter.client_ip(Some("testclient"), &HeaderMap::new()),
            ("unknown".to_string(), false)
        );
        let no_cf = RateLimiter::new(config(false), 0.0);
        assert_eq!(
            no_cf.client_ip(proxy, &cf),
            ("203.0.113.10".to_string(), false)
        );
    }

    /// プロセス内の窓: 上限で断り、断った回は積まず、60 秒を過ぎたものは数えず、相手ごとに別に数えること。
    #[tokio::test]
    async fn the_local_window_slides() {
        let limiter = RateLimiter::new(config(false), 1000.0);
        let shared = SharedCache::disabled();
        for _ in 0..2 {
            assert!(limiter.allow(&shared, "default:a", 1000.0, 2).await);
        }
        assert!(!limiter.allow(&shared, "default:a", 1030.0, 2).await);
        assert!(limiter.allow(&shared, "default:b", 1030.0, 2).await);
        // 1000 の 2 件は、1060 ではまだ窓の中（60 秒ちょうどは落とさない）、1060.5 で落ちる。
        assert!(!limiter.allow(&shared, "default:a", 1060.0, 2).await);
        assert!(limiter.allow(&shared, "default:a", 1060.5, 2).await);
        assert!(!limiter.allow(&shared, "default:x", 1060.5, 0).await);
        let hex = limiter.uuid4_hex();
        assert_eq!(hex.len(), 32);
        assert_eq!(&hex[12..13], "4");
    }

    /// 掃除は窓に 1 回だけで、空になった相手を捨てること。
    #[tokio::test]
    async fn the_cleanup_runs_once_per_window() {
        let limiter = RateLimiter::new(config(false), 0.0);
        let shared = SharedCache::disabled();
        assert!(limiter.allow(&shared, "default:old", 1.0, 5).await);
        assert!(limiter.allow(&shared, "default:new", 59.0, 5).await);
        assert_eq!(limiter.local.lock().unwrap().hits.len(), 2);
        assert!(limiter.allow(&shared, "default:new", 61.5, 5).await);
        let local = limiter.local.lock().unwrap();
        assert_eq!(local.last_cleanup, 61.5);
        assert!(!local.hits.contains_key("default:old"));
    }
}
