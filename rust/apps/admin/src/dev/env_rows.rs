//! 開発者パネルの環境変数の一覧。Python の `webapp_admin/api/dev.py` の `_env_rows`・`_resolve_env_value`・
//! `_normalize_env_value` と、表 `_ENV_DISPLAY`・`_ENV_ALIASES`・`_CONFIG_ENV_ATTRS`（並びも同じ）。
//!
//! 1 行は `{"key", "value", "status", "secret"}`。値の決め方は Python と同じ順:
//!
//! 1. 環境変数（要求のたびに読む）。名前、別名（`ADMIN_FLASK_SECRET_KEY` には `FLASK_SECRET_KEY`）の順に、前後の空白を
//!    落として空でない最初のもの
//! 2. 無ければ `config.py` が起動のときに決めた値（[`ConfigValues`]。`_CONFIG_ENV_ATTRS` の 9 つだけ）。
//!    `DJAUDIO_BASE_URL`・`DJAUDIO_CACHE_DIR`・`METALS_SITE_URL`・`ADMIN_SITE_URL` は既定があるので、環境変数が無くても
//!    ここで「set」になる（Python と同じ）
//! 3. それも無ければ表示の既定（`DJAUDIO_CACHE_TTL_SECONDS` など。「default」）、無ければ「missing」（値は null）
//!
//! 秘密の値は先頭 4 文字と `*`（4 文字を超えた分、20 個まで）だけ。4 文字以下なら `****`。文字の数は Unicode の文字で
//! 数える（Python の `len`）。

use std::sync::Arc;

use serde_json::Value;

use crate::python;

/// 一覧に出す環境変数と、値を伏せるか（`_ENV_DISPLAY`）。
pub const ENV_DISPLAY: &[(&str, bool)] = &[
    ("DISCORD_BOT_TOKEN", true),
    ("DISCORD_CLIENT_ID", false),
    ("DISCORD_CLIENT_SECRET", true),
    ("ADMIN_FLASK_SECRET_KEY", true),
    ("OPENAI_API_KEY", true),
    ("GROQ_API_KEY", true),
    ("VIRUSTOTAL_API_KEY", true),
    ("METALPRICE_API_KEY", true),
    ("USER_STATE_POSTGRES_DSN", true),
    ("USER_STATE_POSTGRES_HOST", false),
    ("USER_STATE_POSTGRES_PORT", false),
    ("USER_STATE_POSTGRES_DB", false),
    ("USER_STATE_POSTGRES_USER", false),
    ("USER_STATE_POSTGRES_PASSWORD", true),
    ("USER_STATE_POSTGRES_PASSWORD_FILE", false),
    ("USER_STATE_SYNC_ON_READY", false),
    ("USER_STATE_SYNC_DELAY_SECONDS", false),
    ("USER_STATE_SYNC_GUILD_PAUSE_SECONDS", false),
    ("USER_STATE_SYNC_MAX_MEMBERS_PER_GUILD", false),
    ("USER_STATE_AUTO_REPAIR_ENABLED", false),
    ("USER_STATE_AUTO_REPAIR_INTERVAL_SECONDS", false),
    ("USER_STATE_AUTO_REPAIR_START_DELAY_SECONDS", false),
    ("USER_STATE_AUTO_REPAIR_MAX_ROWS_PER_GUILD", false),
    ("USER_STATE_AUTO_REPAIR_WRITE_EVENTS", false),
    ("USER_STATE_RETENTION_DAYS", false),
    ("USER_STATE_CLEANUP_INTERVAL_SECONDS", false),
    ("METAL_AUTO_REPAIR_ENABLED", false),
    ("METAL_AUTO_REPAIR_INTERVAL_MINUTES", false),
    ("METAL_AUTO_REPAIR_FORCE_FORECAST_REFRESH", false),
    ("SETTINGS_DIR", false),
    ("DJAUDIO_BASE_URL", false),
    ("DJAUDIO_CACHE_DIR", false),
    ("DJAUDIO_CACHE_TTL_SECONDS", false),
    ("FLASK_SECURE_COOKIES", false),
    ("ADMIN_SITE_URL", false),
    ("METALS_SITE_URL", false),
];

