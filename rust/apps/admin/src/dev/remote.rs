//! 開発者パネルのうち、外へ出るもの（rust-06 の A9）。Python の `webapp_admin/api/dev.py` の `earthquakes`・
//! `send_message`・`forward_message`・`news_send`・`channels`・`user_lookup`（と `describe_exception`・`_discord` の
//! POST・`SCALE_LABELS`・`_MESSAGE_URL_PATTERN`）。
//!
//! | 経路 | 確かめ | 制限 | 答え |
//! |---|---|---|---|
//! | GET /admin/api/dev/earthquakes | 開発者 | 1 分 10 回 | `limit`（1〜20、既定 5）→ P2P地震情報の直近の地震（`events`）と、取れなかった理由（`error`） |
//! | POST /admin/api/dev/send-message | 開発者・CSRF | 1 分 10 回 | `channel_id`・`content`（2000 文字まで）→ Discord に送る |
//! | POST /admin/api/dev/forward-message | 開発者・CSRF | 1 分 10 回 | `message_url`・`target_channel_id` → 元の本文だけを転記する |
//! | POST /admin/api/dev/news-send | 開発者・CSRF | 1 分 5 回 | `channel_id`・`query` → ニュースの RSS の 1 件目を、Groq の要約を付けて送る |
//! | GET /admin/api/dev/channels | 開発者 | 1 分 30 回 | `guild_id` → テキストとボイスのチャンネル（名前の順。設定パネルと同じ使い回し） |
//! | GET /admin/api/dev/user | 開発者 | 1 分 20 回 | `user_id` → 利用者の情報（作られた時刻は ID から） |
//!
//! 順は Python と同じ: 確かめ（`check_dev` → `check_csrf`）→ 問い合わせの検証（422）→ デコレータの回数の制限 →
//! 係の中身。答えは `SafeJSONResponse`（[`crate::jsonsafe`]）。Discord は A3・A5 と同じ口（[`crate::auth::Discord`]）、
//! チャンネルの一覧は設定パネルの使い回し（[`crate::apps::choices::ChannelCache`]。Python も同じ
//! `_fetch_guild_channels`）。ニュースは [`super::news`]、Groq は Bot と同じソースの [`crate::groq`]。
//!
//! 基準は `tests/fixtures/dev_remote/`（本物の Python を偽物の Discord・P2P地震情報・ニュースの RSS・Groq に当てた答え）。
//!
//! Python と違うところ（どれも画面には出にくい形。HANDBACK にも書いた）:
//!
//! - 外へ出られなかった理由の文（`error`）のうち、つながらない・接続が切れたものは reqwest の文（Python は OS や
//!   aiohttp の文。`接続できません（DNSまたはネットワーク到達性: …）` の前置きと、時間切れ・HTTP の状態・JSON として
//!   読めない理由は同じ）
//! - P2P地震情報の答えの `charset` は UTF-8・latin-1・ASCII の名前だけを読む（ほかは UTF-8 として読む。Python は
//!   `codecs` が知っている文字の組を全部読む）
//! - 答えに載せる地震の値の入れ子は 200 段まで（[`MAX_VALUE_DEPTH`]。超えたら Python と同じ `RecursionError` の 500。
//!   Python は C の再帰の上限〔もっと深い〕で止まるので、境目が違う。本物の電文の入れ子は数段）
//! - Discord の答えの `NaN` は読めない（A3 と同じ。Python は読んでから答えを書くところで 500）

use std::error::Error as _;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sycs_core::env::Env;
use tracing::warn;

use crate::app::{AdminApp, Reply, Req};
use crate::auth::{self, Discord};
use crate::errors::{Crash, Failure, HttpError};
use crate::groq::{Groq, GroqConfig};
use crate::jsonsafe;
use crate::params::{self, Bounds, Field, QueryParams};
use crate::python;
use crate::views::Site;

use super::news::{self, News, NewsConfig};
use super::pyjson::{self, LoadError, Loaded, PyJson};
use super::{
    CHANNEL_LABEL, GUILD_LABEL, json_body, ok, require_digits, require_id, sanitize, to_int,
};

/// earthquakes の 1 分あたりの上限（`@limiter.limit("10/minute")`）。
pub const QUAKES_PER_MINUTE: u32 = 10;
/// send-message・forward-message の上限（`10/minute`）。
pub const SEND_PER_MINUTE: u32 = 10;
/// news-send の上限（`5/minute`）。
pub const NEWS_PER_MINUTE: u32 = 5;
/// channels の上限（`30/minute`）。
pub const CHANNELS_PER_MINUTE: u32 = 30;
/// user の上限（`20/minute`）。
pub const USER_PER_MINUTE: u32 = 20;

/// P2P地震情報の履歴の API（`_P2PQUAKE_API`）。
pub const P2PQUAKE_API: &str = "https://api.p2pquake.net/v2/history";
/// 取る電文の種類（地震情報。`params={"codes": "551", …}`）。
pub const QUAKE_CODES: &str = "551";
/// `limit` の既定（`Query(5, ge=1, le=20)`）。
pub const DEFAULT_QUAKE_LIMIT: i128 = 5;
/// `limit` の上限。
pub const MAX_QUAKE_LIMIT: i128 = 20;
/// 送る文の長さ（`sanitize(content, 2000)`）。
pub const CONTENT_LENGTH: usize = 2000;
/// メッセージの URL として読む長さ（`sanitize(message_url, 200)`）。
pub const URL_LENGTH: usize = 200;
/// 検索の語として読む長さ（`sanitize(query, 200)`）。
pub const QUERY_LENGTH: usize = 200;
/// 転記する文の長さ（`[:2000]`）。
pub const FORWARD_LENGTH: usize = 2000;
/// Embed の題・配信元の長さ（`[:256]`）。
pub const EMBED_TITLE_LENGTH: usize = 256;
/// Embed の説明の長さ（`[:4096]`）。
pub const EMBED_DESCRIPTION_LENGTH: usize = 4096;
/// Embed の項目の長さ（`summary[:1024]`）。
pub const EMBED_FIELD_LENGTH: usize = 1024;
/// 送ったと知らせる文に入れる題の長さ（`article['title'][:50]`）。
pub const NOTICE_TITLE_LENGTH: usize = 50;
/// Embed の色（`0x3498DB`）。
pub const EMBED_COLOR: u32 = 0x34_98_DB;
/// Discord の ID の時刻の起点（ミリ秒。2015-01-01）。
pub const DISCORD_EPOCH_MS: u128 = 1_420_070_400_000;
/// 答えに載せる地震の値の入れ子の上限（モジュールの説明）。
///
/// 値を作るところ（[`py_value`]）も、答えを書くところも、入れ子の分だけ呼び出しが深くなる。要求を受けるスレッドの
/// スタックは 2 MiB で、1000 段にしたら、最適化していないビルドではスタックを使い切ってプロセスごと落ちた
/// （2026-11-30 の CI）。外から来た電文の形でプロセスが落ちないように、十分に浅くしてある。
pub const MAX_VALUE_DEPTH: usize = 200;

