//! 開発者パネルのうち、管理画面の中で済むもの（rust-06 の A8）。Python の `webapp_admin/api/dev.py` の `overview`・
//! `logs`・`guild_settings`・`import_guild_settings`・`delete_cache_entry`・`purge_cache`・`trigger_signal`・
//! `test_notify`・`earthquake_replay`（と `_require_id`・`_json_body`・`_ok`・`_write_signal`・`_pending_signals`・
//! `_all_settings`・`_all_stickies`・`_discord` の GET・`VALID_TASKS`）。
//!
//! | 経路 | 確かめ | 制限 | 答え |
//! |---|---|---|---|
//! | GET /admin/api/dev/overview | 開発者 | — | Bot の参加サーバー（名前の順）・Bot 自身・設定のあるサーバー・DJAudio のキャッシュ・待っている依頼・定期の処理・環境変数・スティッキー |
//! | POST /admin/api/dev/signal/{task_name} | 開発者・CSRF | 1 分 10 回 | 定期の処理（5 種）を今すぐ（用途ごとに 1 行に畳む） |
//! | POST /admin/api/dev/test-notify/{kind} | 開発者・CSRF | 1 分 10 回 | 通知のテスト（7 種。`guild_id`・`channel_id`。1 回ごとに 1 行） |
//! | POST /admin/api/dev/earthquake-replay | 開発者・CSRF | 1 分 5 回 | 地震の電文（`event_json`・`guild_id`・`channel_id`）を流し直す（1 回ごとに 1 行） |
//! | GET /admin/api/dev/logs | 開発者 | 1 分 20 回 | `source`・`lines`・`level`・`category`・`q` → JSONL を絞る（無ければテキストの末尾） |
//! | GET /admin/api/dev/settings/{guild_id} | 開発者 | 1 分 20 回 | 1 サーバーの設定を丸ごと |
//! | POST /admin/api/dev/settings/{guild_id}/import | 開発者・CSRF | 1 分 5 回 | `settings`（512 KB まで）で丸ごと置き換える |
//! | DELETE /admin/api/dev/cache/{token} | 開発者・CSRF | 1 分 20 回 | DJAudio のキャッシュを 1 件消す（印は英数字と `_`・`-` だけ） |
//! | POST /admin/api/dev/cache/purge | 開発者・CSRF | 1 分 5 回 | 期限切れを全部消す |
//!
//! 順は Python と同じ: 確かめ（`check_dev` → `check_csrf`）→ 問い合わせの検証（422）→ デコレータの回数の制限 →
//! 係の中身（ID・本文・用途の確かめ）。どれもルーターの中の経路（既定の回数の制限は掛からない）で、答えは
//! `SafeJSONResponse`（2^53-1 を超える整数は文字。[`crate::jsonsafe`]）。
//!
//! Bot への依頼（signal・test-notify・earthquake-replay）は `dev_signal` 表に置く（[`signals`]。Bot と同じ表・同じ形・
//! 同じ中身の文字〔`json.dumps(…, ensure_ascii=False)`〕）。置けなければ 503、待っている用途を読めなければ空にする。
//! 設定は設定パネルと同じ置き場（[`crate::apps::store::SettingsStore`]。取り込みは A6 の `transact` で書き、Bot に
//! 知らせる）。Discord は公開トップやログインと同じ口（[`crate::auth::Discord`]）。
//!
//! - [`signals`] Bot への依頼の置き場（Postgres とテスト用）
//! - [`cache`] DJAudio のキャッシュの置き場（一覧・削除・掃除）
//! - [`logs`] ログの読み出しと絞り込み
//! - [`env_rows`] 環境変数の一覧
//! - [`pyjson`] Python の `json.loads`・`json.dumps` の写し（地震の電文と依頼の中身）
//!
//! 外へ出るもの（earthquakes・send-message・forward-message・news-send・channels・user）は A9（[`remote`]。経路は
//! [`routes`] の中の Python と同じ位置）。
//!
//! - [`remote`] P2P地震情報・Discord への送信と転記・ニュースの即時送信・チャンネルと利用者の参照
//! - [`news`] ニュースの RSS と Groq の要約（Bot の `news.rs` の serenity を使わない部分の写し）
//!
//! Python と違うところ（どれも画面は送らない形。各モジュールの説明にも書いた）:
//!
//! - 本文の JSON は serde_json で読む（A6 と同じ。`NaN`・単独のサロゲート・UTF-16 の本文は 400。64 ビットを超える
//!   整数は小数として読むので、数で送った ID と、取り込む設定の大きい整数は Python と変わりうる）。`event_json` の
//!   中身だけは Python と同じ読み方（[`pyjson`]）
//! - 地震の電文に単独のサロゲートがあると、Python は依頼を書くところで `UnicodeEncodeError` になる（500）。Rust も
//!   500 にするが、文に位置は入れない

pub mod cache;
pub mod env_rows;
pub mod logs;
pub mod news;
pub mod pyjson;
pub mod remote;
pub mod signals;

use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use axum::http::Method;
use regex::Regex;
use serde_json::{Map, Value};
use sqlx::PgPool;
use sycs_core::env::Env;
use sycs_core::settings::Settings;
use tracing::{error, warn};

use crate::app::{AdminApp, Handler, Reply, Req, handler};
use crate::apps::store::{self, Mutation};
use crate::auth::{self, Discord};
use crate::errors::{Crash, Failure, HttpError};
use crate::jsonsafe;
use crate::metrics::iso;
use crate::params::{self, Bounds, Field, QueryParams};
use crate::python;
use crate::routing::Route;
use crate::security;
use crate::views::Site;

use cache::DjaudioCache;
use env_rows::EnvRows;
use logs::LogQuery;
use pyjson::{LoadError, PyJson};
use remote::Remote;
use signals::{PgSignals, SignalStore, UnconfiguredSignals};

/// 定期の処理の名前と、画面の文（`VALID_TASKS`。Python の並び）。
pub const VALID_TASKS: &[(&str, &str)] = &[
    ("news_feeds", "ニュースフィードを今すぐ実行"),
    ("sticky", "スティッキーペンディング処理を実行"),
    ("djaudio_cache", "DJAudioキャッシュの期限切れを今すぐ掃除"),
    ("earthquake_reconnect", "地震WSを再接続"),
    ("user_state_repair", "ユーザー状態DBの自動修復を今すぐ実行"),
];

