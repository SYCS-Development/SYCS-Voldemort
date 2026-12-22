//! Groq（チャットの補完）の呼び出し。Python の `services/groq_client.py` と、Python が使う groq SDK 1.7.0
//! の送り方。
//!
//! Groq の鍵は、投稿の判定・会話・ニュースの要約・相場の予測で共有している。用途（bucket）ごとに
//! 同時に送る数と、送る間隔の下限を守る（ある用途の連打が、他の用途を回数制限に巻き込まないように）。
//!
//! 再試行はここだけで受け持つ（Python と同じ。Python は groq SDK の再試行を切ってある〔`max_retries=0`〕）:
//!
//! - 回数制限（429）は再試行する。**ただし長い 429 は再試行しない**（下の「長い 429」）
//! - ほかは、SDK が再試行していたもの: 接続の失敗・時間切れ、`x-should-retry` が true のもの、無ければ
//!   408・409・5xx（`x-should-retry` が false なら再試行しない）
//! - 待ちは `retry-after`（秒。上限 `GROQ_MAX_RETRY_AFTER_SECONDS`、既定 30 秒）、無い・読めないなら 2 秒・
//!   4 秒…（上限 20 秒）。どちらにも 0〜0.5 秒の揺らぎを足す
//!
//! 長い 429（[`long_rate_limit`]）: 1 日の上限（本文に `per day`。`RPD`・`TPD`）か、Groq の言う待ち（`retry-after`
//! と本文の `Please try again in 14m24s` の長いほう）が `GROQ_MAX_RETRY_AFTER_SECONDS` を超えるもの。再試行せずに
//! すぐ諦め、**そのモデルを、言われた待ちのあいだ（上限 [`MAX_COOLDOWN_SECONDS`]）呼ばない**。止めている間の呼び出しは
//! 送らずに [`GroqError::Cooldown`] になる。上限は Groq の組織 × モデルごとなので、止めるのは用途（bucket）ではなく
//! モデル（同じモデルを使うほかの用途も止まる。別のモデルは送る）。数えるのはプロセスの中だけ（Bot・管理画面・Web は
//! 別々に数える）。2026-12-15 から本番で gpt-oss-120b の 1 日の上限（100 回）に当たり続け、ニュースの要約が 1 件ごとに
//! 30 秒 × 2 回待ってから諦めていた（配信が 1 件 1 分ずつ遅れた）ので入れた。
//!
//! 1 日の回数: 答えが返るたびに、応答の見出し（`x-ratelimit-remaining-requests`）から 1 日の残りを読み、INFO のログに
//! 出す。残り（[`Groq::remaining_requests`]）と、用途 × モデル × 結果ごとの回数（`groq_requests_total`。
//! [`Groq::with_reporter`] で報告口を渡したプロセスだけ）は、管理画面の `/metrics` にも出せる。2026-12-21 の夜に投稿の
//! 判定が 1 日の上限に当たったとき、1 日に何回呼んでいるかがどこにも出ていなかったので入れた。
//!
//! 1 回の呼び出しで送るのは、最大 `GROQ_MAX_RETRIES` + 1 回（既定 3 回）。以前は SDK の再試行（2 回）と
//! こちらの再試行が掛け算になり、回数制限が続くと 1 回で 9 回送っていた。`retry-after` にも上限が無く、
//! 極端な値が来ると枠を持ったまま待ち続けた（rust-09 の (g)）。待っている間も同時に送る数の枠は持ったまま
//! （Python と同じ）。
//!
//! もとは Bot の中にあった（`sycs_bot::groq`。Bot と管理画面は同じ名前のまま使う）。Web の相場の予測（W3-6）も
//! 使うので、共有の土台へ移した。そのとき、JSON の答えを求める呼び方（[`Groq::json_chat_completion`]。Python の
//! `create_json_chat_completion`。400 で断られたら JSON の求め方を外して送り直す）と、送り手の名前を決めて作る
//! 道（[`Groq::with_user_agent`]）を足した。どちらも Web だけが使う（Bot と管理画面の道は移す前と同じ）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;
use tracing::{debug, info, warn};

use crate::env::Env;
use crate::metrics::{Labels, Reporter};
use crate::python_repr::python_str;

/// 本番の API の場所（groq SDK の既定）。
pub const DEFAULT_BASE_URL: &str = "https://api.groq.com";

/// Bot と管理画面が送る送り手の名前（[`Groq::new`]）。
pub const BOT_USER_AGENT: &str = "sycs-bot (groq)";

/// 長い 429 のあと、そのモデルを呼ばない長さの上限（秒）。Groq の言う待ちが極端でも、ここで頭打ちにする。過ぎたら
/// 1 回だけ送って確かめ、まだ上限なら、また止める。
pub const MAX_COOLDOWN_SECONDS: f64 = 3600.0;

/// 1 日の上限の 429 なのに、待ちを読めなかったときに止める長さ（秒）。
pub const DAILY_LIMIT_FALLBACK_SECONDS: f64 = 600.0;

/// 設定。環境変数の名前・既定・下限は Python と同じ。
#[derive(Clone)]
pub struct GroqConfig {
    /// API の鍵（`GROQ_API_KEY`）。無ければ呼ばない。
    pub api_key: Option<String>,
    /// API の場所（`GROQ_BASE_URL`、groq SDK と同じ変数。テストで偽物に向ける）。
    pub base_url: String,
    /// 用途ごとに同時に送る数（`GROQ_MAX_CONCURRENT_REQUESTS`、既定 3・下限 1）。
    pub max_concurrent: usize,
    /// 用途ごとの送る間隔の下限（秒、`GROQ_MIN_REQUEST_INTERVAL_SECONDS`、既定 0.25・下限 0）。
    pub min_interval: f64,
    /// 再試行の回数（`GROQ_MAX_RETRIES`、既定 2・下限 0）。1 回の呼び出しで送るのは、これ + 1 回まで。
    pub max_retries: u32,
    /// 再試行の待ちの始まり（秒、`GROQ_RETRY_BASE_DELAY_SECONDS`、既定 2・下限 0.5）。
    pub retry_base_delay: f64,
    /// 再試行の待ちの上限（秒、`GROQ_RETRY_MAX_DELAY_SECONDS`、既定 20・下限は始まりの値）。
    pub retry_max_delay: f64,
    /// `retry-after` に従って待つ長さの上限（秒、`GROQ_MAX_RETRY_AFTER_SECONDS`、既定 30・下限 0）。
    pub max_retry_after: f64,
    /// Groq へ送るときだけ通すプロキシ（`GROQ_PROXY`。`http://ホスト:ポート`。無ければ直に送る）。
    ///
    /// 本番のグローバル IP は Groq に断られる（鍵が無くても 403 "Access denied. Please check your network
    /// settings."）ので、Cloudflare WARP のプロキシを通す。Discord など、ほかの外向きの通信は通さない。
    /// `socks5://` は使えない（reqwest の socks を入れていない）。WARP の HTTP の口を使う。
    pub proxy: Option<String>,
}