/// 震度の数 → 名前（`SCALE_LABELS`。Python の並び）。
pub const SCALE_LABELS: &[(i64, &str)] = &[
    (10, "震度1"),
    (20, "震度2"),
    (30, "震度3"),
    (40, "震度4"),
    (45, "震度4強"),
    (50, "震度5弱"),
    (55, "震度5強"),
    (60, "震度6弱"),
    (65, "震度6強"),
    (70, "震度7"),
];

/// テキストのチャンネルの種類（`text_types`。GUILD_TEXT・ANNOUNCEMENT・THREAD・FORUM など）。
pub const TEXT_TYPES: [i64; 6] = [0, 5, 10, 11, 12, 15];
/// ボイスのチャンネルの種類（`voice_types`。GUILD_VOICE・STAGE_VOICE）。
pub const VOICE_TYPES: [i64; 2] = [2, 13];

/// 分からない震度・場所（`"不明"`）。
pub const UNKNOWN: &str = "不明";
/// 送る文が空。
pub const NO_CONTENT: &str = "メッセージ内容を入力してください。";
/// 送れなかった（send-message・news-send の 502）。
pub const SEND_FAILED: &str = "送信に失敗しました。チャンネルIDを確認してください。";
/// メッセージの URL の形が違う。
pub const INVALID_MESSAGE_URL: &str = "有効な Discord メッセージURLを入力してください。";
/// 転記先の ID の名前（`_require_id` の label）。
pub const TARGET_LABEL: &str = "転送先チャンネルID";
/// 元のメッセージを取れなかった。
pub const SOURCE_UNAVAILABLE: &str = "元メッセージを取得できませんでした。";
/// 転記先へ送れなかった。
pub const FORWARD_FAILED: &str = "転送先への送信に失敗しました。";
/// 転記した。
pub const FORWARDED: &str = "メッセージを転送しました。";
/// 書いた人が分からない（`"Unknown"`）。
pub const UNKNOWN_AUTHOR: &str = "Unknown";
/// 本文が無い（`'(内容なし)'`）。
pub const NO_TEXT: &str = "(内容なし)";
/// 検索の語が空。
pub const NO_QUERY: &str = "検索クエリを入力してください。";
/// 記事が無い。
pub const NO_ARTICLES: &str = "記事が見つかりませんでした。クエリを変えてお試しください。";
/// 要約の項目の名前。
pub const SUMMARY_FIELD: &str = "要約 (Groq)";
/// 利用者の ID の名前（`_require_id` の label）。
pub const USER_LABEL: &str = "ユーザーID";
/// 利用者が見つからない。
pub const USER_NOT_FOUND: &str = "ユーザーが見つかりませんでした。";

/// 外へ出るものの行き先と口（P2P地震情報・ニュースの RSS と Groq）。[`super::DevPanel`] が持つ。Discord は [`Site`] の口。
pub struct Remote {
    quake_api: String,
    http: reqwest::Client,
    news: News,
}

impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Remote")
            .field("quake_api", &self.quake_api)
            .field("news", &self.news)
            .finish_non_exhaustive()
    }
}

/// P2P地震情報の履歴を取った結果（`earthquakes` の前半の `history` と `error`）。
#[derive(Clone, Debug, PartialEq)]
pub struct QuakeHistory {
    /// `history`（取れなければ空の並び。答えの本文が空なら None）。
    pub history: PyJson,
    /// 単独のサロゲートを置き換えたか（[`Loaded::lone_surrogate`]）。
    pub lone_surrogate: bool,
    /// `error`（取れなかった理由。取れたら `None`）。
    pub error: Option<String>,
}

impl Remote {
    /// 作る。`quake_api` は本番なら [`P2PQUAKE_API`]（テストは偽物）。待ち時間は 10 秒（`_TIMEOUT`）、環境変数の
    /// プロキシは使わない（aiohttp の `trust_env=False`）。
    pub fn new(quake_api: &str, news: News) -> Self {
        let http = reqwest::Client::builder()
            .timeout(auth::TIMEOUT)
            .user_agent(auth::USER_AGENT)
            .no_proxy()
            .build()
            .unwrap_or_default();
        Self {
            quake_api: quake_api.to_string(),
            http,
            news,
        }
    }

    /// 環境変数から作る（本番。Groq は `GROQ_*`、要約のモデルは `NEWS_SUMMARY_MODEL`）。
    pub fn from_env(env: &Env) -> Self {
        let groq = Arc::new(Groq::new(GroqConfig::from_env(env)));
        Self::new(P2PQUAKE_API, News::new(NewsConfig::from_env(env), groq))
    }

    /// どこにもつながないもの（閉じた口に向け、Groq の鍵も無い。`--self-check` と、開発者パネルを使わないテスト）。
    pub fn unconfigured() -> Self {
        let empty = Env::from_fn(|_| None);
        let groq = Arc::new(Groq::new(GroqConfig::from_env(&empty)));
        let config = NewsConfig {
            rss_base: "http://127.0.0.1:9".to_string(),
            ..NewsConfig::from_env(&empty)
        };
        Self::new("http://127.0.0.1:9/v2/history", News::new(config, groq))
    }

    /// ニュースの口。
    pub fn news(&self) -> &News {
        &self.news
    }

    /// P2P地震情報の履歴を取る（`earthquakes` の try の中。状態が 200 でなければ `HTTP {状態}`、読めなければ
    /// `describe_exception` の文）。
    pub async fn quake_history(&self, limit: i128) -> QuakeHistory {
        let url = format!("{}?codes={QUAKE_CODES}&limit={limit}", self.quake_api);
        let failed = |error: String| {
            // 相手先が落ちている・経路が塞がっている、のどちらかを見分けられるように、行き先と理由を残す。
            warn!("地震履歴の取得に失敗 {}: {error}", self.quake_api);
            QuakeHistory {
                history: PyJson::List(Vec::new()),
                lone_surrogate: false,
                error: Some(error),
            }
        };
        let response = match self.http.get(&url).send().await {
            Ok(response) => response,
            Err(e) => return failed(describe(&e)),
        };
        let status = response.status().as_u16();
        if status != 200 {
            return failed(format!("HTTP {status}"));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned());
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(e) => return failed(describe(&e)),
        };
        match aiohttp_json(status, content_type.as_deref(), &body) {
            Ok(Some(loaded)) => QuakeHistory {
                history: loaded.value,
                lone_surrogate: loaded.lone_surrogate,
                error: None,
            },
            Ok(None) => QuakeHistory {
                history: PyJson::Null,
                lone_surrogate: false,
                error: None,
            },
            Err(error) => failed(error),
        }
    }
}

/// 誤りの文と、その元の文を `: ` でつなぐ（reqwest の誤りは、つながらなかった理由を元の誤りに持つ）。
fn error_chain(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(inner) = source {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    text
}

/// 外への呼び出しの失敗を、画面にも出せる 1 文にする（`describe_exception(exc, timeout=10)`）。時間切れ・証明書・
/// つながらないを見分ける。ほかは reqwest の文（Python は例外の型の名前と文。ここは揃わない）。
fn describe(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        return format!(
            "タイムアウト（{}秒以内に応答なし）",
            auth::TIMEOUT.as_secs()
        );
    }
    let chain = error_chain(error);
    if error.is_connect() {
        if chain.to_lowercase().contains("certificate") {
            return format!("TLS証明書エラー（{chain}）");
        }
        return format!("接続できません（DNSまたはネットワーク到達性: {chain}）");
    }
    chain
}