/// 通知のテストの種類と、人が読む名前（`services/dev_test_notify.py` の `_TEST_KINDS`。Python の並び）。
pub const TEST_KINDS: &[(&str, &str)] = &[
    ("welcome", "ウェルカム"),
    ("goodbye", "お別れ"),
    ("vc", "VC通知"),
    ("logging", "ログ出力"),
    ("sticky", "スティッキー"),
    ("reaction_roles", "リアクションロール"),
    ("tts", "読み上げ"),
];

/// signal・test-notify の 1 分あたりの上限（`@limiter.limit("10/minute")`）。
pub const SIGNAL_PER_MINUTE: u32 = 10;
/// earthquake-replay・settings の import・cache の purge の上限（`5/minute`）。
pub const HEAVY_PER_MINUTE: u32 = 5;
/// logs・settings の GET・cache の DELETE の上限（`20/minute`）。
pub const READ_PER_MINUTE: u32 = 20;
/// 取り込める設定の大きさ（UTF-8 のバイト。`_MAX_IMPORT_BYTES`）。
pub const MAX_IMPORT_BYTES: usize = 512 * 1024;
/// ID として読む長さ（`_require_id` の `sanitize(value, 20)`）。
pub const ID_LENGTH: usize = 20;
/// 地震の電文として読む長さ（`sanitize(event_json, 100000)`）。
pub const EVENT_LENGTH: usize = 100_000;

/// Bot のサーバーの一覧（`_discord("GET", "/users/@me/guilds?limit=200")`）。
pub const GUILDS_PATH: &str = "/users/@me/guilds?limit=200";
/// Bot 自身（`_discord("GET", "/users/@me")`）。
pub const BOT_USER_PATH: &str = "/users/@me";

/// 本文を JSON として読めない（`_json_body`）。
pub const UNREADABLE_JSON: &str = "JSON を解釈できませんでした。";
/// 本文が辞書でない（`_json_body`）。
pub const NOT_AN_OBJECT: &str = "JSON オブジェクトを送ってください。";
/// ID が数字でない（`_require_id` の `f"{label}は数字のIDで指定してください。"` の後ろ）。
pub const ID_SUFFIX: &str = "は数字のIDで指定してください。";
/// サーバーの ID の名前（`_require_id` の label）。
pub const GUILD_LABEL: &str = "ギルドID";
/// チャンネルの ID の名前。
pub const CHANNEL_LABEL: &str = "チャンネルID";
/// Bot のトークンが無い（`overview` の `discord_error`）。
pub const NO_BOT_TOKEN: &str = "DISCORD_BOT_TOKEN が未設定です。";
/// Bot のサーバーの一覧を取れなかった。
pub const GUILDS_UNAVAILABLE: &str =
    "Discord API からギルド一覧を取得できませんでした（ログを確認してください）。";
/// 依頼を置けなかった（`_write_signal` の 503）。
pub const SIGNAL_UNSAVED: &str =
    "Bot への依頼を保存できませんでした。データベースに接続できるか確認してください。";
/// 知らない定期の処理。
pub const UNKNOWN_TASK: &str = "不明なタスクです。";
/// 知らない通知のテスト。
pub const UNKNOWN_TEST: &str = "不明な通知テストです。";
/// 地震の電文が空。
pub const NO_EVENT: &str = "イベントJSONが必要です。";
/// 地震の電文として読めない（後ろに理由が付く）。
pub const INVALID_EVENT: &str = "無効な地震イベントJSONです: ";
/// 地震の電文に `earthquake` か `hypocenter` が無い（`ValueError` の文）。
pub const NO_HYPOCENTER: &str = "earthquake / hypocenter キーが必要です";
/// サーバーを選ばずにチャンネルを選んだ。
pub const CHANNEL_NEEDS_GUILD: &str =
    "送信先チャンネルを指定する場合は、ギルドも指定してください。";
/// 設定が無い（settings の GET）。
pub const NO_SETTINGS: &str = "そのギルドの設定が見つかりません。";
/// 取り込む設定が辞書でない。
pub const NO_SETTINGS_OBJECT: &str = "settings オブジェクトが必要です。";
/// キャッシュの印の形が違う。
pub const INVALID_TOKEN: &str = "無効なトークンです。";
/// キャッシュを 1 件消した。
pub const CACHE_DELETED: &str = "キャッシュを削除しました。";
/// 期限切れを全部消した。
pub const CACHE_PURGED: &str = "期限切れキャッシュをすべて削除しました。";
/// 単独のサロゲートを依頼に書けない（Python の `UnicodeEncodeError` にあたる。位置は入れない）。
pub const SURROGATE_UNSAVED: &str =
    "'utf-8' codec can't encode a lone surrogate: surrogates not allowed";

/// 問い合わせの `source` の形（`Query("bot", pattern=…)`。pydantic は Rust の regex で引く）。
pub const SOURCE_PATTERN: &str = "^(bot|admin|web|cdn)$";
/// `level` の形。
pub const LEVEL_PATTERN: &str = "^(DEBUG|INFO|WARNING|ERROR|CRITICAL)$";
/// `category` の形。
pub const CATEGORY_PATTERN: &str = "^[a-z_]*$";

/// Bot への依頼の中身の書き方（`dev_signals._encode` の `json.dumps(payload, ensure_ascii=False)`）。
pub const PAYLOAD_STYLE: python::Style = python::Style {
    ensure_ascii: false,
    item_separator: ", ",
    key_separator: ": ",
};

/// 開発者パネルが使うもの（Bot への依頼の置き場・DJAudio のキャッシュ・ログの置き場・環境変数の一覧と、外へ出るものの
/// 行き先〔A9〕）。[`Site`] が持ち回る。
pub struct DevPanel {
    signals: Arc<dyn SignalStore>,
    cache: DjaudioCache,
    log_dir: PathBuf,
    env: EnvRows,
    remote: Remote,
}

impl std::fmt::Debug for DevPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevPanel")
            .field("signals", &self.signals)
            .field("cache", &self.cache)
            .field("log_dir", &self.log_dir)
            .field("remote", &self.remote)
            .finish_non_exhaustive()
    }
}

impl DevPanel {
    /// 作る。外へ出るものはどこにもつながない（[`Remote::unconfigured`]。つなぐのは [`DevPanel::with_remote`]）。
    pub fn new(
        signals: Arc<dyn SignalStore>,
        cache_dir: PathBuf,
        log_dir: PathBuf,
        env: EnvRows,
    ) -> Self {
        Self {
            signals,
            cache: DjaudioCache::new(cache_dir),
            log_dir,
            env,
            remote: Remote::unconfigured(),
        }
    }