/// 鍵は表示しない（設定をログに出しても漏れないように）。
impl std::fmt::Debug for GroqConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroqConfig")
            .field("api_key", &self.api_key.as_ref().map(|_| "***"))
            .field("base_url", &self.base_url)
            .field("max_concurrent", &self.max_concurrent)
            // プロキシの URL は認証を含みうるので、有無だけ。
            .field("proxy", &self.proxy.as_ref().map(|_| "***"))
            .finish_non_exhaustive()
    }
}

impl GroqConfig {
    /// 環境変数から読む。
    pub fn from_env(env: &Env) -> Self {
        let base = env.float("GROQ_RETRY_BASE_DELAY_SECONDS", 2.0, Some(0.5), None);
        Self {
            api_key: env.raw("GROQ_API_KEY"),
            // SDK は空文字をそのまま場所にする（送れずに失敗する）。こちらは既定へ倒す。
            base_url: env
                .raw("GROQ_BASE_URL")
                .unwrap_or_else(|| DEFAULT_BASE_URL.into()),
            max_concurrent: usize::try_from(env.int(
                "GROQ_MAX_CONCURRENT_REQUESTS",
                3,
                Some(1),
                None,
            ))
            .unwrap_or(1),
            min_interval: env.float("GROQ_MIN_REQUEST_INTERVAL_SECONDS", 0.25, Some(0.0), None),
            max_retries: u32::try_from(env.int("GROQ_MAX_RETRIES", 2, Some(0), None)).unwrap_or(0),
            retry_base_delay: base,
            retry_max_delay: env.float("GROQ_RETRY_MAX_DELAY_SECONDS", 20.0, Some(base), None),
            max_retry_after: env.float("GROQ_MAX_RETRY_AFTER_SECONDS", 30.0, Some(0.0), None),
            proxy: env.raw("GROQ_PROXY"),
        }
    }
}

/// 呼び出しの失敗。
#[derive(Debug)]
pub enum GroqError {
    /// 鍵が無い。
    NoKey,
    /// 4xx・5xx（再試行のあと）。
    Status {
        /// 状態の番号。
        status: u16,
        /// `retry-after` の値（再試行の待ちに使う）。
        retry_after: Option<String>,
        /// `x-should-retry` の値（再試行するかに使う。SDK と同じ）。
        should_retry: Option<String>,
        /// 本文。
        body: String,
    },
    /// 時間切れ（再試行のあと）。
    Timeout,
    /// 接続などの失敗（再試行のあと）。
    Connection(String),
    /// 応答を JSON として読めなかった。
    Decode(String),
    /// 前の長い 429（1 日の上限など）で、このモデルをしばらく呼ばないと決めてある（送っていない）。
    Cooldown {
        /// 止めているモデル。
        model: String,
        /// 止めている残りの秒数（切り上げ）。
        remaining_seconds: u64,
    },
}

impl std::fmt::Display for GroqError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoKey => f.write_str("GROQ_API_KEY が設定されていない。"),
            // SDK の APIStatusError と同じ書き方。
            Self::Status { status, body, .. } => write!(f, "Error code: {status} - {body}"),
            Self::Timeout => f.write_str("Request timed out."),
            Self::Connection(e) => write!(f, "Connection error. ({e})"),
            Self::Decode(e) => write!(f, "応答を読めませんでした: {e}"),
            Self::Cooldown {
                model,
                remaining_seconds,
            } => write!(
                f,
                "Groq の回数の上限に当たっているので、{model} はあと {remaining_seconds} 秒呼びません（送っていません）"
            ),
        }
    }
}

impl GroqError {
    /// 回数の上限で答えをもらえなかったか（429 か、前の長い 429 で止めている）。上限はモデルごとなので、別のモデルなら
    /// 通ることがある。
    pub fn is_rate_limited(&self) -> bool {
        matches!(
            self,
            Self::Status { status: 429, .. } | Self::Cooldown { .. }
        )
    }

    /// こちらで再試行する失敗か。Python の `_is_retryable`。
    ///
    /// 回数制限（429）は再試行する（長い 429 は、[`Groq::chat_completion`] がここを見る前に諦める）。ほかは SDK の
    /// 再試行を切る前に SDK が再試行していたもの（groq SDK の `_should_retry`）: 接続の失敗・時間切れ、
    /// `x-should-retry` が true のもの、無ければ 408・409・5xx。
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Status { status: 429, .. } | Self::Timeout | Self::Connection(_) => true,
            Self::Status {
                status,
                should_retry,
                ..
            } => sdk_should_retry(*status, should_retry.as_deref()),
            Self::NoKey | Self::Decode(_) | Self::Cooldown { .. } => false,
        }
    }
}

/// 429 の本文の `Please try again in 14m24s` から、待ちの秒数を読む（`1h2m3.5s`・`7.66s`・`380ms` も）。無い・読めない
/// なら `None`。
pub fn try_again_seconds(body: &str) -> Option<f64> {
    const MARK: &str = "try again in ";
    let rest = &body[body.find(MARK)? + MARK.len()..];
    let bytes = rest.as_bytes();
    let mut i = 0;
    let mut total = 0.0;
    let mut read_any = false;
    loop {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i > start && i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
        if i == start {
            break;
        }
        let Ok(value) = rest[start..i].parse::<f64>() else {
            break;
        };
        let tail = &rest[i..];
        // ミリ秒は掛けずに割る（0.001 は 2 進で割り切れないので）。
        let (multiplier, divisor, width) = if tail.starts_with("ms") {
            (1.0, 1000.0, 2)
        } else if tail.starts_with('h') {
            (3600.0, 1.0, 1)
        } else if tail.starts_with('m') {
            (60.0, 1.0, 1)
        } else if tail.starts_with('s') {
            (1.0, 1.0, 1)
        } else {
            break;
        };
        i += width;
        total += value * multiplier / divisor;
        read_any = true;
    }
    read_any.then_some(total)
}

/// 1 日の上限の 429 か（本文に `per day`。Groq は `requests per day (RPD)`・`tokens per day (TPD)` と書く）。
pub fn is_daily_limit(body: &str) -> bool {
    body.to_ascii_lowercase().contains("per day")
}

/// 長い 429 なら、そのモデルを止める秒数（上限をかける前）。でなければ `None`（ふつうに再試行する）。
///
/// 長い 429 は、1 日の上限か、Groq の言う待ち（`retry-after` と本文の `try again in …` の長いほう）が
/// `max_retry_after`（`GROQ_MAX_RETRY_AFTER_SECONDS`）を超えるもの。1 日の上限で待ちを読めなければ
/// [`DAILY_LIMIT_FALLBACK_SECONDS`]。
pub fn long_rate_limit(error: &GroqError, max_retry_after: f64) -> Option<f64> {
    let GroqError::Status {
        status: 429,
        retry_after,
        body,
        ..
    } = error
    else {
        return None;
    };
    // 0 以下・NaN は「待ちの指示なし」（NaN は比べると偽）。
    let header = retry_after
        .as_deref()
        .and_then(python_float)
        .filter(|s| *s > 0.0);
    let wait = match (header, try_again_seconds(body)) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    let daily = is_daily_limit(body);
    match wait {
        Some(wait) if daily || wait > max_retry_after => Some(wait),
        None if daily => Some(DAILY_LIMIT_FALLBACK_SECONDS),
        _ => None,
    }
}