/// `bytes.strip()`（ASCII の空白 6 つ）。
fn strip_ascii(bytes: &[u8]) -> &[u8] {
    let space = |b: &u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
    let start = bytes.iter().position(|b| !space(b)).unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !space(b))
        .map_or(start, |i| i + 1);
    &bytes[start..end.max(start)]
}

/// 文字にするときの文字の組（`get_encoding`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Charset {
    Utf8,
    Latin1,
    Ascii,
}

/// `get_encoding`（`parse_mimetype` の最初の `charset`〔前後の空白と `"` を落とす〕を `codecs.lookup` で引く。無い・
/// 知らない名前は UTF-8）。
fn charset_of(content_type: &str) -> Charset {
    let mut found = None;
    for part in content_type.split(';').skip(1) {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        if found.is_none() && python::strip(key) == "charset" {
            found = Some(value.trim_matches([' ', '"']).to_string());
        }
    }
    let name = found.unwrap_or_default().replace(['-', ' '], "_");
    match name.as_str() {
        "latin_1" | "latin1" | "latin" | "l1" | "iso_8859_1" | "iso8859_1" | "8859" | "cp819"
        | "ibm819" | "iso_ir_100" | "csisolatin1" => Charset::Latin1,
        "ascii" | "us_ascii" | "646" | "us" | "cp367" | "ibm367" | "csascii" | "iso646_us"
        | "iso_ir_6" => Charset::Ascii,
        _ => Charset::Utf8,
    }
}

/// `UnicodeDecodeError` の文（`'utf-8' codec can't decode byte 0xe3 in position 0: …`。2 バイト以上なら
/// `bytes in position 0-1`）。
fn decode_error(codec: &str, bytes: &[u8], start: usize, end: usize, reason: &str) -> String {
    let what = if end <= start + 1 {
        format!("byte 0x{:02x} in position {start}", bytes[start])
    } else {
        format!("bytes in position {start}-{}", end - 1)
    };
    format!("UnicodeDecodeError: '{codec}' codec can't decode {what}: {reason}")
}

/// `stripped.decode(encoding)`。読めなければ `describe_exception` の文。
fn decode(bytes: &[u8], charset: Charset) -> Result<String, String> {
    match charset {
        Charset::Latin1 => Ok(bytes.iter().map(|b| char::from(*b)).collect()),
        Charset::Ascii => match bytes.iter().position(|b| !b.is_ascii()) {
            None => Ok(bytes.iter().map(|b| char::from(*b)).collect()),
            Some(at) => Err(decode_error(
                "ascii",
                bytes,
                at,
                at + 1,
                "ordinal not in range(128)",
            )),
        },
        Charset::Utf8 => match std::str::from_utf8(bytes) {
            Ok(text) => Ok(text.to_string()),
            Err(e) => {
                let start = e.valid_up_to();
                let (end, reason) = match e.error_len() {
                    None => (bytes.len(), "unexpected end of data"),
                    // 先頭のバイトになれないもの（続きのバイト・C0・C1・F5 から上）は invalid start byte。
                    Some(1) if !matches!(bytes[start], 0xc2..=0xf4) => {
                        (start + 1, "invalid start byte")
                    }
                    Some(len) => (start + len, "invalid continuation byte"),
                };
                Err(decode_error("utf-8", bytes, start, end, reason))
            }
        },
    }
}

/// aiohttp 3.14.5 の `resp.json()`（`describe_exception` まで）。`Content-Type` の見出しを小文字にした文字が JSON の
/// 種類でなければ `ContentTypeError`（`HTTP {状態} Attempt to decode JSON with unexpected mimetype: {見出し}`）。
/// 前後の ASCII の空白を落として空なら `None`（Python の None）。ほかは文字にして `json.loads`。
fn aiohttp_json(
    status: u16,
    content_type: Option<&str>,
    body: &[u8],
) -> Result<Option<Loaded>, String> {
    let content_type = content_type.unwrap_or_default().to_lowercase();
    if !auth::is_json_mimetype(&content_type) {
        return Err(format!(
            "HTTP {status} Attempt to decode JSON with unexpected mimetype: {content_type}"
        ));
    }
    let stripped = strip_ascii(body);
    if stripped.is_empty() {
        return Ok(None);
    }
    let text = decode(stripped, charset_of(&content_type))?;
    match pyjson::loads(&text) {
        Ok(loaded) => Ok(Some(loaded)),
        Err(LoadError::Decode(reason)) => Err(format!("JSONDecodeError: {reason}")),
        Err(LoadError::Value(reason)) => Err(format!("ValueError: {reason}")),
        Err(LoadError::Recursion(reason)) => Err(format!("RecursionError: {reason}")),
    }
}

/// Python の真偽（`if value:`）。
fn py_truthy(value: &PyJson) -> bool {
    match value {
        PyJson::Null => false,
        PyJson::Bool(b) => *b,
        PyJson::Int(digits) => digits != "0",
        PyJson::Float(x) => *x != 0.0,
        PyJson::Str(text) => !text.is_empty(),
        PyJson::List(items) => !items.is_empty(),
        PyJson::Dict(items) => !items.is_empty(),
    }
}

/// `value.get(key)`（辞書でなければ `AttributeError`）。
fn py_get<'a>(value: &'a PyJson, key: &str) -> Result<Option<&'a PyJson>, Crash> {
    match value {
        PyJson::Dict(_) => Ok(value.get(key)),
        other => Err(Crash::new(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", other.type_name()),
        )),
    }
}

/// 空の辞書（`x or {}` の `{}`）。
static EMPTY_DICT: PyJson = PyJson::Dict(Vec::new());

/// `value or {}`。
fn or_empty(value: Option<&PyJson>) -> &PyJson {
    value
        .filter(|value| py_truthy(value))
        .unwrap_or(&EMPTY_DICT)
}

/// `SCALE_LABELS.get(scale, "不明")`（`45.0` は `45` と同じ鍵、真偽は 1 と 0。並びと辞書はハッシュできない）。
fn scale_label(scale: Option<&PyJson>) -> Result<&'static str, Crash> {
    let key = match scale {
        None | Some(PyJson::Null | PyJson::Str(_)) => None,
        Some(PyJson::Bool(b)) => Some(i64::from(*b)),
        Some(PyJson::Int(digits)) => digits.parse::<i64>().ok(),
        Some(PyJson::Float(x)) => (x.fract() == 0.0 && x.abs() < 1e15).then_some(*x as i64),
        Some(other) => {
            let message = format!("unhashable type: '{}'", other.type_name());
            return Err(Crash::new("TypeError", message));
        }
    };
    let found = key.and_then(|key| SCALE_LABELS.iter().find(|(k, _)| *k == key));
    Ok(found.map_or(UNKNOWN, |(_, label)| *label))
}