    /// 外へ出るもの（P2P地震情報・ニュースの RSS・Groq）の行き先を入れる（A9）。
    pub fn with_remote(mut self, remote: Remote) -> Self {
        self.remote = remote;
        self
    }

    /// 環境変数から作る（本番）。依頼は `pool`（`user_state_audit`）、キャッシュは `DJAUDIO_CACHE_DIR`、ログは
    /// `<SETTINGS_DIR>/logs`、外へ出るものは本物の行き先（Groq は `GROQ_*`。[`Remote::from_env`]）。
    pub fn from_env(env: &Env, pool: PgPool) -> Self {
        let cache_dir = env.path("DJAUDIO_CACHE_DIR", cache::DEFAULT_DIR);
        let log_dir = sycs_web::log_dir(env);
        Self::new(
            Arc::new(PgSignals::new(pool)),
            cache_dir,
            log_dir,
            EnvRows::from_process(),
        )
        .with_remote(Remote::from_env(env))
    }

    /// どこにもつないでいないもの（`--self-check` と、開発者パネルを使わないテスト）。
    pub fn unconfigured() -> Self {
        Self::new(
            Arc::new(UnconfiguredSignals),
            PathBuf::from(cache::DEFAULT_DIR),
            PathBuf::from("/app/data/logs"),
            EnvRows::empty(),
        )
    }

    /// 依頼を置く（`_write_signal`。置けなければ 503）。
    async fn write_signal(
        &self,
        task: &str,
        payload: &str,
        per_guild: bool,
    ) -> Result<(), Failure> {
        let written = self.signals.write(task, payload, per_guild).await;
        written.map_err(|e| {
            warn!("[DEV] Bot への依頼を保存できませんでした（{task}）: {e}");
            Failure::from(HttpError::with_detail(503, SIGNAL_UNSAVED))
        })
    }

    /// 待っている依頼の用途名（`_pending_signals`。読めなければ空）。
    async fn pending_signals(&self) -> Value {
        let tasks = match self.signals.pending().await {
            Ok(tasks) => tasks,
            Err(e) => {
                warn!("[DEV] 待っている依頼を読めませんでした: {e}");
                Vec::new()
            }
        };
        Value::Array(tasks.into_iter().map(Value::String).collect())
    }
}

/// 経路の係に [`Site`] を持たせる。
fn with_site<F, Fut>(site: &Arc<Site>, f: F) -> Handler
where
    F: Fn(Arc<AdminApp>, Req, Arc<Site>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Reply, Failure>> + Send + 'static,
{
    let site = Arc::clone(site);
    handler(move |app: Arc<AdminApp>, req: Req| f(app, req, Arc::clone(&site)))
}

/// `api/dev.py` の経路（`/admin/api/dev` の下。Python の登録の順。A8 の経路と、A9 の外へ出るもの〔[`remote`]〕。
/// パスの形が重ならないので、並びが変わっても答えは変わらない）。
pub fn routes(site: &Arc<Site>) -> Vec<Route> {
    let get = [Method::GET];
    let post = [Method::POST];
    vec![
        Route::new("/admin/api/dev/overview", &get, with_site(site, overview)),
        Route::new(
            "/admin/api/dev/earthquakes",
            &get,
            with_site(site, remote::earthquakes),
        ),
        Route::new(
            "/admin/api/dev/send-message",
            &post,
            with_site(site, remote::send_message),
        ),
        Route::new(
            "/admin/api/dev/forward-message",
            &post,
            with_site(site, remote::forward_message),
        ),
        Route::new(
            "/admin/api/dev/news-send",
            &post,
            with_site(site, remote::news_send),
        ),
        Route::new(
            "/admin/api/dev/signal/{task_name}",
            &post,
            with_site(site, trigger_signal),
        ),
        Route::new(
            "/admin/api/dev/test-notify/{kind}",
            &post,
            with_site(site, test_notify),
        ),
        Route::new(
            "/admin/api/dev/earthquake-replay",
            &post,
            with_site(site, earthquake_replay),
        ),
        Route::new(
            "/admin/api/dev/channels",
            &get,
            with_site(site, remote::channels),
        ),
        Route::new(
            "/admin/api/dev/user",
            &get,
            with_site(site, remote::user_lookup),
        ),
        Route::new("/admin/api/dev/logs", &get, with_site(site, logs)),
        Route::new(
            "/admin/api/dev/settings/{guild_id}",
            &get,
            with_site(site, guild_settings),
        ),
        Route::new(
            "/admin/api/dev/settings/{guild_id}/import",
            &post,
            with_site(site, import_guild_settings),
        ),
        Route::new(
            "/admin/api/dev/cache/{token}",
            &[Method::DELETE],
            with_site(site, delete_cache_entry),
        ),
        Route::new(
            "/admin/api/dev/cache/purge",
            &post,
            with_site(site, purge_cache),
        ),
    ]
}

/// 裏のスレッドで動かす（ファイルを読み書きする処理。Python はイベントループの上で直に読む）。
async fn blocking<T, F>(f: F) -> Result<T, Crash>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let joined = tokio::task::spawn_blocking(f).await;
    joined.map_err(|e| Crash::new("RuntimeError", format!("裏の処理が止まりました: {e}")))
}

/// `sanitize(s, max_len)`（NUL を落とし、`\r\n` と `\r` を `\n` にし、文字の数で切る）。
fn sanitize(text: &str, max_len: usize) -> String {
    let cleaned = text
        .replace('\u{0}', "")
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    cleaned.chars().take(max_len).collect()
}

/// `_require_id`（文字を 20 文字に切って前後の空白を落とし、全部が 10 進の数字〔Unicode の Nd。`re` の `\d`〕なら
/// その文字。違えば 400）。
fn require_digits(text: &str, label: &str) -> Result<String, Failure> {
    let cut = sanitize(text, ID_LENGTH);
    let text = python::strip(&cut);
    let digits = text.chars().all(|c| python::decimal_value(c).is_some());
    if !text.is_empty() && digits {
        return Ok(text.to_string());
    }
    let message = format!("{label}{ID_SUFFIX}");
    Err(HttpError::with_detail(400, &message).into())
}

/// `_require_id(body.get(key, ""), label)`（文字でない値は `sanitize` が空にするので、いつも 400）。
fn require_id(value: Option<&Value>, label: &str) -> Result<String, Failure> {
    match value {
        Some(Value::String(text)) => require_digits(text, label),
        _ => require_digits("", label),
    }
}

