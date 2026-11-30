//! 設定（環境変数）。名前・既定・下限は Python（`webapp/app.py`・`webapp/security.py`・`web_main.py`）と同じ。
//!
//! この塊（W3-1）が読むのは、骨組みとミドルウェアと純度の一覧・値段の計算が使うものだけ。ほかの経路と背景の仕事の
//! 設定（`WEB_SCHEDULER_*`・`FORECAST_*`・`PUSH_*`・`VAPID_*`・`POSTGRES_*` など）は、それを使う塊が足す。
//!
//! | 環境変数 | 既定 | 下限 | Python |
//! |---|---|---|---|
//! | `ALLOWED_HOSTS` | `localhost,127.0.0.1,::1` | — | `load_allowed_hosts` |
//! | `TRUSTED_PROXY_CIDRS` | `127.0.0.1/32,::1/128,172.16.0.0/12` | — | uvicorn（`trusted_proxies`）とレート制限（`load_trusted_proxy_cidrs`）の 2 通りの読み方 |
//! | `API_RATE_LIMIT_PER_MINUTE` | 120 | なし | `env_int` |
//! | `API_CALCULATE_RATE_LIMIT_PER_MINUTE` | 60 | なし | `env_int` |
//! | `TRUST_CF_HEADERS`・`REQUIRE_CF_CONNECTING_IP` | false | — | `read_env_bool` |
//! | `API_RESPONSE_CACHE_SECONDS` | 20 | 1 | `env_int` |
//! | `PURITY_OPTIONS_CACHE_SECONDS` | 3600 | 60 | `env_int` |
//! | `FORECAST_CACHE_SECONDS` | 1800 | 60 | `env_int` |
//! | `APP_PUBLIC_PATH`・`APP_ROOT_PATH` | `/`・空 | — | `/` 以外なら起動しない（計画 11. の 9） |
//!
//! 待ち受け（`WEB_HOST`・`WEB_PORT`）・ログの置き場（`SETTINGS_DIR`）・Valkey（`VALKEY_*`）・メトリクスの間隔は、
//! 起動のところ（`main.rs`）が sycs-web と [`crate::shared`] の読み方で読む。

use sycs_core::env::Env;
use sycs_web::proxy::{
    DEFAULT_TRUSTED_PROXIES, Network, TrustedHosts, python_strip, trusted_proxies_setting,
};

use crate::hosts::AllowedHosts;
use crate::ratelimit::RateLimitConfig;

/// 設定。
#[derive(Clone, Debug)]
pub struct Config {
    /// 許すホスト（`ALLOWED_HOSTS`）。
    pub allowed_hosts: AllowedHosts,
    /// uvicorn の信頼するプロキシ（`TRUSTED_PROXY_CIDRS`。`X-Forwarded-For` から接続元を直す相手）。
    pub trusted: TrustedHosts,
    /// レート制限。
    pub rate_limit: RateLimitConfig,
    /// 値段の API の答えを覚える秒数（`API_RESPONSE_CACHE_SECONDS`）。`Cache-Control` にも同じ秒数を書く。
    pub api_response_cache_seconds: u64,
    /// 純度の一覧の `Cache-Control` の秒数（`PURITY_OPTIONS_CACHE_SECONDS`）。
    pub purity_options_cache_seconds: u64,
    /// 予測の答えを覚える秒数（`FORECAST_CACHE_SECONDS`。W3-6 が使う）。
    pub forecast_cache_seconds: u64,
}