/// Python の値を、答えに書く JSON にする（`JSONResponse` の `allow_nan=False`。`NaN`・`Infinity` は `ValueError`）。
/// 64 ビットに入らない整数は 10 進の文字（`SafeJSONResponse` が文字にするのと同じ）。
fn py_value(value: &PyJson, depth: usize) -> Result<Value, Crash> {
    if depth > MAX_VALUE_DEPTH {
        return Err(Crash::new(
            "RecursionError",
            "maximum recursion depth exceeded while encoding a JSON object",
        ));
    }
    Ok(match value {
        PyJson::Null => Value::Null,
        PyJson::Bool(b) => Value::Bool(*b),
        PyJson::Int(digits) => match (digits.parse::<i64>(), digits.parse::<u64>()) {
            (Ok(small), _) => Value::from(small),
            (_, Ok(big)) => Value::from(big),
            _ => Value::String(digits.clone()),
        },
        PyJson::Float(x) => match serde_json::Number::from_f64(*x) {
            Some(number) => Value::Number(number),
            None => {
                let message = format!(
                    "Out of range float values are not JSON compliant: {}",
                    python::float_repr(*x)
                );
                return Err(Crash::new("ValueError", message));
            }
        },
        PyJson::Str(text) => Value::String(text.clone()),
        PyJson::List(items) => Value::Array(
            items
                .iter()
                .map(|item| py_value(item, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        PyJson::Dict(items) => {
            let mut map = Map::new();
            for (key, item) in items {
                map.insert(key.clone(), py_value(item, depth + 1)?);
            }
            Value::Object(map)
        }
    })
}

/// 無い値は null（`dict.get` の None）。
fn optional_value(value: Option<&PyJson>) -> Result<Value, Crash> {
    value.map_or(Ok(Value::Null), |value| py_value(value, 0))
}

/// 1 件の地震の、答えに載せるもの（`earthquakes` の for の中で決まるもの）。
#[derive(Debug)]
struct Event<'a> {
    time: Option<&'a PyJson>,
    /// 場所（`None` は「不明」）。
    place: Option<&'a PyJson>,
    magnitude: Option<&'a PyJson>,
    scale: Option<&'a PyJson>,
    label: &'static str,
    json: String,
}

/// `earthquakes` の for の中（辞書でない電文・地震・震源は `AttributeError`、ハッシュできない震度は `TypeError`。
/// Python と同じ順に確かめる）。
fn quake_event(item: &PyJson) -> Result<Event<'_>, Crash> {
    let quake = or_empty(py_get(item, "earthquake")?);
    let hypocenter = or_empty(py_get(quake, "hypocenter")?);
    let scale = py_get(quake, "maxScale")?;
    let time = match py_get(quake, "time")? {
        Some(value) if py_truthy(value) => Some(value),
        _ => py_get(item, "time")?,
    };
    let place = py_get(hypocenter, "name")?.filter(|value| py_truthy(value));
    let magnitude = py_get(hypocenter, "magnitude")?;
    let label = scale_label(scale)?;
    Ok(Event {
        time,
        place,
        magnitude,
        scale,
        label,
        // `json.dumps(item, ensure_ascii=False)`。
        json: pyjson::dumps(item),
    })
}

/// 1 件の地震を答えの JSON にする（答えを書くときの順。書けない小数は `ValueError`）。
fn event_value(event: &Event<'_>) -> Result<Value, Crash> {
    Ok(python::object(vec![
        ("time", optional_value(event.time)?),
        (
            "place",
            match event.place {
                Some(place) => py_value(place, 0)?,
                None => Value::String(UNKNOWN.to_string()),
            },
        ),
        ("magnitude", optional_value(event.magnitude)?),
        ("scale", optional_value(event.scale)?),
        ("scale_label", Value::String(event.label.to_string())),
        ("json", Value::String(event.json.clone())),
    ]))
}

/// GET /admin/api/dev/earthquakes（`earthquakes`。リプレイ用の直近の地震。外の API を叩くので概要とは分けてある）。
pub(super) async fn earthquakes(
    app: Arc<AdminApp>,
    req: Req,
    site: Arc<Site>,
) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    let query = QueryParams::parse(req.query.as_deref());
    let mut errors = Vec::new();
    let limit = params::int_value(
        &mut errors,
        Field::query("limit"),
        query.get("limit"),
        Some(DEFAULT_QUAKE_LIMIT),
        Bounds::between(1, MAX_QUAKE_LIMIT),
    );
    let Some(limit) = limit else {
        return Err(Failure::Validation(errors));
    };
    app.check_route_limit(&req, QUAKES_PER_MINUTE)?;
    let limit = limit.get().unwrap_or(DEFAULT_QUAKE_LIMIT);
    let fetched = site.dev().remote.quake_history(limit).await;
    let items: &[PyJson] = match &fetched.history {
        PyJson::List(items) => items,
        _ => &[],
    };
    // for の中の例外が先、答えを書くときの例外（書けない小数）があと、UTF-8 にできない文字が最後（Python の順）。
    let mut events = Vec::with_capacity(items.len());
    for item in items {
        events.push(quake_event(item)?);
    }
    let mut rows = Vec::with_capacity(events.len());
    for event in &events {
        rows.push(event_value(event)?);
    }
    if fetched.lone_surrogate && !items.is_empty() {
        return Err(Crash::new("UnicodeEncodeError", super::SURROGATE_UNSAVED).into());
    }
    let error = fetched.error.map_or(Value::Null, Value::String);
    let body = python::object(vec![("events", Value::Array(rows)), ("error", error)]);
    Ok(jsonsafe::reply(200, body))
}

/// `_discord("POST", path, json=payload)`（Bot のトークンが無ければ送らない。400 以上・JSON でない・つながらない・null は
/// `None`）。本文は aiohttp の `json=` と同じ `json.dumps` の既定の書き方（同じバイト）。
async fn discord_post(discord: &Discord, path: &str, payload: &Value) -> Option<Value> {
    if discord.config().bot_token.is_empty() {
        return None;
    }
    let body = python::dumps(payload, python::DEFAULT);
    let got = match discord.bot_post_json(path, body).await {
        Ok(got) => got,
        Err(e) => {
            warn!("Discord API 呼び出しに失敗 POST {path}: {e}");
            return None;
        }
    };
    match got.json {
        Ok(Value::Null) => None,
        Ok(value) => Some(value),
        Err(e) => {
            warn!(
                "Discord API が {} を返しました POST {path}: {e}",
                got.status
            );
            None
        }
    }
}

/// `sanitize(body.get(key, ""), max_len).strip()`（文字でない値は空）。
fn text_field(value: Option<&Value>, max_len: usize) -> String {
    match value {
        Some(Value::String(text)) => python::strip(&sanitize(text, max_len)).to_string(),
        _ => String::new(),
    }
}

/// 先頭からの 10 進の数字（Python の `re` の `\d+`。Unicode の 10 進の数字）と、その後ろ。数字が無ければ `None`。
fn leading_digits(text: &str) -> Option<(&str, &str)> {
    let end = text
        .char_indices()
        .find(|(_, c)| python::decimal_value(*c).is_none())
        .map_or(text.len(), |(i, _)| i);
    (end > 0).then(|| text.split_at(end))
}