/// `str(body.get(key) or "").strip()`。
fn text_or_empty(value: Option<&Value>) -> String {
    match value {
        Some(value) if python::truthy(value) => python::strip(&python::str_of(value)).to_string(),
        _ => String::new(),
    }
}

/// `int(text)`（全部が 10 進の数字の文字。Unicode の数字も ASCII にして前の 0 を落とす）。
fn to_int(text: &str) -> String {
    let parsed = python::int_text(&Value::String(text.to_string()));
    parsed.unwrap_or_else(|| text.to_string())
}

/// `_json_body`（JSON の辞書だけを通す）。
///
/// フォームの本文は、`check_csrf` が `request.form()` で読み切ったあとなので、Python は JSON として読めずに 400
/// （starlette の `Stream consumed`）。Rust も同じ 400 にする（A6 の `_json_body` と同じ）。
fn json_body(req: &Req) -> Result<Map<String, Value>, Failure> {
    let unreadable = || Failure::from(HttpError::with_detail(400, UNREADABLE_JSON));
    let kind = security::content_type(&req.headers);
    if kind == "application/x-www-form-urlencoded" || kind == "multipart/form-data" {
        return Err(unreadable());
    }
    // `json.loads(bytes)` は UTF-8 の BOM を読み飛ばす。
    let body = req
        .body
        .strip_prefix(b"\xef\xbb\xbf".as_slice())
        .unwrap_or(&req.body);
    let Ok(parsed) = serde_json::from_slice::<Value>(body) else {
        return Err(unreadable());
    };
    match parsed {
        Value::Object(map) => Ok(map),
        _ => Err(HttpError::with_detail(400, NOT_AN_OBJECT).into()),
    }
}

/// `_ok(message, **extra)`（`{"ok": true, "message": …, …}`）。
fn ok(message: String, extra: Vec<(&str, Value)>) -> Reply {
    let mut pairs = vec![
        ("ok", Value::Bool(true)),
        ("message", Value::String(message)),
    ];
    pairs.extend(extra);
    jsonsafe::reply(200, python::object(pairs))
}

/// 定期の処理の画面の文（`VALID_TASKS[task]`）。
fn task_label(task: &str) -> Option<&'static str> {
    let found = VALID_TASKS.iter().find(|(name, _)| *name == task);
    found.map(|(_, label)| *label)
}

/// 通知のテストの名前（`kind_label`。`KINDS` に無ければ `None`）。
fn kind_label(kind: &str) -> Option<&'static str> {
    let found = TEST_KINDS.iter().find(|(name, _)| *name == kind);
    found.map(|(_, label)| *label)
}

/// `_discord("GET", path)`（Bot のトークンが無ければ尋ねない。400 以上・JSON でない・つながらない・null は `None`）。
async fn discord_get(discord: &Discord, path: &str) -> Option<Value> {
    if discord.config().bot_token.is_empty() {
        return None;
    }
    let got = match discord.bot_get(path).await {
        Ok(got) => got,
        Err(e) => {
            warn!("Discord API 呼び出しに失敗 GET {path}: {e}");
            return None;
        }
    };
    match got.json {
        Ok(Value::Null) => None,
        Ok(value) => Some(value),
        Err(e) => {
            warn!("Discord API が {} を返しました GET {path}: {e}", got.status);
            None
        }
    }
}

/// 並べるときの鍵（`(g.get("name") or "").lower()`。辞書でない要素・文字でない名前は Python と同じ例外）。
fn name_key(guild: &Value) -> Result<String, Crash> {
    let fields = auth::py_dict(guild)?;
    match fields.get("name") {
        Some(Value::String(name)) => Ok(name.to_lowercase()),
        Some(other) if python::truthy(other) => {
            let kind = python::type_name(other);
            let message = format!("'{kind}' object has no attribute 'lower'");
            Err(Crash::new("AttributeError", message))
        }
        _ => Ok(String::new()),
    }
}

/// 一覧の 1 件（`{"id": str(g.get("id")), "name": g.get("name") or "Unknown", "icon": g.get("icon")}`）。
fn guild_row(guild: &Value) -> Value {
    let id = python::str_of(guild.get("id").unwrap_or(&Value::Null));
    let name = guild.get("name").filter(|v| python::truthy(v)).cloned();
    let name = name.unwrap_or_else(|| Value::String("Unknown".to_string()));
    let icon = guild.get("icon").cloned().unwrap_or(Value::Null);
    python::object(vec![
        ("id", Value::String(id)),
        ("name", name),
        ("icon", icon),
    ])
}

/// 全サーバーのスティッキーの一覧（`_all_stickies`。サーバーの ID の順）。`sticky_messages` が真なのに辞書でなければ
/// Python と同じ例外（`.items()`）。
fn all_stickies(settings: Option<&Settings>) -> Result<Vec<Value>, Crash> {
    let mut rows = Vec::new();
    let Some(settings) = settings else {
        return Ok(rows);
    };
    for (guild_id, data) in &settings.guilds {
        let Value::Object(guild) = data else {
            continue;
        };
        let Some(stickies) = guild.get("sticky_messages").filter(|v| python::truthy(v)) else {
            continue;
        };
        let Value::Object(stickies) = stickies else {
            let kind = python::type_name(stickies);
            let message = format!("'{kind}' object has no attribute 'items'");
            return Err(Crash::new("AttributeError", message));
        };
        for (channel_id, sticky) in stickies {
            let Value::Object(sticky) = sticky else {
                continue;
            };
            let content = sticky.get("content").cloned();
            let content = content.unwrap_or_else(|| Value::String(String::new()));
            let message_id = sticky.get("message_id").cloned().unwrap_or(Value::Null);
            let pending = sticky.get("pending_delete").is_some_and(python::truthy);
            rows.push(python::object(vec![
                ("guild_id", Value::String(guild_id.clone())),
                ("channel_id", Value::String(channel_id.clone())),
                ("content", content),
                ("message_id", message_id),
                ("pending_delete", Value::Bool(pending)),
            ]));
        }
    }
    Ok(rows)
}