/// 起動を止める設定の誤り。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// `ALLOWED_HOSTS` の `*` の書き方（Python は import のときの `AssertionError`）。
    AllowedHosts(String),
    /// `APP_PUBLIC_PATH`・`APP_ROOT_PATH` が `/` 以外（Rust の Web は `/` の下でだけ動く）。
    PublicPath(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AllowedHosts(message) => write!(f, "ALLOWED_HOSTS が読めません: {message}"),
            Self::PublicPath(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// `int` の環境変数を、下限つきで `u64` に（下限が 1 以上なので負にはならない）。
fn seconds(env: &Env, key: &str, default: i64, minimum: i64) -> u64 {
    u64::try_from(env.int(key, default, Some(minimum), None)).unwrap_or(1)
}

/// レート制限の信頼する帯域（Python の `load_trusted_proxy_cidrs` → `_parse_proxy_cidrs`）。未設定は既定、空は誰も
/// 信頼しない（uvicorn の読み方〔空は 127.0.0.1〕と違う。どちらも Python のまま）。読めない帯域は捨てる。
pub fn rate_limit_networks(raw: Option<&str>) -> Vec<Network> {
    let value = python_strip(raw.unwrap_or(DEFAULT_TRUSTED_PROXIES));
    if value.is_empty() {
        return Vec::new();
    }
    value
        .split(',')
        .map(python_strip)
        .filter(|item| !item.is_empty())
        .filter_map(Network::parse_loose)
        .collect()
}

/// `APP_PUBLIC_PATH`（無ければ `APP_ROOT_PATH`、それも無ければ `/`）が `/` で、FastAPI の `root_path`（`APP_ROOT_PATH`）
/// が空であること。Python の `_normalize_public_path` で揃えたものを比べる。
fn check_public_path(public: Option<&str>, root: Option<&str>) -> Result<(), ConfigError> {
    let root = root.unwrap_or_default();
    if !python_strip(root).is_empty() {
        return Err(ConfigError::PublicPath(format!(
            "APP_ROOT_PATH={root:?} は使えません（Rust の Web は / の下でだけ動きます。計画 11. の 9）"
        )));
    }
    let chosen = public.filter(|v| !v.is_empty()).unwrap_or("/");
    let stripped = python_strip(chosen);
    let normalized = match stripped {
        "" | "/" => "/".to_string(),
        other => {
            let mut path = if other.starts_with('/') {
                other.to_string()
            } else {
                format!("/{other}")
            };
            if !path.ends_with('/') {
                path.push('/');
            }
            path
        }
    };
    if normalized == "/" {
        Ok(())
    } else {
        Err(ConfigError::PublicPath(format!(
            "APP_PUBLIC_PATH={chosen:?}（{normalized}）は使えません（Rust の Web は / の下でだけ動きます。計画 11. の 9）"
        )))
    }
}

impl Config {
    /// 環境変数の引き方から読む（未設定と空を区別する読み方があるので、`Env` ではなく生の値を引く関数を受け取る）。
    pub fn from_lookup<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String> + Clone + Send + Sync + 'static,
    {
        let env = Env::from_fn(lookup.clone());
        check_public_path(
            lookup("APP_PUBLIC_PATH").as_deref(),
            lookup("APP_ROOT_PATH").as_deref(),
        )?;
        let allowed_hosts = AllowedHosts::from_setting(lookup("ALLOWED_HOSTS").as_deref())
            .map_err(ConfigError::AllowedHosts)?;
        let raw_trusted = lookup("TRUSTED_PROXY_CIDRS");
        let trusted_setting = trusted_proxies_setting(raw_trusted.as_deref());
        let rate_limit = RateLimitConfig {
            per_minute: env.int("API_RATE_LIMIT_PER_MINUTE", 120, None, None),
            calculate_per_minute: env.int("API_CALCULATE_RATE_LIMIT_PER_MINUTE", 60, None, None),
            trust_cf_headers: env.boolean("TRUST_CF_HEADERS", false),
            require_cf_connecting_ip: env.boolean("REQUIRE_CF_CONNECTING_IP", false),
            trusted_networks: rate_limit_networks(raw_trusted.as_deref()),
            trusted_setting: trusted_setting.clone(),
        };
        Ok(Self {
            allowed_hosts,
            trusted: TrustedHosts::parse(&trusted_setting),
            rate_limit,
            api_response_cache_seconds: seconds(&env, "API_RESPONSE_CACHE_SECONDS", 20, 1),
            purity_options_cache_seconds: seconds(&env, "PURITY_OPTIONS_CACHE_SECONDS", 3600, 60),
            forecast_cache_seconds: seconds(&env, "FORECAST_CACHE_SECONDS", 1800, 60),
        })
    }

    /// このプロセスの環境変数から読む。
    pub fn from_process() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::net::IpAddr;

    use super::*;

    fn config(pairs: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        Config::from_lookup(move |key| map.get(key).cloned())
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    /// 既定と下限が Python と同じこと。
    #[test]
    fn defaults_and_floors_match_python() {
        let defaults = config(&[]).unwrap();
        assert_eq!(defaults.rate_limit.per_minute, 120);
        assert_eq!(defaults.rate_limit.calculate_per_minute, 60);
        assert!(!defaults.rate_limit.trust_cf_headers);
        assert!(!defaults.rate_limit.require_cf_connecting_ip);
        assert_eq!(defaults.api_response_cache_seconds, 20);
        assert_eq!(defaults.purity_options_cache_seconds, 3600);
        assert_eq!(defaults.forecast_cache_seconds, 1800);
        assert_eq!(
            defaults.allowed_hosts.patterns(),
            ["localhost", "127.0.0.1", "::1"]
        );
        let floored = config(&[
            ("API_RESPONSE_CACHE_SECONDS", "0"),
            ("PURITY_OPTIONS_CACHE_SECONDS", "5"),
            ("FORECAST_CACHE_SECONDS", "-1"),
            ("API_RATE_LIMIT_PER_MINUTE", "0"),
        ])
        .unwrap();
        assert_eq!(floored.api_response_cache_seconds, 1);
        assert_eq!(floored.purity_options_cache_seconds, 60);
        assert_eq!(floored.forecast_cache_seconds, 60);
        assert_eq!(floored.rate_limit.per_minute, 0);
        let python = include_str!("../../../../webapp/app.py");
        for line in [
            "env_int(\"API_RESPONSE_CACHE_SECONDS\", 20, minimum=1)",
            "env_int(\"PURITY_OPTIONS_CACHE_SECONDS\", 3600, minimum=60)",
            "env_int(\"FORECAST_CACHE_SECONDS\", 1800, minimum=60)",
            "env_int(\"API_RATE_LIMIT_PER_MINUTE\", 120)",
            "env_int(\"API_CALCULATE_RATE_LIMIT_PER_MINUTE\", 60)",
            "read_env_bool(\"TRUST_CF_HEADERS\", False)",
            "read_env_bool(\"REQUIRE_CF_CONNECTING_IP\", False)",
        ] {
            assert!(python.contains(line), "{line}");
        }
    }

    /// 信頼する帯域: 未設定は既定、空はレート制限では誰も信頼せず uvicorn では 127.0.0.1、読めないものは捨てる。
    #[test]
    fn trusted_proxies_are_read_two_ways_like_python() {
        let empty = config(&[("TRUSTED_PROXY_CIDRS", "  ")]).unwrap();
        assert!(empty.rate_limit.trusted_networks.is_empty());
        assert!(empty.trusted.contains(Some("127.0.0.1")));
        let defaults = config(&[]).unwrap();
        assert!(
            defaults
                .rate_limit
                .trusted_networks
                .iter()
                .any(|n| n.contains(ip("172.18.0.2")))
        );
        let mixed = rate_limit_networks(Some(" 10.0.0.1/8 , nonsense, ,::1 "));
        assert_eq!(mixed.len(), 2);
        assert!(mixed[0].contains(ip("10.9.9.9")));
        assert!(mixed[1].contains(ip("::1")));
    }

    /// `/` 以外の公開パスと、空でない root_path では起動しない。`*` の書き方を間違えた許すホストでも起動しない。
    #[test]
    fn unsupported_settings_stop_the_start() {
        let fine: [&[(&str, &str)]; 4] = [
            &[("APP_PUBLIC_PATH", "/")],
            &[("APP_PUBLIC_PATH", " / ")],
            &[("APP_PUBLIC_PATH", ""), ("APP_ROOT_PATH", "")],
            &[],
        ];
        for pairs in fine {
            assert!(config(pairs).is_ok(), "{pairs:?}");
        }
        let refused: [&[(&str, &str)]; 4] = [
            &[("APP_PUBLIC_PATH", "/metals")],
            &[("APP_PUBLIC_PATH", "metals/")],
            &[("APP_ROOT_PATH", "/metals")],
            &[("APP_PUBLIC_PATH", "/"), ("APP_ROOT_PATH", "/x")],
        ];
        for pairs in refused {
            assert!(
                matches!(config(pairs), Err(ConfigError::PublicPath(_))),
                "{pairs:?}"
            );
        }
        assert!(matches!(
            config(&[("ALLOWED_HOSTS", "*example.com")]),
            Err(ConfigError::AllowedHosts(_))
        ));
    }
}