/// `_MESSAGE_URL_PATTERN.match(text)`（`https?://discord(?:app)?\.com/channels/\d+/(\d+)/(\d+)`。頭から当て、後ろに
/// 何が続いてもよい）。当たればチャンネルとメッセージの ID（書いてあるままの数字）。
fn message_url(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix("http")?;
    let rest = rest.strip_prefix('s').unwrap_or(rest);
    let rest = rest.strip_prefix("://discord")?;
    let rest = rest.strip_prefix("app").unwrap_or(rest);
    let rest = rest.strip_prefix(".com/channels/")?;
    let (_, rest) = leading_digits(rest)?;
    let rest = rest.strip_prefix('/')?;
    let (channel, rest) = leading_digits(rest)?;
    let rest = rest.strip_prefix('/')?;
    let (message, _) = leading_digits(rest)?;
    Some((channel, message))
}

/// 先頭から `count` 文字（Python の `text[:count]`）。
fn first_chars(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

/// POST /admin/api/dev/send-message（`send_message`。宛先の権限の確かめは Discord に任せる）。
pub(super) async fn send_message(
    app: Arc<AdminApp>,
    req: Req,
    site: Arc<Site>,
) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    app.check_csrf(&req)?;
    app.check_route_limit(&req, SEND_PER_MINUTE)?;
    let body = json_body(&req)?;
    let channel = require_id(body.get("channel_id"), CHANNEL_LABEL)?;
    let content = text_field(body.get("content"), CONTENT_LENGTH);
    if content.is_empty() {
        return Err(HttpError::with_detail(400, NO_CONTENT).into());
    }
    let payload = python::object(vec![("content", Value::String(content))]);
    let path = format!("/channels/{channel}/messages");
    let sent = discord_post(site.discord(), &path, &payload).await;
    if !sent.as_ref().is_some_and(python::truthy) {
        return Err(HttpError::with_detail(502, SEND_FAILED).into());
    }
    Ok(ok(format!("ch:{channel} へ送信しました。"), Vec::new()))
}

/// POST /admin/api/dev/forward-message（`forward_message`。本文だけを転記する。埋め込みや添付は運ばない）。
pub(super) async fn forward_message(
    app: Arc<AdminApp>,
    req: Req,
    site: Arc<Site>,
) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    app.check_csrf(&req)?;
    app.check_route_limit(&req, SEND_PER_MINUTE)?;
    let body = json_body(&req)?;
    let url = text_field(body.get("message_url"), URL_LENGTH);
    let Some((source, message_id)) = message_url(&url) else {
        return Err(HttpError::with_detail(400, INVALID_MESSAGE_URL).into());
    };
    let target = require_id(body.get("target_channel_id"), TARGET_LABEL)?;
    let path = format!("/channels/{source}/messages/{message_id}");
    let Some(Value::Object(message)) = super::discord_get(site.discord(), &path).await else {
        return Err(HttpError::with_detail(502, SOURCE_UNAVAILABLE).into());
    };
    // `message.get("author") or {}`（真なのに辞書でなければ `AttributeError`）。
    let empty = Value::Object(Map::new());
    let author = message
        .get("author")
        .filter(|author| python::truthy(author))
        .unwrap_or(&empty);
    let author = auth::py_dict(author)?;
    // `author.get("global_name") or author.get("username") or "Unknown"`（f-string なので `str()`）。
    let username = [author.get("global_name"), author.get("username")]
        .into_iter()
        .flatten()
        .find(|name| python::truthy(name))
        .map_or_else(|| UNKNOWN_AUTHOR.to_string(), python::str_of);
    let content = match message.get("content") {
        Some(content) if python::truthy(content) => python::str_of(content),
        _ => NO_TEXT.to_string(),
    };
    let text = first_chars(
        &format!("**[転送: {username}]**\n{content}"),
        FORWARD_LENGTH,
    );
    let payload = python::object(vec![("content", Value::String(text))]);
    let path = format!("/channels/{target}/messages");
    let sent = discord_post(site.discord(), &path, &payload).await;
    if !sent.as_ref().is_some_and(python::truthy) {
        return Err(HttpError::with_detail(502, FORWARD_FAILED).into());
    }
    Ok(ok(FORWARDED.to_string(), Vec::new()))
}

/// news-send の Embed（Python の `news_send` が組む辞書。空の説明・配信元・日付・要約は載せない）。
fn news_embed(article: &news::Article, footer: Option<String>, summary: &str) -> Value {
    let mut embed = vec![
        (
            "title",
            Value::String(first_chars(&article.title, EMBED_TITLE_LENGTH)),
        ),
        ("url", Value::String(article.link.clone())),
        ("color", Value::from(EMBED_COLOR)),
    ];
    if !article.desc.is_empty() {
        let description = first_chars(&article.desc, EMBED_DESCRIPTION_LENGTH);
        embed.push(("description", Value::String(description)));
    }
    if !article.source.is_empty() {
        let name = first_chars(&article.source, EMBED_TITLE_LENGTH);
        embed.push((
            "author",
            python::object(vec![("name", Value::String(name))]),
        ));
    }
    if let Some(text) = footer {
        embed.push((
            "footer",
            python::object(vec![("text", Value::String(text))]),
        ));
    }
    if !summary.is_empty() {
        let field = python::object(vec![
            ("name", Value::String(SUMMARY_FIELD.to_string())),
            (
                "value",
                Value::String(first_chars(summary, EMBED_FIELD_LENGTH)),
            ),
            ("inline", Value::Bool(false)),
        ]);
        embed.push(("fields", Value::Array(vec![field])));
    }
    python::object(embed)
}

/// POST /admin/api/dev/news-send（`news_send`。記事を探し、要約して送る。要約に失敗しても記事は送る）。
pub(super) async fn news_send(
    app: Arc<AdminApp>,
    req: Req,
    site: Arc<Site>,
) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    app.check_csrf(&req)?;
    app.check_route_limit(&req, NEWS_PER_MINUTE)?;
    let body = json_body(&req)?;
    let channel = require_id(body.get("channel_id"), CHANNEL_LABEL)?;
    let query = text_field(body.get("query"), QUERY_LENGTH);
    if query.is_empty() {
        return Err(HttpError::with_detail(400, NO_QUERY).into());
    }
    let desk = site.dev().remote.news();
    let Some(article) = desk.fetch_articles(&query).await.into_iter().next() else {
        return Err(HttpError::with_detail(404, NO_ARTICLES).into());
    };
    let footer = (!article.pub_date.is_empty())
        .then(|| news::format_pub_date(&article.pub_date, desk.naive_offset()));
    let summary = desk.summarize(&article).await;
    let embed = news_embed(&article, footer, &summary);
    let payload = python::object(vec![("embeds", Value::Array(vec![embed]))]);
    let path = format!("/channels/{channel}/messages");
    let sent = discord_post(site.discord(), &path, &payload).await;
    if !sent.as_ref().is_some_and(python::truthy) {
        return Err(HttpError::with_detail(502, SEND_FAILED).into());
    }
    let title = first_chars(&article.title, NOTICE_TITLE_LENGTH);
    Ok(ok(
        format!("「{title}…」を ch:{channel} へ送信しました。"),
        Vec::new(),
    ))
}

/// 欠かせない問い合わせの文字の欄（`Query(...)`。無ければ pydantic の `missing`）。
fn required(errors: &mut Vec<Value>, field: Field<'_>, raw: Option<&str>) -> Option<String> {
    if let Some(raw) = raw {
        return Some(raw.to_string());
    }
    let msg = "Field required".to_string();
    errors.push(params::error("missing", field, msg, Value::Null, None));
    None
}