/// GET /admin/api/dev/overview（`overview`）。1 つの部分が取れなくても全体は返す（Discord・設定・依頼）。
async fn overview(app: Arc<AdminApp>, req: Req, site: Arc<Site>) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    let discord = site.discord();
    let (guilds, bot_user) = tokio::join!(
        discord_get(discord, GUILDS_PATH),
        discord_get(discord, BOT_USER_PATH),
    );
    let listed: &[Value] = match &guilds {
        Some(Value::Array(items)) => items,
        _ => &[],
    };
    // Python は並べる鍵を先に全部作る（1 件でも作れなければ、並べずに例外）。
    let mut keyed: Vec<(String, &Value)> = Vec::with_capacity(listed.len());
    for guild in listed {
        keyed.push((name_key(guild)?, guild));
    }
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    let discord_error = if discord.config().bot_token.is_empty() {
        Some(NO_BOT_TOKEN)
    } else if guilds.is_none() {
        Some(GUILDS_UNAVAILABLE)
    } else {
        None
    };
    // `_all_settings`（読み込めなければ空）。
    let settings = site.panels().settings().snapshot().await.ok();
    let dev = Arc::clone(site.dev());
    let cache = dev.cache.clone();
    let now = app.now();
    let entries = blocking(move || cache.entries(now)).await??;
    let expired = entries.iter().filter(|e| e["expired"] == true).count();
    let rows: Vec<Value> = keyed.iter().map(|(_, guild)| guild_row(guild)).collect();
    let ids: Vec<Value> = match &settings {
        Some(settings) => settings.guilds.keys().cloned().map(Value::String).collect(),
        None => Vec::new(),
    };
    let pending = dev.pending_signals().await;
    let stickies = all_stickies(settings.as_deref())?;
    let bot_user = bot_user.filter(python::truthy);
    let tasks: Map<String, Value> = VALID_TASKS
        .iter()
        .map(|(name, label)| ((*name).to_string(), Value::String((*label).to_string())))
        .collect();
    let mut payload = python::object(vec![
        (
            "bot_user",
            bot_user.unwrap_or_else(|| Value::Object(Map::new())),
        ),
        ("guilds", Value::Array(rows)),
        ("settings_guild_ids", Value::Array(ids)),
        (
            "cache",
            python::object(vec![
                ("entries", Value::Array(entries)),
                ("expired", Value::from(expired)),
            ]),
        ),
        ("pending_signals", pending),
        ("tasks", Value::Object(tasks)),
        ("env_rows", Value::Array(dev.env.rows())),
        ("stickies", Value::Array(stickies)),
    ]);
    if let (Some(message), Value::Object(map)) = (discord_error, &mut payload) {
        map.insert(
            "discord_error".to_string(),
            Value::String(message.to_string()),
        );
    }
    Ok(jsonsafe::reply(200, payload))
}

/// 問い合わせの文字の欄の `pattern`（pydantic の `string_pattern_mismatch`。長さを先に見る。欄が無ければ既定を
/// 検証せずに使う）。
fn pattern_value(
    errors: &mut Vec<Value>,
    field: Field<'_>,
    raw: Option<&str>,
    default: &str,
    max_length: Option<usize>,
    pattern: &'static str,
) -> Option<String> {
    let value = params::str_value(errors, field, raw, default, max_length)?;
    if raw.is_none() || pattern_regex(pattern).is_match(&value) {
        return Some(value);
    }
    let msg = format!("String should match pattern '{pattern}'");
    let ctx = Some(("pattern", Value::String(pattern.to_string())));
    let input = Value::String(value);
    errors.push(params::error(
        "string_pattern_mismatch",
        field,
        msg,
        input,
        ctx,
    ));
    None
}

/// 問い合わせの形の正規表現（Rust の regex。pydantic-core と同じ crate なので、`$` の扱いも同じ）。
fn pattern_regex(pattern: &'static str) -> &'static Regex {
    static COMPILED: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    let compiled = COMPILED.get_or_init(|| {
        [SOURCE_PATTERN, LEVEL_PATTERN, CATEGORY_PATTERN]
            .into_iter()
            .map(|p| {
                let regex =
                    Regex::new(p).unwrap_or_else(|e| panic!("{p} を正規表現にできない: {e}"));
                (p, regex)
            })
            .collect()
    });
    match compiled.iter().find(|(p, _)| *p == pattern) {
        Some((_, regex)) => regex,
        None => panic!("知らない形 {pattern}（コードの書き間違い）"),
    }
}

/// GET /admin/api/dev/logs（`logs`）。
async fn logs(app: Arc<AdminApp>, req: Req, site: Arc<Site>) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    let query = QueryParams::parse(req.query.as_deref());
    let mut errors = Vec::new();
    let source = pattern_value(
        &mut errors,
        Field::query("source"),
        query.get("source"),
        "bot",
        None,
        SOURCE_PATTERN,
    );
    let lines = params::int_value(
        &mut errors,
        Field::query("lines"),
        query.get("lines"),
        Some(200),
        Bounds::between(10, 1000),
    );
    let level = pattern_value(
        &mut errors,
        Field::query("level"),
        query.get("level"),
        "DEBUG",
        None,
        LEVEL_PATTERN,
    );
    let category = pattern_value(
        &mut errors,
        Field::query("category"),
        query.get("category"),
        "",
        Some(32),
        CATEGORY_PATTERN,
    );
    let q = params::str_value(
        &mut errors,
        Field::query("q"),
        query.get("q"),
        "",
        Some(200),
    );
    let (Some(source), Some(lines), Some(level), Some(category), Some(q)) =
        (source, lines, level, category, q)
    else {
        return Err(Failure::Validation(errors));
    };
    app.check_route_limit(&req, READ_PER_MINUTE)?;
    let lines = usize::try_from(lines.get().unwrap_or(200)).unwrap_or(200);
    let query = LogQuery {
        source,
        lines,
        level,
        category,
        q,
    };
    let dir = site.dev().log_dir.clone();
    let body = blocking(move || logs::read(&dir, &query)).await?;
    Ok(jsonsafe::reply(200, body))
}

/// GET /admin/api/dev/settings/{guild_id}（`guild_settings`）。設定を読み込めなければ「無い」と同じ 404。
async fn guild_settings(app: Arc<AdminApp>, req: Req, site: Arc<Site>) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    app.check_route_limit(&req, READ_PER_MINUTE)?;
    let gid = require_digits(req.param("guild_id").unwrap_or_default(), GUILD_LABEL)?;
    let settings = site.panels().settings().snapshot().await.ok();
    let data = settings.and_then(|s| s.guilds.get(&gid).cloned());
    let Some(data) = data.filter(|data| !data.is_null()) else {
        return Err(HttpError::with_detail(404, NO_SETTINGS).into());
    };
    let body = python::object(vec![("guild_id", Value::String(gid)), ("settings", data)]);
    Ok(jsonsafe::reply(200, body))
}