/// JSON の答えを求める呼び出しの中身（Python の `create_json_chat_completion` の引数）。
#[derive(Clone, Debug, PartialEq)]
pub struct JsonChatRequest {
    /// `model`。
    pub model: String,
    /// `messages`（役割と中身の組。Python の `[{"role": …, "content": …}]`）。
    pub messages: Vec<(String, String)>,
    /// `max_completion_tokens`（推論のぶんも見込んだ枠。逃げ道でも外さない）。
    pub max_completion_tokens: i64,
    /// `temperature`（無ければ送らない）。
    pub temperature: Option<f64>,
    /// `reasoning_effort`（無い・空なら送らない。Python の `if reasoning_effort:`）。
    pub reasoning_effort: Option<String>,
}

impl JsonChatRequest {
    /// `messages` の JSON。
    fn messages_json(&self) -> Value {
        Value::Array(
            self.messages
                .iter()
                .map(|(role, content)| json!({"role": role, "content": content}))
                .collect(),
        )
    }

    /// 逃げ道の本文（Python の `base_kwargs`）。鍵の並びは groq SDK が本文を組む順（messages・model のあとは
    /// 名前の順）。
    pub fn base_body(&self) -> Value {
        let mut body = Map::new();
        body.insert("messages".into(), self.messages_json());
        body.insert("model".into(), Value::String(self.model.clone()));
        body.insert(
            "max_completion_tokens".into(),
            Value::from(self.max_completion_tokens),
        );
        if let Some(temperature) = self.temperature {
            body.insert("temperature".into(), json!(temperature));
        }
        Value::Object(body)
    }

    /// 求める本文（Python の `preferred_kwargs`。JSON で答えさせ、推論の文を答えに混ぜない）。
    pub fn preferred_body(&self) -> Value {
        let mut body = Map::new();
        body.insert("messages".into(), self.messages_json());
        body.insert("model".into(), Value::String(self.model.clone()));
        body.insert(
            "max_completion_tokens".into(),
            Value::from(self.max_completion_tokens),
        );
        if let Some(effort) = self.reasoning_effort.as_deref().filter(|e| !e.is_empty()) {
            body.insert("reasoning_effort".into(), Value::String(effort.to_string()));
        }
        body.insert("reasoning_format".into(), Value::String("hidden".into()));
        body.insert("response_format".into(), json!({"type": "json_object"}));
        if let Some(temperature) = self.temperature {
            body.insert("temperature".into(), json!(temperature));
        }
        Value::Object(body)
    }
}

/// Python の真偽（`None`・`False`・0・空の文字・空の並び・空の辞書は偽）。
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|x| x != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// 補完の答えから `(content, finish_reason)` を取り出す（Python の `create_json_chat_completion` の後半）。
///
/// `choices` が空か null なら答えは空の文字（Python の `response.choices[0] if response.choices else None`）。
/// `choices` そのものが無い・並びでないなら読めない答え（Python は属性や位置を引けずに例外になる）。content が
/// 偽（null・空）なら空の文字、文字でなければ Python の `str()`。
pub fn completion_text(response: &Value) -> Result<(String, Option<String>), GroqError> {
    let Some(choices) = response.get("choices") else {
        return Err(GroqError::Decode("応答に choices が無い".into()));
    };
    let choice = match choices {
        Value::Array(items) => items.first(),
        other if !truthy(other) => None,
        _ => return Err(GroqError::Decode("応答の choices が並びでない".into())),
    };
    let content = choice
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"));
    let text = match content {
        Some(Value::String(text)) => text.clone(),
        Some(other) if truthy(other) => python_str(other),
        _ => String::new(),
    };
    let finish_reason = choice
        .and_then(|choice| choice.get("finish_reason"))
        .filter(|reason| !reason.is_null())
        .map(python_str);
    Ok((text, finish_reason))
}

/// 1 日の回数の上限と残り（応答の見出しで聞いたもの）と、聞いた時刻。
#[derive(Clone, Copy, Debug, PartialEq)]
struct Quota {
    limit: f64,
    remaining: f64,
    at: Instant,
}

impl Quota {
    /// 応答の見出し（`x-ratelimit-limit-requests`・`x-ratelimit-remaining-requests`。どちらも 1 日の回数）から読む。
    /// 無い・数でないなら `None`。
    fn read(limit: Option<&str>, remaining: Option<&str>, at: Instant) -> Option<Self> {
        let number = |text: Option<&str>| {
            text.and_then(python_float)
                .filter(|x| x.is_finite() && *x >= 0.0)
        };
        Some(Self {
            limit: number(limit)?,
            remaining: number(remaining)?,
            at,
        })
    }

    /// `now` の残り。使った分は日付の変わり目にまとめて戻るのではなく、1 日かけて 1 回ずつ戻る（上限 100 回なら
    /// 14 分 24 秒ごとに 1 回。429 の本文の `try again in 14m24s`）ので、聞いてから経ったぶんを足す（上限まで）。
    fn remaining_at(&self, now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        let back = (elapsed * self.limit / 86_400.0).floor();
        (self.remaining + back).min(self.limit)
    }
}

/// 用途ごとの枠と、最後に送った時刻。
struct Bucket {
    gate: Semaphore,
    last_call: tokio::sync::Mutex<Option<Instant>>,
}

/// Groq を呼ぶ口。1 つを使い回す（用途ごとの枠を共有するため）。
pub struct Groq {
    config: GroqConfig,
    http: reqwest::Client,
    buckets: Mutex<HashMap<String, Arc<Bucket>>>,
    /// 長い 429 で止めているモデルと、止める終わりの時刻（[`long_rate_limit`]）。
    cooldowns: Mutex<HashMap<String, Instant>>,
    /// モデルごとの、1 日の回数の残り（最後の応答で聞いたもの）。
    quotas: Mutex<HashMap<String, Quota>>,
    /// 回数を数える先（無ければ数えない）。
    reporter: Option<Arc<Reporter>>,
}

impl Groq {
    /// 作る（送り手の名前は [`BOT_USER_AGENT`]。Bot と管理画面が使う形）。
    pub fn new(config: GroqConfig) -> Self {
        Self::with_user_agent(config, BOT_USER_AGENT)
    }

    /// 送り手の名前を決めて作る（Web の予測が使う）。
    pub fn with_user_agent(config: GroqConfig, user_agent: &str) -> Self {
        let mut builder = reqwest::Client::builder().user_agent(user_agent);
        if let Some(url) = config.proxy.as_deref() {
            // 決めたプロキシを足すと、環境変数のプロキシ（HTTPS_PROXY など）は見なくなる。
            match reqwest::Proxy::all(url) {
                Ok(proxy) => builder = builder.proxy(proxy),
                // 読めなければ直に送る（本番なら 403 で失敗する）。URL は認証を含みうるので出さない。
                Err(_) => warn!(
                    "GROQ_PROXY を読めないので、プロキシを通さずに送る（http://ホスト:ポート の形で書く。socks5:// は使えない）"
                ),
            }
        }
        let http = builder.build().unwrap_or_default();
        Self {
            config,
            http,
            buckets: Mutex::new(HashMap::new()),
            cooldowns: Mutex::new(HashMap::new()),
            quotas: Mutex::new(HashMap::new()),
            reporter: None,
        }
    }