/// `c.get("type") in types`（`False == 0`・`2.0 == 2` も当たる。文字は当たらない。並びと辞書はハッシュできない）。
fn type_in(value: Option<&Value>, types: &[i64]) -> Result<bool, Crash> {
    match value {
        Some(Value::Number(number)) => {
            let x = number.as_f64();
            Ok(types.iter().any(|t| x == Some(*t as f64)))
        }
        Some(Value::Bool(b)) => Ok(types.contains(&i64::from(*b))),
        Some(other @ (Value::Array(_) | Value::Object(_))) => {
            let message = format!("unhashable type: '{}'", python::type_name(other));
            Err(Crash::new("TypeError", message))
        }
        _ => Ok(false),
    }
}

/// `pick(types)`（その種類のチャンネルを `{"id", "name", "type"}` にし、名前を小文字にした順に並べる。辞書でない要素・
/// ハッシュできない種類・`id` の無いもの・文字でない名前は Python と同じ例外。鍵は並べる前に全部作る）。
fn pick(channels: &[Value], types: &[i64]) -> Result<Vec<Value>, Crash> {
    let mut picked = Vec::new();
    for channel in channels {
        let fields = auth::py_dict(channel)?;
        if !type_in(fields.get("type"), types)? {
            continue;
        }
        let id = auth::py_subscript(channel, "id")?;
        let name = fields.get("name").cloned();
        let kind = fields.get("type").cloned();
        picked.push(python::object(vec![
            ("id", Value::String(python::str_of(&id))),
            ("name", name.unwrap_or_else(|| Value::String(String::new()))),
            ("type", kind.unwrap_or_else(|| Value::from(0))),
        ]));
    }
    let mut keyed = Vec::with_capacity(picked.len());
    for row in picked {
        let key = match &row["name"] {
            Value::String(name) => name.to_lowercase(),
            other => {
                let message = format!(
                    "'{}' object has no attribute 'lower'",
                    python::type_name(other)
                );
                return Err(Crash::new("AttributeError", message));
            }
        };
        keyed.push((key, row));
    }
    // 安定な並べ替え（同じ名前は元の順。Python の sorted と同じ）。
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(keyed.into_iter().map(|(_, row)| row).collect())
}

/// GET /admin/api/dev/channels（`channels`。送信・転送・通知のテストの選択肢。取り方は設定パネルの使い回しに任せる。
/// 1 回のサーバーの切り替えで 3 つの選択欄が同時に叩くので、素通しすると Discord の回数の制限に当たる）。
pub(super) async fn channels(
    app: Arc<AdminApp>,
    req: Req,
    site: Arc<Site>,
) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    let query = QueryParams::parse(req.query.as_deref());
    let mut errors = Vec::new();
    let Some(raw) = required(&mut errors, Field::query("guild_id"), query.get("guild_id")) else {
        return Err(Failure::Validation(errors));
    };
    app.check_route_limit(&req, CHANNELS_PER_MINUTE)?;
    let gid = require_digits(&raw, GUILD_LABEL)?;
    let now = || app.now();
    // `_fetch_guild_channels(int(gid))`（いつも並び。取れなければ古い一覧か空）。
    let data = site
        .panels()
        .channel_cache()
        .fetch(site.discord(), &to_int(&gid), &now)
        .await;
    let text = pick(&data, &TEXT_TYPES)?;
    let voice = pick(&data, &VOICE_TYPES)?;
    let body = python::object(vec![
        ("channels", Value::Array(text)),
        ("voice_channels", Value::Array(voice)),
    ]);
    Ok(jsonsafe::reply(200, body))
}

/// ID（10 進の文字）から作られた時刻（`(int(uid) >> 22) + 1420070400000` ミリ秒を、日本時間の
/// `%Y/%m/%d %H:%M:%S` に。本番の TZ〔Asia/Tokyo〕と同じ。Python は地方時）。
fn created_at(id: &str) -> String {
    let id: u128 = id.parse().unwrap_or(0);
    let millis = (id >> 22) + DISCORD_EPOCH_MS;
    let seconds = i64::try_from(millis / 1000).unwrap_or(i64::MAX);
    match DateTime::<Utc>::from_timestamp(seconds, 0) {
        Some(at) => at
            .with_timezone(&news::jst())
            .format("%Y/%m/%d %H:%M:%S")
            .to_string(),
        None => String::new(),
    }
}