/// POST /admin/api/dev/settings/{guild_id}/import（`import_guild_settings`。差分ではなく丸ごと置き換える）。
async fn import_guild_settings(
    app: Arc<AdminApp>,
    req: Req,
    site: Arc<Site>,
) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    app.check_csrf(&req)?;
    app.check_route_limit(&req, HEAVY_PER_MINUTE)?;
    let gid = require_digits(req.param("guild_id").unwrap_or_default(), GUILD_LABEL)?;
    let body = json_body(&req)?;
    let Some(Value::Object(settings)) = body.get("settings").cloned() else {
        return Err(HttpError::with_detail(400, NO_SETTINGS_OBJECT).into());
    };
    let encoded = python::dumps(&Value::Object(settings.clone()), PAYLOAD_STYLE);
    if encoded.len() > MAX_IMPORT_BYTES {
        let limit = MAX_IMPORT_BYTES / 1024;
        let message = format!("設定が上限（{limit} KB）を超えています。");
        return Err(HttpError::with_detail(413, &message).into());
    }
    // `replace_guild_settings(int(gid), settings)`（`data["guilds"][str(guild_id)] = dict(new_settings)`）。
    let key = to_int(&gid);
    let stored_key = key.clone();
    let mutation: Mutation = Box::new(move |data: &mut Settings| {
        data.guilds.insert(stored_key, Value::Object(settings));
        Value::Null
    });
    if let Err(crash) = site.panels().settings().transact(mutation).await {
        error!(
            "ギルド設定のインポートに失敗 guild_id={gid}: {}: {}",
            crash.kind, crash.message
        );
        let message = format!("設定の保存に失敗しました（{}）", crash.message);
        return Err(HttpError::with_detail(500, &message).into());
    }
    store::log_write("replace_guild_settings", &key);
    Ok(ok(
        format!("ギルド {gid} の設定をインポートしました。"),
        Vec::new(),
    ))
}

/// 印の形（`re.fullmatch(r"[A-Za-z0-9_\-]+", token)`。ASCII の英数字と `_`・`-` だけ。これがパスの外へ出ない守り）。
fn valid_token(token: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    !token.is_empty() && token.chars().all(allowed)
}

/// DELETE /admin/api/dev/cache/{token}（`delete_cache_entry`）。
async fn delete_cache_entry(
    app: Arc<AdminApp>,
    req: Req,
    site: Arc<Site>,
) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    app.check_csrf(&req)?;
    app.check_route_limit(&req, READ_PER_MINUTE)?;
    let token = req.param("token").unwrap_or_default().to_string();
    if !valid_token(&token) {
        return Err(HttpError::with_detail(400, INVALID_TOKEN).into());
    }
    let cache = site.dev().cache.clone();
    let now = app.now();
    let entries = blocking(move || {
        cache.delete_entry(&token);
        cache.entries(now)
    })
    .await??;
    Ok(ok(
        CACHE_DELETED.to_string(),
        vec![("entries", Value::Array(entries))],
    ))
}

/// POST /admin/api/dev/cache/purge（`purge_cache`。裏の掃除を待たずに今すぐ）。
async fn purge_cache(app: Arc<AdminApp>, req: Req, site: Arc<Site>) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    app.check_csrf(&req)?;
    app.check_route_limit(&req, HEAVY_PER_MINUTE)?;
    let cache = site.dev().cache.clone();
    let now = app.now();
    let entries = blocking(move || {
        cache.cleanup_expired(now)?;
        cache.entries(now)
    })
    .await??;
    Ok(ok(
        CACHE_PURGED.to_string(),
        vec![("entries", Value::Array(entries))],
    ))
}

/// POST /admin/api/dev/signal/{task_name}（`trigger_signal`。`VALID_TASKS` に無い名前は 404）。
async fn trigger_signal(app: Arc<AdminApp>, req: Req, site: Arc<Site>) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    app.check_csrf(&req)?;
    app.check_route_limit(&req, SIGNAL_PER_MINUTE)?;
    let task = req.param("task_name").unwrap_or_default();
    let Some(label) = task_label(task) else {
        return Err(HttpError::with_detail(404, UNKNOWN_TASK).into());
    };
    let created_at = PyJson::Str(iso(app.now()));
    let payload = PyJson::Dict(vec![
        ("task".to_string(), PyJson::Str(task.to_string())),
        ("created_at".to_string(), created_at),
    ]);
    let text = pyjson::dumps(&payload);
    let dev = site.dev();
    dev.write_signal(task, &text, false).await?;
    let message = format!("「{label}」をキューに追加しました。数十秒以内に実行されます。");
    let pending = dev.pending_signals().await;
    Ok(ok(message, vec![("pending_signals", pending)]))
}

/// 依頼に書く ID（無ければ null）。
fn id_or_null(id: Option<&str>) -> PyJson {
    id.map_or(PyJson::Null, |id| PyJson::Int(id.to_string()))
}

/// Python の `if id:`（整数の 0 は偽）。
fn truthy_id(id: Option<&str>) -> Option<&str> {
    id.filter(|id| *id != "0")
}

/// `int(_require_id(raw, label)) if raw else None`。
fn optional_id(raw: &str, label: &str) -> Result<Option<String>, Failure> {
    if raw.is_empty() {
        return Ok(None);
    }
    Ok(Some(to_int(&require_digits(raw, label)?)))
}

/// POST /admin/api/dev/test-notify/{kind}（`test_notify`。サーバーごとの依頼なので 1 回ごとに 1 行）。
async fn test_notify(app: Arc<AdminApp>, req: Req, site: Arc<Site>) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    app.check_csrf(&req)?;
    app.check_route_limit(&req, SIGNAL_PER_MINUTE)?;
    let kind = req.param("kind").unwrap_or_default();
    let Some(label) = kind_label(kind) else {
        return Err(HttpError::with_detail(404, UNKNOWN_TEST).into());
    };
    let body = json_body(&req)?;
    let guild = to_int(&require_id(body.get("guild_id"), GUILD_LABEL)?);
    let raw_channel = text_or_empty(body.get("channel_id"));
    let channel = optional_id(&raw_channel, CHANNEL_LABEL)?;
    let payload = PyJson::Dict(vec![
        ("guild_id".to_string(), PyJson::Int(guild.clone())),
        ("channel_id".to_string(), id_or_null(channel.as_deref())),
        ("created_at".to_string(), PyJson::Str(iso(app.now()))),
    ]);
    let dev = site.dev();
    let task = format!("test_{kind}");
    dev.write_signal(&task, &pyjson::dumps(&payload), true)
        .await?;
    let target = match truthy_id(channel.as_deref()) {
        Some(channel) => format!("ギルド {guild} のチャンネル {channel}（設定は無視）"),
        None => format!("ギルド {guild}"),
    };
    let message = format!("「{label}」のテストをキューに追加しました。（送信先: {target}）");
    let pending = dev.pending_signals().await;
    Ok(ok(message, vec![("pending_signals", pending)]))
}