/// 旧名や運用時の別名（`_ENV_ALIASES`）。
pub const ENV_ALIASES: &[(&str, &[&str])] = &[("ADMIN_FLASK_SECRET_KEY", &["FLASK_SECRET_KEY"])];

/// `config.py` の解決済みの値も見る名前（`_CONFIG_ENV_ATTRS`。名前と属性は同じ）。
pub const CONFIG_ENV_ATTRS: &[&str] = &[
    "DISCORD_BOT_TOKEN",
    "OPENAI_API_KEY",
    "GROQ_API_KEY",
    "VIRUSTOTAL_API_KEY",
    "METALPRICE_API_KEY",
    "DJAUDIO_BASE_URL",
    "DJAUDIO_CACHE_DIR",
    "METALS_SITE_URL",
    "ADMIN_SITE_URL",
];

/// `config.DJAUDIO_BASE_URL` の既定。
pub const DEFAULT_DJAUDIO_BASE_URL: &str = "http://localhost:5001";
/// `config.METALS_SITE_URL` の既定。
pub const DEFAULT_METALS_SITE_URL: &str = "https://metals.kawasaki-n3t.f5.si/";
/// `config.ADMIN_SITE_URL` の既定。
pub const DEFAULT_ADMIN_SITE_URL: &str = "https://vol.kawasaki-n3t.f5.si/admin/login";
/// `config.DJAUDIO_CACHE_TTL` の既定（秒）。
pub const DEFAULT_DJAUDIO_CACHE_TTL: &str = "600";