/// GET /admin/api/dev/user（`user_lookup`。作られた時刻は API を叩かずに ID から逆算する）。
pub(super) async fn user_lookup(
    app: Arc<AdminApp>,
    req: Req,
    site: Arc<Site>,
) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    let query = QueryParams::parse(req.query.as_deref());
    let mut errors = Vec::new();
    let Some(raw) = required(&mut errors, Field::query("user_id"), query.get("user_id")) else {
        return Err(Failure::Validation(errors));
    };
    app.check_route_limit(&req, USER_PER_MINUTE)?;
    let uid = require_digits(&raw, USER_LABEL)?;
    let data = super::discord_get(site.discord(), &format!("/users/{uid}")).await;
    let Some(Value::Object(data)) = data else {
        return Err(HttpError::with_detail(404, USER_NOT_FOUND).into());
    };
    let field = |key: &str| data.get(key).cloned().unwrap_or(Value::Null);
    let avatar = data.get("avatar").filter(|avatar| python::truthy(avatar));
    let avatar_url = avatar.map_or(Value::Null, |avatar| {
        let avatar = python::str_of(avatar);
        Value::String(format!(
            "https://cdn.discordapp.com/avatars/{uid}/{avatar}.webp?size=128"
        ))
    });
    let body = python::object(vec![
        ("id", Value::String(python::str_of(&field("id")))),
        ("username", field("username")),
        ("global_name", field("global_name")),
        ("bot", Value::Bool(python::truthy(&field("bot")))),
        ("avatar_url", avatar_url),
        ("created_at", Value::String(created_at(&to_int(&uid)))),
    ]);
    Ok(jsonsafe::reply(200, body))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const DEV_PY: &str = include_str!("../../../../../webapp_admin/api/dev.py");

    fn loads(text: &str) -> PyJson {
        pyjson::loads(text).unwrap().value
    }

    /// 経路ごとの回数の制限が、Python のデコレータと同じ数であること（デコレータは経路の宣言のすぐ下）。
    #[test]
    fn the_limits_match_the_python_decorators() {
        for (route, limit) in [
            ("@router.get(\"/earthquakes\")", QUAKES_PER_MINUTE),
            ("@router.post(\"/send-message\")", SEND_PER_MINUTE),
            ("@router.post(\"/forward-message\")", SEND_PER_MINUTE),
            ("@router.post(\"/news-send\")", NEWS_PER_MINUTE),
            ("@router.get(\"/channels\")", CHANNELS_PER_MINUTE),
            ("@router.get(\"/user\")", USER_PER_MINUTE),
        ] {
            let decorated = format!("{route}\n@limiter.limit(\"{limit}/minute\")");
            assert!(DEV_PY.contains(&decorated), "{decorated}");
        }
        assert!(DEV_PY.contains(&format!("_P2PQUAKE_API = \"{P2PQUAKE_API}\"")));
        assert!(DEV_PY.contains(&format!(
            "limit: int = Query({DEFAULT_QUAKE_LIMIT}, ge=1, le={MAX_QUAKE_LIMIT})"
        )));
        assert!(DEV_PY.contains(&format!("params={{\"codes\": \"{QUAKE_CODES}\", ")));
        for piece in [
            format!("sanitize(body.get(\"content\", \"\"), {CONTENT_LENGTH})"),
            format!("sanitize(body.get(\"message_url\", \"\"), {URL_LENGTH})"),
            format!("sanitize(body.get(\"query\", \"\"), {QUERY_LENGTH})"),
            format!("[:{FORWARD_LENGTH}]"),
            format!("article[\"title\"][:{EMBED_TITLE_LENGTH}]"),
            format!("article[\"desc\"][:{EMBED_DESCRIPTION_LENGTH}]"),
            format!("article[\"source\"][:{EMBED_TITLE_LENGTH}]"),
            format!("summary[:{EMBED_FIELD_LENGTH}]"),
            format!("article['title'][:{NOTICE_TITLE_LENGTH}]"),
            format!("\"color\": 0x{EMBED_COLOR:X}"),
            format!("+ {DISCORD_EPOCH_MS}"),
        ] {
            assert!(DEV_PY.contains(&piece), "{piece}");
        }
    }

    /// 震度の表とチャンネルの種類が、Python と同じ並び・同じ中身であること。
    #[test]
    fn the_tables_match_python() {
        let mut from = 0;
        for (scale, label) in SCALE_LABELS {
            let line = format!("    {scale}: \"{label}\",");
            let at = DEV_PY[from..]
                .find(&line)
                .unwrap_or_else(|| panic!("{line}"));
            from += at;
        }
        let start = DEV_PY.find("SCALE_LABELS: dict[int, str] = {").unwrap();
        let block = &DEV_PY[start..];
        let block = &block[..block.find('}').unwrap()];
        assert_eq!(block.matches(": \"震度").count(), SCALE_LABELS.len());
        assert!(DEV_PY.contains("text_types = {0, 5, 10, 11, 12, 15}"));
        assert!(DEV_PY.contains("voice_types = {2, 13}"));
        assert_eq!(TEXT_TYPES, [0, 5, 10, 11, 12, 15]);
        assert_eq!(VOICE_TYPES, [2, 13]);
    }

    /// 断る文・知らせる文が Python のソースと同じであること。
    #[test]
    fn the_messages_match_python() {
        for text in [
            NO_CONTENT,
            SEND_FAILED,
            INVALID_MESSAGE_URL,
            TARGET_LABEL,
            SOURCE_UNAVAILABLE,
            FORWARD_FAILED,
            FORWARDED,
            NO_QUERY,
            NO_ARTICLES,
            SUMMARY_FIELD,
            USER_LABEL,
            USER_NOT_FOUND,
            "\"不明\"",
            "or \"Unknown\"",
            "or '(内容なし)'",
            "f\"ch:{channel_id} へ送信しました。\"",
            "f\"**[転送: {username}]**\\n{message.get('content') or '(内容なし)'}\"[:2000]",
            "f\"「{article['title'][:50]}…」を ch:{channel_id} へ送信しました。\"",
            "f\"https://cdn.discordapp.com/avatars/{uid}/{avatar}.webp?size=128\"",
            ".strftime(\"%Y/%m/%d %H:%M:%S\")",
            "(int(uid) >> 22)",
            "f\"タイムアウト（{timeout:g}秒以内に応答なし）\"",
            "f\"接続できません（DNSまたはネットワーク到達性: ",
            "f\"TLS証明書エラー（{exc}）\"",
            "f\"HTTP {exc.status} {exc.message}\"",
            "error = f\"HTTP {resp.status}\"",
            "r\"https?://discord(?:app)?\\.com/channels/\\d+/(\\d+)/(\\d+)\"",
        ] {
            assert!(DEV_PY.contains(text), "{text}");
        }
    }

    /// メッセージの URL の読み方（頭から当てる・後ろは何でもよい・app と s は有っても無くても・全角の数字も
    /// `\d`・形が違えば当たらない）。
    #[test]
    fn message_urls_are_matched_like_the_python_pattern() {
        assert_eq!(
            message_url("https://discord.com/channels/1/22/333"),
            Some(("22", "333"))
        );
        assert_eq!(
            message_url("http://discordapp.com/channels/1/2/3?x=1"),
            Some(("2", "3"))
        );
        assert_eq!(
            message_url("https://discord.com/channels/1/２/３abc"),
            Some(("２", "３"))
        );
        for bad in [
            "https://discord.com/channels/1/2",
            "https://discord.com/channels/1/2/",
            "https://example.com/channels/1/2/3",
            "ftp://discord.com/channels/1/2/3",
            " https://discord.com/channels/1/2/3",
            "https://discord.com/channels/@me/2/3",
            "https://DISCORD.com/channels/1/2/3",
            "https://discord.comx/channels/1/2/3",
            "",
        ] {
            assert_eq!(message_url(bad), None, "{bad}");
        }
    }

    /// aiohttp の `resp.json()` の読み方（見出しを小文字にして JSON の種類か・空なら None・charset・読めない理由の文）。
    #[test]
    fn answers_are_read_like_aiohttp_json() {
        let read = |kind: Option<&str>, body: &[u8]| aiohttp_json(200, kind, body);
        assert_eq!(
            read(Some("text/html; charset=UTF-8"), b"[]").unwrap_err(),
            "HTTP 200 Attempt to decode JSON with unexpected mimetype: text/html; charset=utf-8"
        );
        assert_eq!(
            read(None, b"[]").unwrap_err(),
            "HTTP 200 Attempt to decode JSON with unexpected mimetype: "
        );
        assert!(read(Some("Application/Problem+JSON"), b"[1]").is_ok());
        assert_eq!(read(Some("application/json"), b" \x0b\n").unwrap(), None);
        assert_eq!(
            read(Some("application/json"), b"{").unwrap_err(),
            "JSONDecodeError: Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"
        );
        let latin = read(
            Some("application/json; charset=\"latin-1\""),
            "[\"é\"]".as_bytes(),
        );
        assert_eq!(latin.unwrap().unwrap().value, loads("[\"Ã©\"]"));
        assert_eq!(
            read(
                Some("application/json; charset=us-ascii"),
                "[\"é\"]".as_bytes()
            )
            .unwrap_err(),
            "UnicodeDecodeError: 'ascii' codec can't decode byte 0xc3 in position 2: ordinal not in range(128)"
        );
        // charset は最初のもの（aiohttp の MultiDict の get）。
        assert_eq!(
            charset_of("application/json; charset=latin-1; charset=utf-8"),
            Charset::Latin1
        );
        assert_eq!(
            charset_of("application/json; charset=shift_jis"),
            Charset::Utf8
        );
    }

    /// UTF-8 として読めないときの文が Python と同じ形であること（先頭のバイト・続きのバイト・途中で終わる）。
    #[test]
    fn utf8_errors_are_worded_like_python() {
        let error = |bytes: &[u8]| decode(bytes, Charset::Utf8).unwrap_err();
        assert_eq!(
            error(b"[\xff]"),
            "UnicodeDecodeError: 'utf-8' codec can't decode byte 0xff in position 1: invalid start byte"
        );
        assert_eq!(
            error(b"\xe3\x41"),
            "UnicodeDecodeError: 'utf-8' codec can't decode byte 0xe3 in position 0: invalid continuation byte"
        );
        assert_eq!(
            error(b"\xe3\x81\x41"),
            "UnicodeDecodeError: 'utf-8' codec can't decode bytes in position 0-1: invalid continuation byte"
        );
        assert_eq!(
            error(b"a\xe3\x81"),
            "UnicodeDecodeError: 'utf-8' codec can't decode bytes in position 1-2: unexpected end of data"
        );
        assert_eq!(
            error(b"a\xe3"),
            "UnicodeDecodeError: 'utf-8' codec can't decode byte 0xe3 in position 1: unexpected end of data"
        );
        assert_eq!(decode("あ".as_bytes(), Charset::Utf8).unwrap(), "あ");
    }

    /// 1 件の地震の読み方（時刻の代わり・場所の既定・震度の名前・電文の書き方）と、Python と同じ例外。
    #[test]
    fn quake_events_follow_python() {
        let item = loads(
            r#"{"time": "外", "earthquake": {"time": "", "maxScale": 45.0, "hypocenter": {"name": "", "magnitude": 6.0}}}"#,
        );
        let event = quake_event(&item).unwrap();
        assert_eq!(
            event_value(&event).unwrap(),
            json!({
                "time": "外", "place": "不明", "magnitude": 6.0, "scale": 45.0, "scale_label": "震度4強",
                "json": "{\"time\": \"外\", \"earthquake\": {\"time\": \"\", \"maxScale\": 45.0, \"hypocenter\": {\"name\": \"\", \"magnitude\": 6.0}}}"
            })
        );
        let crash = |text: &str| quake_event(&loads(text)).unwrap_err();
        assert_eq!(
            crash("1"),
            Crash::new("AttributeError", "'int' object has no attribute 'get'")
        );
        assert_eq!(
            crash(r#"{"earthquake": "x"}"#),
            Crash::new("AttributeError", "'str' object has no attribute 'get'")
        );
        assert_eq!(
            crash(r#"{"earthquake": {"hypocenter": [1]}}"#),
            Crash::new("AttributeError", "'list' object has no attribute 'get'")
        );
        assert_eq!(
            crash(r#"{"earthquake": {"maxScale": {"a": 1}}}"#),
            Crash::new("TypeError", "unhashable type: 'dict'")
        );
        // 偽の地震・震源は空の辞書と同じ（`or {}`）。
        let zero = loads(r#"{"earthquake": 0}"#);
        let empty = quake_event(&zero).unwrap();
        assert_eq!(event_value(&empty).unwrap()["scale_label"], "不明");
        for (scale, label) in [
            ("10", "震度1"),
            ("70", "震度7"),
            ("true", "不明"),
            ("\"50\"", "不明"),
            ("45.5", "不明"),
            ("NaN", "不明"),
            ("99999999999999999999", "不明"),
            ("null", "不明"),
        ] {
            assert_eq!(scale_label(Some(&loads(scale))).unwrap(), label, "{scale}");
        }
    }

    /// 答えに書く値（大きい整数は文字、書けない小数は Python と同じ ValueError、入れ子の上限）。
    #[test]
    fn values_are_written_like_json_response() {
        assert_eq!(
            py_value(&loads("[1, 12345678901234567890123, -5, 1.5, \"a\"]"), 0).unwrap(),
            json!([1, "12345678901234567890123", -5, 1.5, "a"])
        );
        assert_eq!(
            py_value(&loads("NaN"), 0).unwrap_err(),
            Crash::new(
                "ValueError",
                "Out of range float values are not JSON compliant: nan"
            )
        );
        assert_eq!(
            py_value(&loads("-Infinity"), 0).unwrap_err().message,
            "Out of range float values are not JSON compliant: -inf"
        );
        // 入れ子は上限ちょうどまで書ける（いちばん外が 0 段目）。1 段でも超えたら RecursionError。ずっと深い
        // 電文でも、スタックを使い切らずに同じ答えになる。
        let nested = |levels: usize| format!("{}{}", "[".repeat(levels), "]".repeat(levels));
        assert!(py_value(&loads(&nested(MAX_VALUE_DEPTH + 1)), 0).is_ok());
        for levels in [MAX_VALUE_DEPTH + 2, 5000] {
            assert_eq!(
                py_value(&loads(&nested(levels)), 0).unwrap_err().kind,
                "RecursionError",
                "{levels} 段"
            );
        }
        assert!(py_truthy(&loads("NaN")));
        assert!(!py_truthy(&loads("0")));
        assert!(!py_truthy(&loads("0.0")));
    }

    /// チャンネルの絞り方と並べ方（種類の比べ方・名前の小文字の順・同じ名前は元の順）と、Python と同じ例外。
    #[test]
    fn channels_are_picked_like_python() {
        let channels = json!([
            {"id": "1", "type": 0, "name": "b"},
            {"id": 2, "type": false, "name": "A"},
            {"id": "3", "type": "0", "name": "x"},
            {"id": "4", "type": 5.0, "name": "a"},
            {"id": "5", "type": 2, "name": "v"},
            {"id": "6", "type": 4, "name": "category"},
            {"id": "7", "type": 13},
            {"id": "8", "name": "no type"}
        ]);
        let items = channels.as_array().unwrap();
        assert_eq!(
            json!(pick(items, &TEXT_TYPES).unwrap()),
            json!([
                {"id": "2", "name": "A", "type": false},
                {"id": "4", "name": "a", "type": 5.0},
                {"id": "1", "name": "b", "type": 0}
            ])
        );
        assert_eq!(
            json!(pick(items, &VOICE_TYPES).unwrap()),
            json!([
                {"id": "7", "name": "", "type": 13},
                {"id": "5", "name": "v", "type": 2}
            ])
        );
        let crash = |value: Value| pick(value.as_array().unwrap(), &TEXT_TYPES).unwrap_err();
        assert_eq!(
            crash(json!(["x"])),
            Crash::new("AttributeError", "'str' object has no attribute 'get'")
        );
        assert_eq!(
            crash(json!([{"type": [0]}])),
            Crash::new("TypeError", "unhashable type: 'list'")
        );
        assert_eq!(
            crash(json!([{"type": 0, "name": "a"}])),
            Crash::new("KeyError", "'id'")
        );
        assert_eq!(
            crash(json!([{"type": 0, "id": 1, "name": null}])),
            Crash::new(
                "AttributeError",
                "'NoneType' object has no attribute 'lower'"
            )
        );
    }

    /// 作られた時刻（ID の上の 42 ビット＋ 2015-01-01 を日本時間で）。
    #[test]
    fn creation_times_come_from_the_id() {
        assert_eq!(created_at("0"), "2015/01/01 09:00:00");
        assert_eq!(created_at("175928847299117063"), "2016/04/30 20:18:25");
        // 20 桁（`sanitize(value, 20)` の上限）でも 64 ビットに入らない数として読む。
        assert_eq!(created_at("99999999999999999999"), "2770/07/09 19:18:30");
    }
}