/// POST /admin/api/dev/earthquake-replay（`earthquake_replay`。送り先が中身にしかないので 1 回ごとに 1 行）。
async fn earthquake_replay(
    app: Arc<AdminApp>,
    req: Req,
    site: Arc<Site>,
) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    app.check_csrf(&req)?;
    app.check_route_limit(&req, HEAVY_PER_MINUTE)?;
    let body = json_body(&req)?;
    let raw = match body.get("event_json") {
        Some(Value::String(text)) => sanitize(text, EVENT_LENGTH),
        _ => String::new(),
    };
    let event_json = python::strip(&raw);
    if event_json.is_empty() {
        return Err(HttpError::with_detail(400, NO_EVENT).into());
    }
    let loaded = match pyjson::loads(event_json) {
        Ok(loaded) => loaded,
        Err(LoadError::Decode(reason) | LoadError::Value(reason)) => {
            let message = format!("{INVALID_EVENT}{reason}");
            return Err(HttpError::with_detail(400, &message).into());
        }
        Err(LoadError::Recursion(reason)) => {
            return Err(Crash::new("RecursionError", reason).into());
        }
    };
    let data = loaded.value;
    if !data.is_dict() {
        let kind = data.type_name();
        let message = format!("'{kind}' object has no attribute 'get'");
        return Err(Crash::new("AttributeError", message).into());
    }
    let quake = data.get("earthquake");
    let hypocenter = quake.and_then(|quake| quake.get("hypocenter"));
    if !hypocenter.is_some_and(PyJson::is_dict) {
        let message = format!("{INVALID_EVENT}{NO_HYPOCENTER}");
        return Err(HttpError::with_detail(400, &message).into());
    }
    let raw_guild = text_or_empty(body.get("guild_id"));
    let guild = optional_id(&raw_guild, GUILD_LABEL)?;
    let raw_channel = text_or_empty(body.get("channel_id"));
    if !raw_channel.is_empty() && guild.is_none() {
        return Err(HttpError::with_detail(400, CHANNEL_NEEDS_GUILD).into());
    }
    let channel = optional_id(&raw_channel, CHANNEL_LABEL)?;
    if loaded.lone_surrogate {
        return Err(Crash::new("UnicodeEncodeError", SURROGATE_UNSAVED).into());
    }
    let payload = PyJson::Dict(vec![
        ("event".to_string(), data),
        ("guild_id".to_string(), id_or_null(guild.as_deref())),
        ("channel_id".to_string(), id_or_null(channel.as_deref())),
    ]);
    let dev = site.dev();
    let text = pyjson::dumps(&payload);
    dev.write_signal("eq_replay", &text, true).await?;
    let shown_guild = guild.as_deref().unwrap_or("None");
    let target = match (truthy_id(channel.as_deref()), truthy_id(guild.as_deref())) {
        (Some(channel), _) => {
            format!("ギルド {shown_guild} のチャンネル {channel}（地震アラート設定は無視）")
        }
        (None, Some(guild)) => format!("ギルド {guild}"),
        (None, None) => "全サーバー".to_string(),
    };
    let message = format!(
        "地震速報をリプレイキューに追加しました（送信先: {target}）。数十秒以内に通知が送信されます。"
    );
    let pending = dev.pending_signals().await;
    Ok(ok(message, vec![("pending_signals", pending)]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::{LEGACY_PANELS, default_routes};

    const DEV_PY: &str = include_str!("../../../../../webapp_admin/api/dev.py");
    const TEST_NOTIFY_PY: &str = include_str!("../../../../../services/dev_test_notify.py");

    /// 経路が Python の登録の順（api/users の後ろ、旧 URL の前。dev の中は Python の並び）に入り、既定の回数の制限が
    /// 掛からず、405 の `Allow` が Python と同じこと。`/cache/purge` は `/cache/{token}` の後ろ（GET すると
    /// `Allow: DELETE`、DELETE すると印の `purge` を消しにいく。Python と同じ）。
    #[test]
    fn the_routes_follow_the_python_order() {
        let routes = default_routes(&crate::views::tests::test_site());
        let position = |path: &str| {
            routes
                .iter()
                .position(|route| route.template() == path)
                .unwrap_or_else(|| panic!("{path} が無い"))
        };
        let first = position("/admin/api/dev/overview");
        assert!(position("/admin/api/users/state") < first);
        assert!(position("/admin/api/dev/cache/purge") < position(LEGACY_PANELS[0].0));
        let want = [
            ("/admin/api/dev/overview", "GET"),
            ("/admin/api/dev/earthquakes", "GET"),
            ("/admin/api/dev/send-message", "POST"),
            ("/admin/api/dev/forward-message", "POST"),
            ("/admin/api/dev/news-send", "POST"),
            ("/admin/api/dev/signal/{task_name}", "POST"),
            ("/admin/api/dev/test-notify/{kind}", "POST"),
            ("/admin/api/dev/earthquake-replay", "POST"),
            ("/admin/api/dev/channels", "GET"),
            ("/admin/api/dev/user", "GET"),
            ("/admin/api/dev/logs", "GET"),
            ("/admin/api/dev/settings/{guild_id}", "GET"),
            ("/admin/api/dev/settings/{guild_id}/import", "POST"),
            ("/admin/api/dev/cache/{token}", "DELETE"),
            ("/admin/api/dev/cache/purge", "POST"),
        ];
        let ours: Vec<(&str, String, bool)> = routes[first..first + want.len()]
            .iter()
            .map(|route| (route.template(), route.allow(), route.default_limit()))
            .collect();
        let want: Vec<(&str, String, bool)> = want
            .iter()
            .map(|(path, allow)| (*path, (*allow).to_string(), false))
            .collect();
        assert_eq!(ours, want);
        // Python の宣言も同じ並び（`/cache/{token}` が `/cache/purge` より前）。
        let mut from = 0;
        for declared in [
            "@router.get(\"/overview\")",
            "@router.get(\"/earthquakes\")",
            "@router.post(\"/send-message\")",
            "@router.post(\"/forward-message\")",
            "@router.post(\"/news-send\")",
            "@router.post(\"/signal/{task_name}\")",
            "@router.post(\"/test-notify/{kind}\")",
            "@router.post(\"/earthquake-replay\")",
            "@router.get(\"/channels\")",
            "@router.get(\"/user\")",
            "@router.get(\"/logs\")",
            "@router.get(\"/settings/{guild_id}\")",
            "@router.post(\"/settings/{guild_id}/import\")",
            "@router.delete(\"/cache/{token}\")",
            "@router.post(\"/cache/purge\")",
        ] {
            let at = DEV_PY[from..]
                .find(declared)
                .unwrap_or_else(|| panic!("{declared}"));
            from += at;
        }
    }

    /// 経路ごとの回数の制限が、Python のデコレータと同じ数であること（デコレータは経路の宣言のすぐ下）。
    #[test]
    fn the_limits_match_the_python_decorators() {
        for (route, limit) in [
            ("@router.post(\"/signal/{task_name}\")", SIGNAL_PER_MINUTE),
            ("@router.post(\"/test-notify/{kind}\")", SIGNAL_PER_MINUTE),
            ("@router.post(\"/earthquake-replay\")", HEAVY_PER_MINUTE),
            ("@router.get(\"/logs\")", READ_PER_MINUTE),
            ("@router.get(\"/settings/{guild_id}\")", READ_PER_MINUTE),
            (
                "@router.post(\"/settings/{guild_id}/import\")",
                HEAVY_PER_MINUTE,
            ),
            ("@router.delete(\"/cache/{token}\")", READ_PER_MINUTE),
            ("@router.post(\"/cache/purge\")", HEAVY_PER_MINUTE),
        ] {
            let decorated = format!("{route}\n@limiter.limit(\"{limit}/minute\")");
            assert!(DEV_PY.contains(&decorated), "{decorated}");
        }
        let overview = "@router.get(\"/overview\")\nasync def overview(";
        assert!(DEV_PY.contains(overview), "overview に制限が付いた");
        assert!(DEV_PY.contains(&format!(
            "_MAX_IMPORT_BYTES = {} * 1024",
            MAX_IMPORT_BYTES / 1024
        )));
        assert!(DEV_PY.contains(&format!("sanitize(value or \"\", {ID_LENGTH})")));
        assert!(DEV_PY.contains(&format!(
            "sanitize(body.get(\"event_json\", \"\"), {EVENT_LENGTH})"
        )));
    }

    /// 表（定期の処理・通知のテストの種類）が Python と同じ並び・同じ文であること。
    #[test]
    fn the_tables_match_python() {
        let mut from = 0;
        for (name, label) in VALID_TASKS {
            let line = format!("\"{name}\": \"{label}\",");
            let at = DEV_PY[from..]
                .find(&line)
                .unwrap_or_else(|| panic!("{line}"));
            from += at;
        }
        let mut from = 0;
        for (name, label) in TEST_KINDS {
            let line = format!("\"{name}\": \"{label}\",");
            let at = TEST_NOTIFY_PY[from..]
                .find(&line)
                .unwrap_or_else(|| panic!("{line}"));
            from += at;
        }
        let kinds = TEST_NOTIFY_PY
            .find("_TEST_KINDS: dict[str, str] = {")
            .unwrap();
        let block = &TEST_NOTIFY_PY[kinds..];
        let block = &block[..block.find('}').unwrap()];
        assert_eq!(block.matches("\": \"").count(), TEST_KINDS.len());
    }

    /// 断る文・知らせる文が Python のソースと同じであること（打ち間違いで画面の文が変わらないように）。
    #[test]
    fn the_messages_match_python() {
        for text in [
            UNREADABLE_JSON,
            NOT_AN_OBJECT,
            ID_SUFFIX,
            GUILD_LABEL,
            CHANNEL_LABEL,
            NO_BOT_TOKEN,
            GUILDS_UNAVAILABLE,
            SIGNAL_UNSAVED,
            UNKNOWN_TASK,
            UNKNOWN_TEST,
            NO_EVENT,
            INVALID_EVENT,
            NO_HYPOCENTER,
            CHANNEL_NEEDS_GUILD,
            NO_SETTINGS,
            NO_SETTINGS_OBJECT,
            INVALID_TOKEN,
            CACHE_DELETED,
            CACHE_PURGED,
            SOURCE_PATTERN,
            LEVEL_PATTERN,
            CATEGORY_PATTERN,
            GUILDS_PATH,
            "をキューに追加しました。数十秒以内に実行されます。",
            "」のテストをキューに追加しました。（送信先: {target}）",
            "のチャンネル {channel_id}（設定は無視）",
            "のチャンネル {channel_id}（地震アラート設定は無視）",
            "地震速報をリプレイキューに追加しました（送信先: {target}）。数十秒以内に通知が送信されます。",
            "\"全サーバー\"",
            "の設定をインポートしました。",
            "設定の保存に失敗しました（{exc}）",
            "設定が上限（{_MAX_IMPORT_BYTES // 1024} KB）を超えています。",
        ] {
            assert!(DEV_PY.contains(text), "{text}");
        }
    }

    /// ID の読み方（`_require_id`）: 全角などの 10 進の数字も通し、前後の空白を落とし、20 文字で切ってから見る。
    /// 文字でない値は空として断る。
    #[test]
    fn ids_are_read_like_require_id() {
        let ok = |text: &str| require_digits(text, GUILD_LABEL).unwrap();
        assert_eq!(ok(" 123 "), "123");
        assert_eq!(ok("１２３"), "１２３");
        assert_eq!(to_int("０１２"), "12");
        assert_eq!(ok(&"9".repeat(25)), "9".repeat(20));
        assert!(require_digits("12a", GUILD_LABEL).is_err());
        assert!(require_digits("", GUILD_LABEL).is_err());
        assert!(require_digits("1.5", GUILD_LABEL).is_err());
        assert!(require_id(Some(&Value::from(123)), GUILD_LABEL).is_err());
        assert!(require_id(None, GUILD_LABEL).is_err());
        assert_eq!(text_or_empty(Some(&Value::from(123))), "123");
        assert_eq!(text_or_empty(Some(&Value::from(0))), "");
        assert_eq!(text_or_empty(Some(&Value::String(" 7 ".to_string()))), "7");
        assert!(valid_token("abc_DEF-123"));
        assert!(!valid_token("a.b"));
        assert!(!valid_token(""));
        assert!(!valid_token("あ"));
    }
}