    /// 呼び出しの回数を、報告口のカウンタ `groq_requests_total{app,bucket,model,result}` に数える。`result` は `ok`・
    /// `limited`（429）・`error`（ほかの失敗）・`held`（止めているので送らなかった）。再試行も 1 回ずつ数える。
    #[must_use]
    pub fn with_reporter(mut self, reporter: Arc<Reporter>) -> Self {
        self.reporter = Some(reporter);
        self
    }

    fn count(&self, bucket: &str, model: &str, result: &str) {
        let Some(reporter) = &self.reporter else {
            return;
        };
        let labels: Labels = [
            ("app", reporter.app()),
            ("bucket", bucket),
            ("model", model),
            ("result", result),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
        reporter.counters().add("groq_requests_total", &labels, 1);
    }

    fn quota(&self, model: &str) -> Option<Quota> {
        let quotas = self.quotas.lock().unwrap_or_else(|p| p.into_inner());
        quotas.get(model).copied()
    }

    /// そのモデルの 1 日の回数の残り（最後の応答で聞いた残りに、そのあと戻ったはずの分を足したもの）。まだ 1 回も
    /// 答えをもらっていなければ `None`。
    pub fn remaining_requests(&self, model: &str) -> Option<f64> {
        self.quota(model).map(|q| q.remaining_at(Instant::now()))
    }

    /// そのモデルを止めているなら、残りの長さ。終わっていれば覚えを消して `None`。
    fn cooldown_remaining(&self, model: &str) -> Option<Duration> {
        let mut cooldowns = self.cooldowns.lock().unwrap_or_else(|p| p.into_inner());
        let until = *cooldowns.get(model)?;
        let now = Instant::now();
        if until > now {
            Some(until - now)
        } else {
            cooldowns.remove(model);
            None
        }
    }

    /// そのモデルを `seconds` 秒（上限 [`MAX_COOLDOWN_SECONDS`]）止める。もう止めていれば、長いほうにする。
    fn open_cooldown(&self, model: &str, seconds_to_hold: f64) {
        let until = Instant::now() + seconds(seconds_to_hold.min(MAX_COOLDOWN_SECONDS));
        let mut cooldowns = self.cooldowns.lock().unwrap_or_else(|p| p.into_inner());
        let entry = cooldowns.entry(model.to_string()).or_insert(until);
        if *entry < until {
            *entry = until;
        }
    }

    /// 止めているモデルへの呼び出しの失敗（送らなかった回数にも数える）。
    fn cooldown_error(&self, bucket: &str, model: &str, remaining: Duration) -> GroqError {
        self.count(bucket, model, "held");
        GroqError::Cooldown {
            model: model.to_string(),
            remaining_seconds: remaining.as_secs_f64().ceil() as u64,
        }
    }

    /// 鍵があるか（無ければ呼べない）。
    pub fn has_key(&self) -> bool {
        self.config.api_key.is_some()
    }

    fn bucket(&self, name: &str) -> Arc<Bucket> {
        let mut buckets = self.buckets.lock().unwrap_or_else(|p| p.into_inner());
        Arc::clone(buckets.entry(name.to_string()).or_insert_with(|| {
            Arc::new(Bucket {
                gate: Semaphore::new(self.config.max_concurrent),
                last_call: tokio::sync::Mutex::new(None),
            })
        }))
    }

    /// チャットの補完を呼ぶ。Python の `create_chat_completion`。`timeout` は 1 回の送信の上限
    /// （SDK の `timeout`。用途ごとに違う）。
    ///
    /// 送るのは最大 `max_retries` + 1 回（再試行は [`GroqError::is_retryable`] が真の失敗だけ）。長い 429
    /// （[`long_rate_limit`]）は再試行せずに諦め、そのモデル（本文の `model`）をしばらく止める。止めている間は送らずに
    /// [`GroqError::Cooldown`]。
    pub async fn chat_completion(
        &self,
        bucket: &str,
        timeout: Duration,
        body: &Value,
    ) -> Result<Value, GroqError> {
        let Some(api_key) = self.config.api_key.as_deref() else {
            return Err(GroqError::NoKey);
        };
        let model = body.get("model").and_then(Value::as_str).unwrap_or("");
        if let Some(remaining) = self.cooldown_remaining(model) {
            return Err(self.cooldown_error(bucket, model, remaining));
        }
        let slot = self.bucket(bucket);
        // 待っている間も枠は持ったまま（Python の `async with semaphore` と同じ）。
        let _permit = slot.gate.acquire().await;
        let mut attempt = 0;
        loop {
            self.respect_min_interval(&slot).await;
            // 枠や間隔を待つ間に、ほかの呼び出しが長い 429 を受けて止めたかもしれない。
            if let Some(remaining) = self.cooldown_remaining(model) {
                return Err(self.cooldown_error(bucket, model, remaining));
            }
            let error = match self.send_once(api_key, timeout, model, body).await {
                Ok(response) => {
                    self.count(bucket, model, "ok");
                    let left = self.quota(model).map_or_else(
                        || "不明".to_string(),
                        |q| format!("{}/{}", q.remaining, q.limit),
                    );
                    info!("Groq に尋ねました bucket={bucket} model={model} 1 日の残り={left}");
                    return Ok(response);
                }
                Err(error) => error,
            };
            let limited = matches!(error, GroqError::Status { status: 429, .. });
            self.count(bucket, model, if limited { "limited" } else { "error" });
            if let Some(hold) = long_rate_limit(&error, self.config.max_retry_after) {
                self.open_cooldown(model, hold);
                let kind = match &error {
                    GroqError::Status { body, .. } if is_daily_limit(body) => "1 日の上限",
                    _ => "長い待ちの指示",
                };
                warn!(
                    "Groq の回数の上限に当たった（{kind}）。再試行せず、{model} を {:.0} 秒呼ばない bucket={bucket}",
                    hold.min(MAX_COOLDOWN_SECONDS)
                );
                return Err(error);
            }
            if attempt >= self.config.max_retries || !error.is_retryable() {
                return Err(error);
            }
            let retry_after = match &error {
                GroqError::Status { retry_after, .. } => retry_after.as_deref(),
                _ => None,
            };
            let delay = rate_limit_delay(
                attempt,
                retry_after,
                self.config.retry_base_delay,
                self.config.retry_max_delay,
                self.config.max_retry_after,
            ) + 0.5 * unit_random();
            if limited {
                warn!(
                    "Groq APIレート制限を検知。{delay:.1}秒待機してリトライ bucket={bucket} attempt={}/{}",
                    attempt + 1,
                    self.config.max_retries
                );
            } else {
                warn!(
                    "Groq APIの一時的な失敗を検知（{}）。{delay:.1}秒待機してリトライ bucket={bucket} attempt={}/{}",
                    failure_kind(&error),
                    attempt + 1,
                    self.config.max_retries
                );
            }
            debug!("再試行する失敗: {error}");
            tokio::time::sleep(seconds(delay)).await;
            attempt += 1;
        }
    }

    /// JSON の答えを求めて呼ぶ。Python の `create_json_chat_completion`（答えは `(content, finish_reason)`）。
    ///
    /// `response_format`（JSON で答える）・`reasoning_format`（推論の文を混ぜない）・`reasoning_effort` を付けて
    /// 送り、400 で断られたら（設定したモデルがそれを解さない）、外して送り直す（`max_completion_tokens` は残す）。
    /// 再試行の決まりは [`Groq::chat_completion`] のまま（400 は、`x-should-retry` が true でなければ再試行しない）。
    pub async fn json_chat_completion(
        &self,
        bucket: &str,
        timeout: Duration,
        request: &JsonChatRequest,
    ) -> Result<(String, Option<String>), GroqError> {
        let preferred = request.preferred_body();
        let response = match self.chat_completion(bucket, timeout, &preferred).await {
            Err(error @ GroqError::Status { status: 400, .. }) => {
                warn!(
                    "GroqのJSONモード指定が拒否されたため最小構成で再試行する bucket={bucket} model={} err={error}",
                    request.model
                );
                self.chat_completion(bucket, timeout, &request.base_body())
                    .await?
            }
            other => other?,
        };
        completion_text(&response)
    }

    /// 前に送ってから間隔の下限が経つまで待つ。Python の `_respect_min_interval`。
    ///
    /// 「経った時間を見る」と「待って時刻を書く」を 1 つの錠の中でする。分けると、同時に来た
    /// 呼び出しが全員「もう十分経った」を見て素通りする。
    ///
    /// 返すのは「送ってよくなった時刻」（次の呼び出しはここから間隔を数える）。
    async fn respect_min_interval(&self, slot: &Bucket) -> Instant {
        if self.config.min_interval <= 0.0 {
            return Instant::now();
        }
        let mut last = slot.last_call.lock().await;
        if let Some(at) = *last {
            let wait = self.config.min_interval - at.elapsed().as_secs_f64();
            if wait > 0.0 {
                tokio::time::sleep(seconds(wait)).await;
            }
        }
        let now = Instant::now();
        *last = Some(now);
        now
    }

    /// 1 回だけ送る（SDK の再試行は無い。Python の `AsyncGroq(max_retries=0)` の `create`）。
    async fn send_once(
        &self,
        api_key: &str,
        timeout: Duration,
        model: &str,
        body: &Value,
    ) -> Result<Value, GroqError> {
        let url = format!(
            "{}/openai/v1/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );
        let sent = self
            .http
            .post(&url)
            .bearer_auth(api_key)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .timeout(timeout)
            .body(body.to_string())
            .send()
            .await;
        // SDK は本文まで読み終えてから状態を見る（本文の途中の失敗も、接続の失敗として再試行する）。
        let outcome = match sent {
            Ok(response) => {
                let status = response.status().as_u16();
                let headers = response.headers().clone();
                response.bytes().await.map(|b| (status, headers, b))
            }
            Err(e) => Err(e),
        };
        let (status, headers, bytes) = outcome.map_err(|e| {
            if e.is_timeout() {
                GroqError::Timeout
            } else {
                GroqError::Connection(e.to_string())
            }
        })?;
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        // 1 日の残りは、断られた応答にも付いてくる。
        let quota = Quota::read(
            header("x-ratelimit-limit-requests").as_deref(),
            header("x-ratelimit-remaining-requests").as_deref(),
            Instant::now(),
        );
        if let Some(quota) = quota {
            let mut quotas = self.quotas.lock().unwrap_or_else(|p| p.into_inner());
            quotas.insert(model.to_string(), quota);
        }
        if status >= 400 {
            return Err(GroqError::Status {
                status,
                retry_after: header("retry-after"),
                should_retry: header("x-should-retry"),
                body: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        serde_json::from_slice(&bytes).map_err(|e| GroqError::Decode(e.to_string()))
    }
}

/// 再試行のログに出す、失敗の種類。
fn failure_kind(error: &GroqError) -> String {
    match error {
        GroqError::Status { status, .. } => format!("状態 {status}"),
        GroqError::Timeout => "時間切れ".into(),
        GroqError::Connection(_) => "接続の失敗".into(),
        GroqError::NoKey | GroqError::Decode(_) | GroqError::Cooldown { .. } => {
            "再試行しない失敗".into()
        }
    }
}

/// SDK が再試行していた応答か。groq SDK の `_should_retry`（`x-should-retry` があればそれに従う）。
pub fn sdk_should_retry(status: u16, x_should_retry: Option<&str>) -> bool {
    match x_should_retry {
        Some("true") => return true,
        Some("false") => return false,
        _ => {}
    }
    matches!(status, 408 | 409 | 429) || status >= 500
}

/// 再試行の待ち（秒、揺らぎの前）。Python の `create_chat_completion` の待ち方と `_retry_after_seconds`。
///
/// `retry-after`（秒）があればそれ（負・NaN は 0、`max_retry_after` で頭打ち）。無い・読めないなら始まりの値から
/// 倍々で、上限まで。
pub fn rate_limit_delay(
    attempt: u32,
    retry_after: Option<&str>,
    base: f64,
    max: f64,
    max_retry_after: f64,
) -> f64 {
    match retry_after.and_then(python_float) {
        // Python の min(上限, max(0.0, x))（NaN も 0 になる）。
        Some(after) => {
            if after > 0.0 {
                after.min(max_retry_after)
            } else {
                0.0
            }
        }
        None => (base * 2f64.powi(attempt.min(1000) as i32)).min(max),
    }
}

/// Python の `float(text)`（ASCII の範囲）。前後の ASCII の空白（`\v` も含む）を許し、`_` は数字の間だけ
/// 許す。`inf`・`infinity`・`nan`（大文字・小文字を問わず、符号つきも）を読む。
///
/// ASCII 以外は読まない（Python は全角の数字なども読む）。ヘッダーの値は ASCII しか届かない
/// （reqwest の `to_str` が ASCII 以外を拒む）ので、ここで差は出ない。
pub fn python_float(text: &str) -> Option<f64> {
    let t = text.trim_matches([' ', '\t', '\n', '\u{0B}', '\u{0C}', '\r']);
    let chars: Vec<char> = t.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if *c == '_' {
            let digit = |j: Option<usize>| {
                j.and_then(|j| chars.get(j))
                    .is_some_and(|c| c.is_ascii_digit())
            };
            if !digit(i.checked_sub(1)) || !digit(Some(i + 1)) {
                return None;
            }
        }
    }
    let cleaned: String = chars.iter().filter(|c| **c != '_').collect();
    // Rust の f64 の読み方は、Python の float の文法（符号・小数点・指数・inf・nan）と同じ。
    if cleaned.is_empty() || !cleaned.is_ascii() {
        return None;
    }
    cleaned.parse().ok()
}

/// Python の `str.isspace`（`str.strip()` が落とす文字）。Rust の空白に、区切りの制御文字
/// （U+001C〜U+001F）を足したもの。
pub fn python_is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1C}'..='\u{1F}').contains(&c)
}

/// 0 以上 1 未満の乱数（揺らぎに使う。暗号には使わない）。
fn unit_random() -> f64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    (hasher.finish() >> 11) as f64 / (1u64 << 53) as f64
}

/// 秒数を待ち時間にする。大きすぎる・無限大は「ずっと」（Python の `asyncio.sleep(inf)` と同じ）。
fn seconds(value: f64) -> Duration {
    Duration::try_from_secs_f64(value.max(0.0)).unwrap_or(Duration::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Python の float() と同じものを読み、同じものを拒むこと（Python 3.13 で確かめた値）。
    #[test]
    fn python_float_reads_what_python_reads() {
        let ok: &[(&str, f64)] = &[
            ("1", 1.0),
            (" 2.5 ", 2.5),
            ("+3", 3.0),
            ("-0.5", -0.5),
            ("1_000", 1000.0),
            ("1_0.2_5", 10.25),
            ("1e3", 1000.0),
            ("1E-2", 0.01),
            (".5", 0.5),
            ("5.", 5.0),
            ("\t7\n", 7.0),
            ("\u{0B}8\u{0C}", 8.0),
            ("1e1_0", 1e10),
        ];
        for (text, want) in ok {
            assert_eq!(python_float(text), Some(*want), "{text:?}");
        }
        for text in ["inf", "-Infinity", "+INF"] {
            assert!(python_float(text).unwrap().is_infinite(), "{text}");
        }
        assert!(python_float("nan").unwrap().is_nan());
        for text in [
            "",
            " ",
            "abc",
            "1__0",
            "_1",
            "1_",
            "1_.5",
            "1._5",
            "0x10",
            "1,5",
            "1 2",
            "e5",
            "inf_",
            "1_e5",
            // str.strip() は落とすが、float() は落とさない区切りの制御文字。
            "\u{1C}8\u{1F}",
        ] {
            assert_eq!(python_float(text), None, "{text:?}");
        }
    }

    /// x-should-retry に従い、無ければ 408・409・429・5xx だけ再試行すること。
    #[test]
    fn the_sdk_retries_the_same_statuses() {
        for s in [408, 409, 429, 500, 502, 503, 599] {
            assert!(sdk_should_retry(s, None), "{s}");
        }
        for s in [400, 401, 403, 404, 422] {
            assert!(!sdk_should_retry(s, None), "{s}");
        }
        assert!(sdk_should_retry(400, Some("true")));
        assert!(!sdk_should_retry(500, Some("false")));
        // true・false 以外は無いのと同じ。
        assert!(sdk_should_retry(500, Some("TRUE")));
        assert!(!sdk_should_retry(400, Some("yes")));
    }

    /// こちらで再試行する失敗: 回数制限は x-should-retry に関わらず必ず、時間切れ・接続の失敗も。ほかは SDK と同じ。
    #[test]
    fn retryable_failures_follow_python() {
        let status = |status: u16, should: Option<&str>| GroqError::Status {
            status,
            retry_after: None,
            should_retry: should.map(str::to_string),
            body: String::new(),
        };
        assert!(status(429, Some("false")).is_retryable());
        assert!(status(503, None).is_retryable());
        assert!(status(408, None).is_retryable());
        assert!(!status(500, Some("false")).is_retryable());
        assert!(status(400, Some("true")).is_retryable());
        assert!(!status(400, None).is_retryable());
        assert!(!status(401, None).is_retryable());
        assert!(GroqError::Timeout.is_retryable());
        assert!(GroqError::Connection("reset".into()).is_retryable());
        assert!(!GroqError::Decode("eof".into()).is_retryable());
        assert!(!GroqError::NoKey.is_retryable());
    }

    /// 1 日の残りを見出しから読むこと（どちらかが無い・数でないなら読まない）。
    #[test]
    fn the_daily_quota_is_read_from_the_headers() {
        let at = Instant::now();
        let quota = Quota::read(Some("100"), Some("57"), at).unwrap();
        assert_eq!((quota.limit, quota.remaining), (100.0, 57.0));
        for (limit, remaining) in [
            (None, Some("1")),
            (Some("100"), None),
            (Some("many"), Some("1")),
            (Some("100"), Some("-1")),
            (Some("inf"), Some("1")),
        ] {
            assert_eq!(
                Quota::read(limit, remaining, at),
                None,
                "{limit:?} {remaining:?}"
            );
        }
    }

    /// 聞いてから経ったぶんだけ 1 回ずつ戻り（上限 100 回なら 864 秒ごと）、上限は超えないこと。
    #[test]
    fn the_daily_quota_comes_back_one_by_one() {
        let at = Instant::now();
        let quota = Quota::read(Some("100"), Some("0"), at).unwrap();
        for (elapsed, want) in [(0, 0.0), (863, 0.0), (864, 1.0), (8_640, 10.0)] {
            let now = at + Duration::from_secs(elapsed);
            assert_eq!(quota.remaining_at(now), want, "{elapsed} 秒後");
        }
        let nearly_full = Quota::read(Some("100"), Some("99"), at).unwrap();
        let later = at + Duration::from_secs(86_400);
        assert_eq!(nearly_full.remaining_at(later), 100.0);
    }

    /// 別のモデルに回してよい失敗は、429 と、止めているときだけ。
    #[test]
    fn only_limits_count_as_rate_limited() {
        assert!(status_429(None, "").is_rate_limited());
        let held = GroqError::Cooldown {
            model: "m".into(),
            remaining_seconds: 1,
        };
        assert!(held.is_rate_limited());
        for other in [
            GroqError::NoKey,
            GroqError::Timeout,
            GroqError::Connection("reset".into()),
            GroqError::Decode("eof".into()),
            GroqError::Status {
                status: 500,
                retry_after: None,
                should_retry: None,
                body: String::new(),
            },
        ] {
            assert!(!other.is_rate_limited(), "{other:?}");
        }
    }

    /// 再試行の待ち: retry-after（負・NaN は 0、上限 30 秒で頭打ち）か、始まりの値から倍々で上限まで。
    #[test]
    fn retries_wait_like_the_python_wrapper() {
        assert_eq!(rate_limit_delay(0, Some("7"), 2.0, 20.0, 30.0), 7.0);
        assert_eq!(rate_limit_delay(0, Some("30"), 2.0, 20.0, 30.0), 30.0);
        assert_eq!(rate_limit_delay(0, Some("120"), 2.0, 20.0, 30.0), 30.0);
        assert_eq!(rate_limit_delay(0, Some("100000"), 2.0, 20.0, 30.0), 30.0);
        assert_eq!(rate_limit_delay(0, Some("inf"), 2.0, 20.0, 30.0), 30.0);
        assert_eq!(rate_limit_delay(0, Some("120"), 2.0, 20.0, 0.0), 0.0);
        assert_eq!(rate_limit_delay(0, Some("-3"), 2.0, 20.0, 30.0), 0.0);
        assert_eq!(rate_limit_delay(0, Some("nan"), 2.0, 20.0, 30.0), 0.0);
        assert_eq!(rate_limit_delay(0, None, 2.0, 20.0, 30.0), 2.0);
        assert_eq!(rate_limit_delay(1, Some("soon"), 2.0, 20.0, 30.0), 4.0);
        assert_eq!(rate_limit_delay(4, None, 2.0, 20.0, 30.0), 20.0);
    }

    /// 本番で受けた 1 日の上限の 429 の本文（組織の ID は伏せた）。
    const RPD_BODY: &str = r#"{"error":{"message":"Rate limit reached for model `openai/gpt-oss-120b` in organization `org_x` service tier `on_demand` on requests per day (RPD): Limit 100, Used 100, Requested 1. Please try again in 14m24s. Need more tokens? Upgrade to Dev Tier today at https://console.groq.com/settings/billing","type":"requests","code":"rate_limit_exceeded"}}"#;

    fn status_429(retry_after: Option<&str>, body: &str) -> GroqError {
        GroqError::Status {
            status: 429,
            retry_after: retry_after.map(str::to_string),
            should_retry: None,
            body: body.into(),
        }
    }

    /// 本文の「try again in …」を秒にすること（時・分・秒・ミリ秒。後ろの句点は読まない）。
    #[test]
    fn try_again_in_is_read_as_seconds() {
        assert_eq!(try_again_seconds(RPD_BODY), Some(864.0));
        assert_eq!(try_again_seconds("Please try again in 7.5s."), Some(7.5));
        assert_eq!(try_again_seconds("try again in 1h2m3.5s"), Some(3723.5));
        let near = |got: Option<f64>, want: f64| got.is_some_and(|g| (g - want).abs() < 1e-9);
        assert!(near(try_again_seconds("try again in 380ms"), 0.38));
        assert!(near(try_again_seconds("try again in 2m59.904s"), 179.904));
        assert_eq!(try_again_seconds("try again in soon"), None);
        assert_eq!(try_again_seconds("slow down"), None);
        // 単位の無い数は読まない。
        assert_eq!(try_again_seconds("try again in 5"), None);
    }

    /// 長い 429: 1 日の上限、または待ち（見出しと本文の長いほう）が上限を超えるもの。ほかは None（再試行する）。
    #[test]
    fn long_rate_limits_are_daily_or_longer_than_the_cap() {
        // 1 日の上限。見出しが無くても本文の待ち（14 分 24 秒）。
        assert_eq!(
            long_rate_limit(&status_429(None, RPD_BODY), 30.0),
            Some(864.0)
        );
        // 見出しのほうが長ければ見出し。
        assert_eq!(
            long_rate_limit(&status_429(Some("900"), RPD_BODY), 30.0),
            Some(900.0)
        );
        // 1 日の上限なら、待ちが短くても再試行しない。
        let short_daily = "Limit 100 on tokens per day (TPD). Please try again in 5s.";
        assert_eq!(
            long_rate_limit(&status_429(None, short_daily), 30.0),
            Some(5.0)
        );
        // 1 日の上限で待ちを読めなければ、決まった長さ。
        assert_eq!(
            long_rate_limit(&status_429(None, "requests per day (RPD)"), 30.0),
            Some(DAILY_LIMIT_FALLBACK_SECONDS)
        );
        // 1 分の上限でも、待ちが上限を超えれば長い。
        assert_eq!(
            long_rate_limit(&status_429(Some("120"), "x"), 30.0),
            Some(120.0)
        );
        // 上限以内の 1 分の上限・待ちの指示が無い・0 は、ふつうに再試行する。
        let minute = "Rate limit reached for model `m`. Please try again in 7.5s.";
        assert_eq!(long_rate_limit(&status_429(Some("0"), minute), 30.0), None);
        assert_eq!(long_rate_limit(&status_429(Some("30"), "x"), 30.0), None);
        assert_eq!(long_rate_limit(&status_429(None, "slow down"), 30.0), None);
        assert_eq!(long_rate_limit(&status_429(Some("nan"), "x"), 30.0), None);
        // 429 でなければ長くない。
        let server = GroqError::Status {
            status: 503,
            retry_after: Some("900".into()),
            should_retry: None,
            body: RPD_BODY.into(),
        };
        assert_eq!(long_rate_limit(&server, 30.0), None);
        assert_eq!(long_rate_limit(&GroqError::Timeout, 30.0), None);
    }

    /// 止めたモデルは、送らずに Cooldown になること（別のモデルは止めない）。止める長さには上限があり、長いほうを残す。
    #[tokio::test]
    async fn a_cooled_down_model_is_not_sent() {
        let groq = Groq::new(GroqConfig {
            api_key: Some("k".into()),
            // 送ったら届かない場所（止めていれば送らないので、ここには来ない）。
            base_url: "http://127.0.0.1:9".into(),
            max_concurrent: 1,
            min_interval: 0.0,
            max_retries: 0,
            retry_base_delay: 0.5,
            retry_max_delay: 0.5,
            max_retry_after: 30.0,
            proxy: None,
        });
        groq.open_cooldown("m", 864.0);
        let result = groq
            .chat_completion("chat", Duration::from_secs(1), &json!({"model": "m"}))
            .await;
        match result {
            Err(GroqError::Cooldown {
                model,
                remaining_seconds,
            }) => {
                assert_eq!(model, "m");
                assert!(
                    (860..=864).contains(&remaining_seconds),
                    "{remaining_seconds}"
                );
            }
            other => panic!("止めたモデルに送った: {other:?}"),
        }
        assert!(groq.cooldown_remaining("other").is_none());
        // 短くは上書きしない。上限で頭打ち。
        groq.open_cooldown("m", 1.0);
        assert!(groq.cooldown_remaining("m").unwrap() > Duration::from_secs(800));
        groq.open_cooldown("huge", f64::INFINITY);
        let huge = groq.cooldown_remaining("huge").unwrap();
        assert!(huge <= seconds(MAX_COOLDOWN_SECONDS), "{huge:?}");
        // 終わった覚えは消す。
        groq.open_cooldown("past", 0.0);
        assert!(groq.cooldown_remaining("past").is_none());
        assert!(!groq.cooldowns.lock().unwrap().contains_key("past"));
        assert!(
            !GroqError::Cooldown {
                model: "m".into(),
                remaining_seconds: 1
            }
            .is_retryable()
        );
    }

    /// 既定値が Python と同じであること。上限の下限は始まりの値。
    #[test]
    fn the_defaults_match_python() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            Env::from_fn(move |k| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == k)
                    .map(|(_, v)| v.to_string())
            })
        };
        let c = GroqConfig::from_env(&env(&[]));
        assert_eq!(c.api_key, None);
        assert_eq!(c.base_url, "https://api.groq.com");
        assert_eq!(
            (c.max_concurrent, c.min_interval, c.max_retries),
            (3, 0.25, 2)
        );
        assert_eq!((c.retry_base_delay, c.retry_max_delay), (2.0, 20.0));
        assert_eq!(c.max_retry_after, 30.0);
        assert_eq!(c.proxy, None, "既定は直に送る");
        let c = GroqConfig::from_env(&env(&[
            ("GROQ_RETRY_BASE_DELAY_SECONDS", "30"),
            ("GROQ_MAX_CONCURRENT_REQUESTS", "0"),
            ("GROQ_API_KEY", " k "),
            ("GROQ_MAX_RETRY_AFTER_SECONDS", "-5"),
            ("GROQ_PROXY", " http://warp:40000 "),
        ]));
        assert_eq!((c.retry_base_delay, c.retry_max_delay), (30.0, 30.0));
        assert_eq!(c.max_retry_after, 0.0, "下限は 0");
        assert_eq!(c.max_concurrent, 1);
        assert_eq!(c.api_key.as_deref(), Some("k"));
        assert_eq!(c.proxy.as_deref(), Some("http://warp:40000"));
        let set = GroqConfig::from_env(&env(&[("GROQ_MAX_RETRY_AFTER_SECONDS", "7.5")]));
        assert_eq!(set.max_retry_after, 7.5);
    }

    fn groq(min_interval: f64) -> Arc<Groq> {
        Arc::new(Groq::new(GroqConfig {
            api_key: None,
            base_url: String::new(),
            max_concurrent: 3,
            min_interval,
            max_retries: 0,
            retry_base_delay: 0.5,
            retry_max_delay: 0.5,
            max_retry_after: 30.0,
            proxy: None,
        }))
    }

    /// 同時に来た呼び出しも、送る間隔の下限だけ空けて通すこと。
    ///
    /// 送ってよくなった時刻そのもので確かめる。偽物のサーバーに届いた時刻で測ると、遅い環境（CI は
    /// 本番の CPU のふりで動かす）では、送り出しが空いていても届く間隔が詰まって見える。
    #[tokio::test]
    async fn calls_are_spaced_by_the_minimum_interval() {
        let groq = groq(0.05);
        let slot = groq.bucket("t");
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..5 {
            let (groq, slot) = (Arc::clone(&groq), Arc::clone(&slot));
            set.spawn(async move { groq.respect_min_interval(&slot).await });
        }
        let mut passed = Vec::new();
        while let Some(at) = set.join_next().await {
            passed.push(at.unwrap());
        }
        passed.sort();
        for pair in passed.windows(2) {
            let gap = pair[1] - pair[0];
            // タイマーの刻み（1 ミリ秒）のぶんだけ余裕を見る。
            assert!(gap >= Duration::from_millis(48), "間隔が詰まった: {gap:?}");
        }
    }

    /// 間隔の下限が 0 なら待たないこと。
    #[tokio::test]
    async fn no_minimum_interval_means_no_waiting() {
        let groq = groq(0.0);
        let slot = groq.bucket("t");
        groq.respect_min_interval(&slot).await;
        groq.respect_min_interval(&slot).await;
        // 待たない経路は、最後に送った時刻にも触らない。
        assert!(slot.last_call.lock().await.is_none());
    }

    /// 枠と間隔は用途ごとに別で、同じ用途では使い回すこと。
    #[test]
    fn buckets_are_per_purpose() {
        let groq = groq(0.25);
        assert!(Arc::ptr_eq(
            &groq.bucket("moderation"),
            &groq.bucket("moderation")
        ));
        assert!(!Arc::ptr_eq(
            &groq.bucket("moderation"),
            &groq.bucket("chat")
        ));
        assert_eq!(groq.bucket("chat").gate.available_permits(), 3);
    }

    /// 乱数は 0 以上 1 未満で、毎回同じではないこと。
    #[test]
    fn the_jitter_is_a_unit_random() {
        let values: Vec<f64> = (0..50).map(|_| unit_random()).collect();
        assert!(values.iter().all(|v| (0.0..1.0).contains(v)));
        assert!(values.windows(2).any(|w| w[0] != w[1]));
    }

    /// 無限大の待ちで落ちないこと（「ずっと」になる）。
    #[test]
    fn infinite_waits_do_not_panic() {
        assert_eq!(seconds(f64::INFINITY), Duration::MAX);
        assert_eq!(seconds(-1.0), Duration::ZERO);
        assert_eq!(seconds(0.25), Duration::from_millis(250));
    }

    fn request(effort: Option<&str>, temperature: Option<f64>) -> JsonChatRequest {
        JsonChatRequest {
            model: "openai/gpt-oss-120b".into(),
            messages: vec![("system".into(), "s".into()), ("user".into(), "u".into())],
            max_completion_tokens: 3000,
            temperature,
            reasoning_effort: effort.map(str::to_string),
        }
    }

    /// JSON を求める本文と逃げ道の本文: 鍵の並びは SDK の順、逃げ道は 3 つ（JSON・推論の形・推論の深さ）を外して
    /// 枠は残す。推論の深さは空なら送らない。
    #[test]
    fn json_bodies_follow_create_json_chat_completion() {
        let preferred = request(Some("low"), Some(0.15)).preferred_body();
        let keys: Vec<&str> = preferred
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "messages",
                "model",
                "max_completion_tokens",
                "reasoning_effort",
                "reasoning_format",
                "response_format",
                "temperature"
            ]
        );
        assert_eq!(preferred["response_format"], json!({"type": "json_object"}));
        assert_eq!(preferred["reasoning_format"], "hidden");
        assert_eq!(
            preferred["messages"][1],
            json!({"role": "user", "content": "u"})
        );
        let base = request(Some("low"), Some(0.15)).base_body();
        let keys: Vec<&str> = base
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            ["messages", "model", "max_completion_tokens", "temperature"]
        );
        let bare = request(Some(""), None).preferred_body();
        assert!(bare.get("reasoning_effort").is_none());
        assert!(bare.get("temperature").is_none());
    }

    /// 答えの取り出し: 空の choices は空の文字、content が無い・null は空、文字でなければ str()。
    /// choices が無い・並びでなければ読めない答え。
    #[test]
    fn completion_text_follows_the_sdk_objects() {
        let answer =
            json!({"choices": [{"message": {"content": "{\"a\":1}"}, "finish_reason": "stop"}]});
        assert_eq!(
            completion_text(&answer).unwrap(),
            ("{\"a\":1}".to_string(), Some("stop".to_string()))
        );
        let empty = json!({"choices": []});
        assert_eq!(completion_text(&empty).unwrap(), (String::new(), None));
        let no_content =
            json!({"choices": [{"message": {"content": null}, "finish_reason": "length"}]});
        assert_eq!(
            completion_text(&no_content).unwrap(),
            (String::new(), Some("length".to_string()))
        );
        let number = json!({"choices": [{"message": {"content": 12}}]});
        assert_eq!(completion_text(&number).unwrap().0, "12");
        assert!(completion_text(&json!({"id": "x"})).is_err());
        assert!(completion_text(&json!({"choices": {"0": 1}})).is_err());
    }
}
