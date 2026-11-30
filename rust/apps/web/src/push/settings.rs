//! プッシュ通知の設定（環境変数）。名前・既定・下限は Python の `webapp/app.py` と同じ。
//!
//! | 環境変数 | 既定 | 範囲 | Python |
//! |---|---|---|---|
//! | `PUSH_PUBLIC_KEY_CACHE_SECONDS` | 3600 | 300〜 | `env_int`（`/api/push/public-key` の `Cache-Control`） |
//! | `PUSH_NOTIFY_HOUR_JST`・`PUSH_NOTIFY_MINUTE_JST` | 11・0 | 0〜23・0〜59 | `env_int`（`notify_time_jst`。W3-8 の配信の時刻も） |
//! | `PUSH_MAX_SUBSCRIPTIONS` | 50000 | 100〜 | `env_int`（購読の数の上限） |
//! | `PUSH_ALLOWED_ENDPOINT_SUFFIXES` | 空 | — | `,` で割り、それぞれ Python の strip と lower。空のものは捨てる |
//!
//! 数の読み方は sycs-core の `Env`（Python の `envutil.env_int` と同じ規則。`1_000` は読まない）。

use sycs_core::env::Env;
use sycs_core::python_chars;
use sycs_web::proxy::python_strip;

/// プッシュ通知の設定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushSettings {
    /// 公開鍵の答えを覚えてよい秒数（`Cache-Control`）。
    pub public_key_cache_seconds: u64,
    /// 日次の通知の時（JST）。
    pub notify_hour_jst: u32,
    /// 日次の通知の分（JST）。
    pub notify_minute_jst: u32,
    /// 購読の数の上限（これ以上は新しく受けない）。
    pub max_subscriptions: i64,
    /// 受ける送り先のホストの末尾（空なら、公開アドレスならどこでも受ける）。
    pub allowed_endpoint_suffixes: Vec<String>,
}

impl Default for PushSettings {
    fn default() -> Self {
        Self::from_lookup(|_| None)
    }
}

impl PushSettings {
    /// 環境変数の引き方から読む。
    pub fn from_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String> + Clone + Send + Sync + 'static,
    {
        let env = Env::from_fn(lookup.clone());
        let cache = env.int("PUSH_PUBLIC_KEY_CACHE_SECONDS", 3600, Some(300), None);
        let hour = env.int("PUSH_NOTIFY_HOUR_JST", 11, Some(0), Some(23));
        let minute = env.int("PUSH_NOTIFY_MINUTE_JST", 0, Some(0), Some(59));
        let suffixes = lookup("PUSH_ALLOWED_ENDPOINT_SUFFIXES")
            .unwrap_or_default()
            .split(',')
            .map(python_strip)
            .filter(|part| !part.is_empty())
            .map(python_chars::lower)
            .collect();
        Self {
            public_key_cache_seconds: u64::try_from(cache).unwrap_or(300),
            notify_hour_jst: u32::try_from(hour).unwrap_or_default(),
            notify_minute_jst: u32::try_from(minute).unwrap_or_default(),
            max_subscriptions: env.int("PUSH_MAX_SUBSCRIPTIONS", 50000, Some(100), None),
            allowed_endpoint_suffixes: suffixes,
        }
    }

    /// `notify_time_jst`（`HH:MM`。Python の `f"{PUSH_NOTIFY_HOUR_JST:02d}:{PUSH_NOTIFY_MINUTE_JST:02d}"`）。
    pub fn notify_time_jst(&self) -> String {
        format!("{:02}:{:02}", self.notify_hour_jst, self.notify_minute_jst)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn settings(pairs: &[(&str, &str)]) -> PushSettings {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        PushSettings::from_lookup(move |key| map.get(key).cloned())
    }

    /// 既定・下限・上限が Python の webapp/app.py と同じこと。
    #[test]
    fn defaults_and_bounds_match_python() {
        let defaults = PushSettings::default();
        assert_eq!(defaults.public_key_cache_seconds, 3600);
        assert_eq!(defaults.notify_time_jst(), "11:00");
        assert_eq!(defaults.max_subscriptions, 50000);
        assert!(defaults.allowed_endpoint_suffixes.is_empty());
        let clamped = settings(&[
            ("PUSH_PUBLIC_KEY_CACHE_SECONDS", "10"),
            ("PUSH_NOTIFY_HOUR_JST", "24"),
            ("PUSH_NOTIFY_MINUTE_JST", "-1"),
            ("PUSH_MAX_SUBSCRIPTIONS", "5"),
        ]);
        assert_eq!(clamped.public_key_cache_seconds, 300);
        assert_eq!(clamped.notify_time_jst(), "23:00");
        assert_eq!(clamped.max_subscriptions, 100);
        assert_eq!(
            settings(&[
                ("PUSH_NOTIFY_HOUR_JST", "7"),
                ("PUSH_NOTIFY_MINUTE_JST", "5")
            ])
            .notify_time_jst(),
            "07:05"
        );
        let python = include_str!("../../../../../webapp/app.py");
        for line in [
            "env_int(\"PUSH_PUBLIC_KEY_CACHE_SECONDS\", 3600, minimum=300)",
            "env_int(\"PUSH_NOTIFY_HOUR_JST\", 11, minimum=0, maximum=23)",
            "env_int(\"PUSH_NOTIFY_MINUTE_JST\", 0, minimum=0, maximum=59)",
            "env_int(\"PUSH_MAX_SUBSCRIPTIONS\", 50000, minimum=100)",
            "part.strip().lower() for part in os.getenv(\"PUSH_ALLOWED_ENDPOINT_SUFFIXES\", \"\").split(\",\")",
        ] {
            assert!(python.contains(line), "{line}");
        }
    }

    /// 許すホストの末尾は、`,` で割って strip と lower をし、空のものを捨てる。
    #[test]
    fn suffixes_are_split_like_python() {
        let given = settings(&[(
            "PUSH_ALLOWED_ENDPOINT_SUFFIXES",
            " GoogleAPIs.com ,,\u{3000},web.push.apple.com",
        )]);
        assert_eq!(
            given.allowed_endpoint_suffixes,
            ["googleapis.com", "web.push.apple.com"]
        );
    }
}