/// 環境変数の引き方（名前 → 生の値）。
pub type Lookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// `str(Path(text))`（pathlib の書き方: `//` を 1 つにし、`.` の区切りと末尾の `/` を落とす。頭がちょうど `//` の
/// ときだけ 2 つ残す。空になれば `.`）。
pub fn python_path(text: &str) -> String {
    let head = if text.starts_with("//") && !text.starts_with("///") {
        "//"
    } else if text.starts_with('/') {
        "/"
    } else {
        ""
    };
    let parts: Vec<&str> = text
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let joined = format!("{head}{}", parts.join("/"));
    if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

/// `envutil.env_raw`（前後の空白を落として空なら無い）。
fn env_raw(lookup: &dyn Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    let value = lookup(key)?;
    let stripped = python::strip(&value);
    (!stripped.is_empty()).then(|| stripped.to_string())
}

/// `env_int(key, default, minimum=0)` を文字にしたもの（`int(raw, 10)` で読めなければ既定、負なら 0）。
fn env_nonnegative(lookup: &dyn Fn(&str) -> Option<String>, key: &str, default: &str) -> String {
    let Some(raw) = env_raw(lookup, key) else {
        return default.to_string();
    };
    match python::int_text(&Value::String(raw)) {
        Some(text) if text.starts_with('-') => "0".to_string(),
        Some(text) => text,
        None => default.to_string(),
    }
}

/// `config.py` が起動のときに決めた値（`_CONFIG_ENV_ATTRS` の属性と、`_env_rows` の表示の既定）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigValues {
    attrs: Vec<(&'static str, Option<String>)>,
    defaults: Vec<(&'static str, String)>,
}

impl ConfigValues {
    /// 引き方を渡して決める（Python の `config.py` の読み方。本番はプロセスの環境変数）。
    pub fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Self {
        let raw = |key: &str| env_raw(lookup, key);
        let base_url =
            raw("DJAUDIO_BASE_URL").unwrap_or_else(|| DEFAULT_DJAUDIO_BASE_URL.to_string());
        let base_url = base_url.trim_end_matches('/').to_string();
        let cache_dir =
            raw("DJAUDIO_CACHE_DIR").unwrap_or_else(|| super::cache::DEFAULT_DIR.to_string());
        let cache_dir = python_path(&cache_dir);
        let metals = raw("METALS_SITE_URL").unwrap_or_else(|| DEFAULT_METALS_SITE_URL.to_string());
        let metals = format!("{}/", metals.trim_end_matches('/'));
        let admin = raw("ADMIN_SITE_URL").unwrap_or_else(|| DEFAULT_ADMIN_SITE_URL.to_string());
        let ttl = env_nonnegative(
            lookup,
            "DJAUDIO_CACHE_TTL_SECONDS",
            DEFAULT_DJAUDIO_CACHE_TTL,
        );
        let attrs = vec![
            ("DISCORD_BOT_TOKEN", raw("DISCORD_BOT_TOKEN")),
            ("OPENAI_API_KEY", raw("OPENAI_API_KEY")),
            ("GROQ_API_KEY", raw("GROQ_API_KEY")),
            ("VIRUSTOTAL_API_KEY", raw("VIRUSTOTAL_API_KEY")),
            ("METALPRICE_API_KEY", raw("METALPRICE_API_KEY")),
            ("DJAUDIO_BASE_URL", Some(base_url.clone())),
            ("DJAUDIO_CACHE_DIR", Some(cache_dir.clone())),
            ("METALS_SITE_URL", Some(metals.clone())),
            ("ADMIN_SITE_URL", Some(admin.clone())),
        ];
        let defaults = vec![
            ("DJAUDIO_BASE_URL", base_url),
            ("DJAUDIO_CACHE_DIR", cache_dir),
            ("DJAUDIO_CACHE_TTL_SECONDS", ttl),
            ("METALS_SITE_URL", metals),
            ("ADMIN_SITE_URL", admin),
        ];
        Self { attrs, defaults }
    }

    /// `getattr(cfg, attr)` の `str()`（`_CONFIG_ENV_ATTRS` に無い名前・値が None なら `None`）。
    fn attr(&self, key: &str) -> Option<&str> {
        let found = self.attrs.iter().find(|(name, _)| *name == key);
        found.and_then(|(_, value)| value.as_deref())
    }

    /// 表示の既定（`defaults` に無い名前なら `None`）。
    fn default_of(&self, key: &str) -> Option<&str> {
        let found = self.defaults.iter().find(|(name, _)| *name == key);
        found.map(|(_, value)| value.as_str())
    }
}

/// 環境変数の一覧を作るもの。
pub struct EnvRows {
    lookup: Lookup,
    config: ConfigValues,
}

impl std::fmt::Debug for EnvRows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvRows")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl EnvRows {
    /// 作る。`lookup` は要求のたびに読む環境変数、`config` は起動のときに決めた値。
    pub fn new(lookup: Lookup, config: ConfigValues) -> Self {
        Self { lookup, config }
    }

    /// このプロセスの環境変数から作る（本番）。
    pub fn from_process() -> Self {
        let lookup: Lookup = Arc::new(|key: &str| std::env::var(key).ok());
        let config = ConfigValues::from_lookup(&*lookup);
        Self::new(lookup, config)
    }

    /// どの環境変数も無いもの（`--self-check` と、開発者パネルを使わないテスト）。
    pub fn empty() -> Self {
        let lookup: Lookup = Arc::new(|_: &str| None);
        let config = ConfigValues::from_lookup(&*lookup);
        Self::new(lookup, config)
    }

    /// `_resolve_env_value`（環境変数 → 別名 → config の値。前後の空白を落として空なら無い）。
    fn resolve(&self, key: &str) -> Option<String> {
        let aliases = ENV_ALIASES.iter().find(|(name, _)| *name == key);
        let aliases = aliases.map_or(&[][..], |(_, names)| *names);
        for candidate in std::iter::once(key).chain(aliases.iter().copied()) {
            if let Some(value) = env_raw(&*self.lookup, candidate) {
                return Some(value);
            }
        }
        let value = python::strip(self.config.attr(key)?);
        (!value.is_empty()).then(|| value.to_string())
    }

    /// `_env_rows`。
    pub fn rows(&self) -> Vec<Value> {
        let mut rows = Vec::with_capacity(ENV_DISPLAY.len());
        for &(key, secret) in ENV_DISPLAY {
            let (value, status) = match self.resolve(key) {
                Some(value) => (Value::String(shown(&value, secret)), "set"),
                None => match self.config.default_of(key) {
                    Some(value) => (Value::String(value.to_string()), "default"),
                    None => (Value::Null, "missing"),
                },
            };
            rows.push(python::object(vec![
                ("key", Value::String(key.to_string())),
                ("value", value),
                ("status", Value::String(status.to_string())),
                ("secret", Value::Bool(secret)),
            ]));
        }
        rows
    }
}

/// 表示する値（秘密は先頭 4 文字と `*` を 20 個まで。4 文字以下なら `****`）。
fn shown(value: &str, secret: bool) -> String {
    if !secret {
        return value.to_string();
    }
    let count = value.chars().count();
    if count <= 4 {
        return "****".to_string();
    }
    let head: String = value.chars().take(4).collect();
    let stars = "*".repeat((count - 4).min(20));
    format!("{head}{stars}")
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const DEV_PY: &str = include_str!("../../../../../webapp_admin/api/dev.py");
    const CONFIG_PY: &str = include_str!("../../../../../config.py");

    /// Python のソースの `head`（`name: 型 = [` など）のあとから、最初の閉じ括弧の前までを切り出す。
    fn block<'a>(source: &'a str, head: &str, close: char) -> &'a str {
        let start = source.find(head).unwrap_or_else(|| panic!("{head} が無い"));
        let body = &source[start + head.len()..];
        &body[..body.find(close).unwrap_or(body.len())]
    }

    /// 表が Python の `_ENV_DISPLAY`・`_ENV_ALIASES`・`_CONFIG_ENV_ATTRS` と同じ並び・同じ中身であること。
    ///
    /// Python に環境変数を足して Rust が知らなければ、画面の一覧から黙って欠ける。
    #[test]
    fn the_tables_match_python() {
        let display = block(DEV_PY, "_ENV_DISPLAY: list[tuple[str, bool]] = [", ']');
        let lines: Vec<&str> = display
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let want: Vec<String> = ENV_DISPLAY
            .iter()
            .map(|(key, secret)| {
                let flag = if *secret { "True" } else { "False" };
                format!("(\"{key}\", {flag}),")
            })
            .collect();
        assert_eq!(lines, want);
        let aliases = block(DEV_PY, "_ENV_ALIASES: dict[str, tuple[str, ...]] = {", '}');
        assert!(aliases.contains("\"ADMIN_FLASK_SECRET_KEY\": (\"FLASK_SECRET_KEY\",),"));
        assert_eq!(aliases.matches(": (").count(), ENV_ALIASES.len());
        let attrs = block(DEV_PY, "_CONFIG_ENV_ATTRS: dict[str, str] = {", '}');
        for key in CONFIG_ENV_ATTRS {
            assert!(attrs.contains(&format!("\"{key}\": \"{key}\",")), "{key}");
        }
        assert_eq!(attrs.matches("\": \"").count(), CONFIG_ENV_ATTRS.len());
    }

    /// config.py の既定が Python のソースと同じこと。
    #[test]
    fn the_defaults_match_config_py() {
        let base = format!("(env_raw(\"DJAUDIO_BASE_URL\") or \"{DEFAULT_DJAUDIO_BASE_URL}\")");
        assert!(CONFIG_PY.contains(&base));
        let metals = format!("(env_raw(\"METALS_SITE_URL\") or \"{DEFAULT_METALS_SITE_URL}\")");
        assert!(CONFIG_PY.contains(&metals));
        let admin = format!("env_raw(\"ADMIN_SITE_URL\") or \"{DEFAULT_ADMIN_SITE_URL}\"");
        assert!(CONFIG_PY.contains(&admin));
        let ttl = format!(
            "env_int(\"DJAUDIO_CACHE_TTL_SECONDS\", {DEFAULT_DJAUDIO_CACHE_TTL}, minimum=0)"
        );
        assert!(CONFIG_PY.contains(&ttl));
        assert!(
            CONFIG_PY.contains("Path(__file__).resolve().parent / \"data\" / \"djaudio_cache\"")
        );
    }

    /// pathlib の書き方（重なった `/`・`.`・末尾の `/`・頭の `//`）。
    #[test]
    fn paths_are_written_like_pathlib() {
        assert_eq!(python_path("/srv//data/./cache/"), "/srv/data/cache");
        assert_eq!(python_path("//srv/x"), "//srv/x");
        assert_eq!(python_path("///srv/x"), "/srv/x");
        assert_eq!(python_path("./data"), "data");
        assert_eq!(python_path("."), ".");
        assert_eq!(python_path("a/../b"), "a/../b");
    }

    /// 値の決め方（環境変数 → 別名 → config の値 → 表示の既定 → missing）と伏せ方。
    #[test]
    fn rows_resolve_and_mask_like_python() {
        let base: HashMap<&str, &str> = [
            ("DISCORD_BOT_TOKEN", "abcdefghij"),
            ("DJAUDIO_BASE_URL", "https://dl.example.test//"),
            ("DJAUDIO_CACHE_TTL_SECONDS", "-5"),
        ]
        .into_iter()
        .collect();
        let config =
            ConfigValues::from_lookup(&|key: &str| base.get(key).map(|v| (*v).to_string()));
        let now: HashMap<&'static str, &'static str> = [
            ("FLASK_SECRET_KEY", " 0123456789012345678901234567890 "),
            ("OPENAI_API_KEY", "abcd"),
            ("USER_STATE_POSTGRES_PORT", " 5432 "),
            ("USER_STATE_SYNC_ON_READY", "   "),
        ]
        .into_iter()
        .collect();
        let rows = EnvRows::new(
            Arc::new(move |key: &str| now.get(key).map(|v| (*v).to_string())),
            config,
        );
        let table: HashMap<String, (Value, String)> = rows
            .rows()
            .into_iter()
            .map(|row| {
                let key = row["key"].as_str().unwrap().to_string();
                let status = row["status"].as_str().unwrap().to_string();
                (key, (row["value"].clone(), status))
            })
            .collect();
        let get = |key: &str| table[key].clone();
        let set = |value: &str| (Value::String(value.to_string()), "set".to_string());
        assert_eq!(get("DISCORD_BOT_TOKEN"), set("abcd******"));
        let alias = format!("0123{}", "*".repeat(20));
        assert_eq!(get("ADMIN_FLASK_SECRET_KEY"), set(&alias));
        assert_eq!(get("OPENAI_API_KEY"), set("****"));
        assert_eq!(get("USER_STATE_POSTGRES_PORT"), set("5432"));
        assert_eq!(get("DJAUDIO_BASE_URL"), set("https://dl.example.test"));
        assert_eq!(get("ADMIN_SITE_URL"), set(DEFAULT_ADMIN_SITE_URL));
        let ttl = (Value::String("0".to_string()), "default".to_string());
        assert_eq!(get("DJAUDIO_CACHE_TTL_SECONDS"), ttl);
        let missing = (Value::Null, "missing".to_string());
        assert_eq!(get("USER_STATE_SYNC_ON_READY"), missing);
        assert_eq!(rows.rows().len(), ENV_DISPLAY.len());
    }
}
