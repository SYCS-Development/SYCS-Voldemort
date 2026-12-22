//! 予測の材料。Python の `webapp/forecast_signals.py` の写し（W3-6。計画の 5.2・5.3）。
//!
//! - 為替（[`fetch_usdjpy_signal`]）: Frankfurter（ECB）の USD/JPY の 45 日ぶん（**今日は UTC**。Python のまま）。
//!   最新と 6 つ前（無ければ最初）の比が週の変化、日の係数＝週の変化÷5、日付つきの日次リターン
//! - ニュース（[`fetch_news_signals`]）: 金属ごとの英語の検索語で Google News の RSS（3 本を同時に）。直近 7 日の記事
//!   （[`NEWS_MAX_AGE_DAYS`]）の先頭 18 件の題＋説明に、決めた語（単語の境目つき）が出た数の差を
//!   `tanh(差 ÷ max(2, 件数×1.4))`。見出しは先頭 8 件
//! - AI の判定（[`fetch_llm_signal`]）と要約（[`fetch_forecast_summaries`]）: Groq に JSON で答えさせる（bucket は
//!   `forecast`。[`JsonChat`]。本番は [`GroqChat`]）。プロンプトの文字は Python と 1 文字も違わない（基準
//!   `forecast_signals` が比べる）。Workers AI の設定があれば、同じ材料で先にそちらへ尋ねる（[`super::workers_ai`]）
//!
//! どれも、取れない・読めないときは例外にせず「無い」形に倒す（予測そのものは為替・ニュース・AI 抜きでも作る）。
//! Python が例外を外へ出すところ（倍精度に入らない整数の `float()`・4300 桁を超える整数）だけは、同じ型の
//! [`Crash`] を返す。
//!
//! 単語の境目（`\b`）と空白（`\s`）と小文字（`str.lower()`）は、Python 3.13 の判定の表（`sycs_core::python_chars`）で
//! 見る（Rust の正規表現の `\w` は Python と含む文字が少し違う）。

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Days, NaiveDate, TimeDelta, Utc};
use indexmap::IndexMap;
use serde_json::Value;
use sycs_core::env::Env;
use sycs_core::groq::{Groq, JsonChatRequest};
use sycs_core::python_chars::{self, Class};
use sycs_core::python_repr::repr_str;
use sycs_web::proxy::python_strip;
use tracing::warn;

use super::models::{daily_trend, daily_volatility, extract_prices};
use super::pyjson::{self, PyJson, py_repr, py_str, safe_float, safe_float_or};
use super::pymath::{py_max, py_round};
use super::utils::{clamp, clip_text};
use crate::dates::iso;
use crate::errors::Crash;
use crate::metals::METALS;

/// Groq の用途（`_GROQ_BUCKET`。ほかの機能と回数の枠を分ける）。
pub const GROQ_BUCKET: &str = "forecast";
/// 為替の API の場所（`USDJPY_TIMESERIES_BASE_URL`）。
pub const USDJPY_TIMESERIES_BASE_URL: &str = "https://api.frankfurter.dev/v1";
/// ニュースの RSS の場所（`GOOGLE_NEWS_RSS_URL`。`{query}` に検索語を入れる）。
pub const GOOGLE_NEWS_RSS_URL: &str =
    "https://news.google.com/rss/search?q={query}&hl=en-US&gl=US&ceid=US:en";
/// 為替の出どころの名前（`_USDJPY_SOURCE_NAME`）。
pub const USDJPY_SOURCE_NAME: &str = "Frankfurter (ECB)";
/// ニュースの出どころの名前。
pub const NEWS_SOURCE_NAME: &str = "Google News RSS";
/// 為替を何日さかのぼって取るか（ECB は平日だけなので、6 営業日前を確実に取れる長さ）。
pub const FX_LOOKBACK_DAYS: u64 = 45;
/// 1 つの検索で読む記事の数（`_fetch_news_for_query` の `limit`）。
pub const NEWS_LIMIT: usize = 18;
/// 何日前までの記事を読むか（検索語の `when:7d` と同じ。予測する 7 日と長さをそろえる）。
pub const NEWS_MAX_AGE_DAYS: i64 = 7;
/// 要約の揺らぎ。
pub const SUMMARY_TEMPERATURE: f64 = 0.3;
/// AI に渡す見出しの数。
pub const HEADLINE_SAMPLE: usize = 8;
/// 予測レンジが「ほぼ横ばい」とみなす 7 日の変化率（%。`FORECAST_FLAT_THRESHOLD_PCT`）。
pub const FORECAST_FLAT_THRESHOLD_PCT: f64 = 0.3;

/// 金属ごとの検索語（並びは Python の dict の順）。
///
/// `when:7d` で直近 7 日に、`intitle:` で題にその金属が出る記事に絞る。`forecast` は、値段の一覧やカードの宣伝の
/// ページを避けるため。Python の頃の検索語は語が多く日付の絞りも無かったので、何か月も前の記事が混ざっていた
/// （2026-12-23 に測ると、30 日より前の記事が金 18 件中 6 件・銀 18 件中 9 件・プラチナ 5 件中 5 件）。
///
/// プラチナだけ題に `stock price` を含む記事を除く。鉱山会社 Platinum Group Metals の株価予想が混ざるため（同じ日に
/// 11 件中 2 件）。会社の名前では除かない（白金族という普通の語でもあり、相場の記事まで落ちる）。
pub const NEWS_QUERY_BY_METAL: [(&str, &str); 3] = [
    ("gold", "intitle:gold price forecast when:7d"),
    ("silver", "intitle:silver price forecast when:7d"),
    (
        "platinum",
        "intitle:platinum price forecast -intitle:\"stock price\" when:7d",
    ),
];

/// 上がる向きの語（`POSITIVE_TOKENS`）。
pub const POSITIVE_TOKENS: [&str; 18] = [
    "surge",
    "rise",
    "rises",
    "up",
    "gain",
    "gains",
    "record high",
    "bullish",
    "safe haven",
    "demand jumps",
    "demand grows",
    "weaker dollar",
    "dollar weakens",
    "rate cut",
    "rate cuts",
    "cuts rates",
    "inflation fears",
    "recession fears",
];

/// 下がる向きの語（`NEGATIVE_TOKENS`）。
pub const NEGATIVE_TOKENS: [&str; 15] = [
    "fall",
    "falls",
    "drop",
    "drops",
    "down",
    "loss",
    "losses",
    "bearish",
    "selloff",
    "strong dollar",
    "dollar strengthens",
    "yields rise",
    "yields rising",
    "rate hike",
    "rate hikes",
];

/// 要約が上がる向きと読める語（`_UP_WORDS`）。
pub const UP_WORDS: [&str; 8] = [
    "値上がり",
    "上昇",
    "上向き",
    "上振れ",
    "高くなる",
    "上がる",
    "強含み",
    "反発",
];

/// 要約が下がる向きと読める語（`_DOWN_WORDS`）。
pub const DOWN_WORDS: [&str; 8] = [
    "値下がり",
    "下落",
    "下向き",
    "下振れ",
    "安くなる",
    "下がる",
    "弱含み",
    "反落",
];

/// AI の判定の system プロンプト（`_llm_prompts`。Python のソースの 1 行ずつ）。
pub const LLM_SYSTEM_PARTS: [&str; 8] = [
    "You are a conservative financial signal analyst for precious metals. ",
    "Use only provided inputs. Return STRICT JSON only, no markdown. ",
    "For each metal (gold, silver, platinum), output sentiment score [-1,1], ",
    "confidence [0,1], and a short rationale. ",
    "Each metal includes recent_forecast_mean_abs_error_pct: your own forecast's ",
    "recent average error rate (null if unavailable). If this value is high, be more ",
    "conservative and lower your confidence; if low and your signal is strong, you may ",
    "raise confidence accordingly.",
];

/// AI の判定の答えの形（`_llm_prompts` の user の後ろ。Python のソースの 1 行ずつ）。
pub const LLM_SCHEMA_PARTS: [&str; 8] = [
    "{",
    "\"global_comment\":\"...\",",
    "\"metals\":{",
    "\"gold\":{\"score\":0.0,\"confidence\":0.0,\"rationale\":\"...\"},",
    "\"silver\":{\"score\":0.0,\"confidence\":0.0,\"rationale\":\"...\"},",
    "\"platinum\":{\"score\":0.0,\"confidence\":0.0,\"rationale\":\"...\"}",
    "}",
    "}",
];

/// 要約の system プロンプト（`_summary_prompts`。Python のソースの 1 行ずつ）。
pub const SUMMARY_SYSTEM_PARTS: [&str; 19] = [
    "You are a friendly Japanese financial writer explaining a precious-metal price ",
    "forecast to everyday retail users with no finance background.\n",
    "The forecast is a RANGE, not a single predicted price. For each metal write ONE ",
    "short paragraph in natural Japanese (roughly 60-100 characters), plain language, ",
    "no jargon and no model names.\n",
    "CRITICAL RULES:\n",
    "1. `conclusion` is the authoritative forecast result. Describe the RANGE ",
    "(`range_low_pct_over_next_7_days` to `range_high_pct_over_next_7_days`, which are ",
    "TOTAL percent changes over the next 7 days, never per-day figures).\n",
    "2. Respect `conclusion.direction`:\n",
    "   up = the whole range is above zero; 値上がり方向と述べてよい。\n",
    "   down = the whole range is below zero; 値下がり方向と述べてよい。\n",
    "   flat = the range is tight around zero; 横ばいと述べる。\n",
    "   unclear = the range straddles zero; 上がるとも下がるとも断定してはいけない。",
    "「上下どちらもあり得ます」のように幅で表現する。\n",
    "3. `supporting_notes` are internal model details and may point the opposite way ",
    "from `conclusion`. They must NOT override it. Use them only for brief background.\n",
    "4. Never quote per-day numbers from `supporting_notes`. Mentioning no number is fine.\n",
    "Return STRICT JSON only, no markdown.",
];

/// 要約の答えの形（`_summary_prompts` の user の後ろ）。
pub const SUMMARY_SCHEMA: &str =
    "{\"summaries\":{\"gold\":\"...\",\"silver\":\"...\",\"platinum\":\"...\"}}\n";
/// 要約の user プロンプトの終わり。
pub const SUMMARY_TAIL: &str = "Omit keys for metals not present in the input.";

/// Chrome の送り手の名前（`_gather_signals` の aiohttp の見出し。為替とニュースに送る）。
pub const BROWSER_USER_AGENT: &str = concat!(
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) ",
    "AppleWebKit/537.36 (KHTML, like Gecko) ",
    "Chrome/124.0.0.0 Safari/537.36"
);

/// 材料の設定。環境変数の名前・既定・範囲は Python（`webapp/forecast_signals.py`）と同じ。行き先（為替・ニュース）は
/// Python では定数なので、環境変数では変えない（テストは偽物に向けて作る）。
#[derive(Clone, Debug, PartialEq)]
pub struct SignalsConfig {
    /// `FORECAST_LLM_ENABLED`（既定 真）。
    pub llm_enabled: bool,
    /// `FORECAST_LLM_MODEL`（既定 `openai/gpt-oss-120b`。前後の空白を落とし、空なら既定）。
    pub llm_model: String,
    /// `FORECAST_LLM_TIMEOUT_SECONDS`（既定 20・下限 8）。
    pub llm_timeout_seconds: i64,
    /// `FORECAST_SUMMARY_ENABLED`（既定 真）。
    pub summary_enabled: bool,
    /// `FORECAST_SUMMARY_TIMEOUT_SECONDS`（既定 20・下限 8）。
    pub summary_timeout_seconds: i64,
    /// `FORECAST_LLM_MAX_COMPLETION_TOKENS`（既定 3000・下限 512）。
    pub llm_max_completion_tokens: i64,
    /// `FORECAST_SUMMARY_MAX_COMPLETION_TOKENS`（既定 3000・下限 512）。
    pub summary_max_completion_tokens: i64,
    /// `FORECAST_LLM_REASONING_EFFORT`（未設定なら `low`。設定してあれば前後の空白を落とした値。空なら送らない）。
    pub reasoning_effort: String,
    /// 為替の API の場所（`USDJPY_TIMESERIES_BASE_URL`）。
    pub fx_base_url: String,
    /// ニュースの RSS の場所（`GOOGLE_NEWS_RSS_URL`）。
    pub news_url_template: String,
}

impl SignalsConfig {
    /// 環境変数の引き方から読む（`FORECAST_LLM_REASONING_EFFORT` は、Python の `os.getenv(…, "low")` と同じく空と未設定を
    /// 区別する）。
    pub fn from_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String> + Clone + Send + Sync + 'static,
    {
        let env = Env::from_fn(lookup.clone());
        let reasoning_effort = lookup("FORECAST_LLM_REASONING_EFFORT")
            .map_or_else(|| "low".to_string(), |raw| python_strip(&raw).to_string());
        Self {
            llm_enabled: env.boolean("FORECAST_LLM_ENABLED", true),
            llm_model: env.string("FORECAST_LLM_MODEL", "openai/gpt-oss-120b"),
            llm_timeout_seconds: env.int("FORECAST_LLM_TIMEOUT_SECONDS", 20, Some(8), None),
            summary_enabled: env.boolean("FORECAST_SUMMARY_ENABLED", true),
            summary_timeout_seconds: env.int("FORECAST_SUMMARY_TIMEOUT_SECONDS", 20, Some(8), None),
            llm_max_completion_tokens: env.int(
                "FORECAST_LLM_MAX_COMPLETION_TOKENS",
                3000,
                Some(512),
                None,
            ),
            summary_max_completion_tokens: env.int(
                "FORECAST_SUMMARY_MAX_COMPLETION_TOKENS",
                3000,
                Some(512),
                None,
            ),
            reasoning_effort,
            fx_base_url: USDJPY_TIMESERIES_BASE_URL.to_string(),
            news_url_template: GOOGLE_NEWS_RSS_URL.to_string(),
        }
    }

    /// このプロセスの環境変数から読む。
    pub fn from_process() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// `FORECAST_LLM_REASONING_EFFORT or None`。
    fn effort(&self) -> Option<String> {
        (!self.reasoning_effort.is_empty()).then(|| self.reasoning_effort.clone())
    }
}

/// 為替の材料（`fetch_usdjpy_signal` が返す辞書）。
#[derive(Clone, Debug, PartialEq)]
pub struct FxSignal {
    /// 取れたか。
    pub available: bool,
    /// 出どころの名前。
    pub source: String,
    /// 最新の値（round 4。取れなければ `None`）。
    pub latest: Option<f64>,
    /// 週の変化 %（round 3）。
    pub weekly_change_pct: f64,
    /// 日の係数（週の変化 ÷ 5。丸めない）。
    pub daily_factor: f64,
    /// 日次リターン（後ろの 240 本）。
    pub daily_returns: Vec<f64>,
    /// 日付 → 日次リターン。
    pub daily_returns_by_date: IndexMap<String, f64>,
}

impl FxSignal {
    /// 取れなかったときの形（`_empty_usdjpy_signal`）。
    pub fn empty() -> Self {
        Self {
            available: false,
            source: USDJPY_SOURCE_NAME.to_string(),
            latest: None,
            weekly_change_pct: 0.0,
            daily_factor: 0.0,
            daily_returns: Vec::new(),
            daily_returns_by_date: IndexMap::new(),
        }
    }

    /// Python の辞書（鍵の並びは Python の return のとおり）。
    pub fn to_py(&self) -> PyJson {
        PyJson::dict(vec![
            ("available", PyJson::Bool(self.available)),
            ("source", PyJson::text(self.source.clone())),
            ("latest", PyJson::optional_float(self.latest)),
            ("weekly_change_pct", PyJson::Float(self.weekly_change_pct)),
            ("daily_factor", PyJson::Float(self.daily_factor)),
            (
                "daily_returns",
                PyJson::List(
                    self.daily_returns
                        .iter()
                        .map(|v| PyJson::Float(*v))
                        .collect(),
                ),
            ),
            (
                "daily_returns_by_date",
                float_dict(&self.daily_returns_by_date),
            ),
        ])
    }
}

/// ニュースの材料（`fetch_news_signals` が返す辞書）。
#[derive(Clone, Debug, PartialEq)]
pub struct NewsSignal {
    /// どれかの金属で記事が 1 件以上あったか。
    pub available: bool,
    /// 出どころの名前。
    pub source: String,
    /// 金属 → 感情（round 4）。
    pub sentiment: IndexMap<String, f64>,
    /// 金属 → 記事の数。
    pub article_counts: IndexMap<String, i64>,
    /// 金属 → 見出し（先頭 8 件）。
    pub sample_headlines: IndexMap<String, Vec<String>>,
}

impl NewsSignal {
    /// 記事が 1 件も無いときの形。
    pub fn empty() -> Self {
        Self {
            available: false,
            source: NEWS_SOURCE_NAME.to_string(),
            sentiment: IndexMap::new(),
            article_counts: IndexMap::new(),
            sample_headlines: IndexMap::new(),
        }
    }

    /// Python の辞書。
    pub fn to_py(&self) -> PyJson {
        PyJson::dict(vec![
            ("available", PyJson::Bool(self.available)),
            ("source", PyJson::text(self.source.clone())),
            ("sentiment", float_dict(&self.sentiment)),
            (
                "article_counts",
                PyJson::Dict(
                    self.article_counts
                        .iter()
                        .map(|(key, count)| (key.clone(), PyJson::Int(*count)))
                        .collect(),
                ),
            ),
            ("sample_headlines", headlines_dict(&self.sample_headlines)),
        ])
    }
}

/// AI の判定（`fetch_llm_signal` が返す辞書）。
#[derive(Clone, Debug, PartialEq)]
pub struct LlmSignal {
    /// 使えたか。
    pub available: bool,
    /// 出どころの名前（`Groq`・`Workers AI`）。
    pub source: String,
    /// モデルの名前。
    pub model: String,
    /// 金属 → スコア（-1〜1、round 4）。
    pub scores: IndexMap<String, f64>,
    /// 金属 → 確信度（0〜1、round 4）。
    pub confidences: IndexMap<String, f64>,
    /// 金属 → 理由（140 字）。
    pub rationales: IndexMap<String, String>,
    /// 全体の所見（180 字。使えなかったときは理由）。
    pub global_comment: String,
}

impl LlmSignal {
    /// 使えなかったときの形（`_empty_llm_signal`。金属は 3 つとも 0 で埋める）。
    pub fn empty(model: &str, comment: &str) -> Self {
        let zeros = || {
            METALS
                .iter()
                .map(|metal| (metal.key.to_string(), 0.0))
                .collect::<IndexMap<_, _>>()
        };
        Self {
            available: false,
            source: "Groq".to_string(),
            model: model.to_string(),
            scores: zeros(),
            confidences: zeros(),
            rationales: METALS
                .iter()
                .map(|metal| (metal.key.to_string(), String::new()))
                .collect(),
            global_comment: comment.to_string(),
        }
    }

    /// Python の辞書。
    pub fn to_py(&self) -> PyJson {
        PyJson::dict(vec![
            ("available", PyJson::Bool(self.available)),
            ("source", PyJson::text(self.source.clone())),
            ("model", PyJson::text(self.model.clone())),
            ("scores", float_dict(&self.scores)),
            ("confidences", float_dict(&self.confidences)),
            (
                "rationales",
                PyJson::Dict(
                    self.rationales
                        .iter()
                        .map(|(key, text)| (key.clone(), PyJson::text(text.clone())))
                        .collect(),
                ),
            ),
            ("global_comment", PyJson::text(self.global_comment.clone())),
        ])
    }
}

/// 金属 → 小数の辞書。
pub fn float_dict(values: &IndexMap<String, f64>) -> PyJson {
    PyJson::Dict(
        values
            .iter()
            .map(|(key, value)| (key.clone(), PyJson::Float(*value)))
            .collect(),
    )
}

/// 金属 → 見出しの並びの辞書。
fn headlines_dict(values: &IndexMap<String, Vec<String>>) -> PyJson {
    PyJson::Dict(
        values
            .iter()
            .map(|(key, titles)| {
                let titles = titles.iter().map(|t| PyJson::text(t.clone())).collect();
                (key.clone(), PyJson::List(titles))
            })
            .collect(),
    )
}

/// 金属 → 値段の履歴（`load_history` の辞書の並び。`date`・`price_per_gram`・`delta_from_previous`）。
pub type HistoryByMetal = IndexMap<String, Vec<Value>>;

/// 取りに行った失敗（ステータスか、それ以外の理由）。
enum FetchError {
    Status(u16),
    Other(String),
}

/// GET して、200 なら（Content-Type, 本文）。応答の前に接続が切れたら、1 回だけ送り直す（Bot の RSS と同じ。aiohttp の
/// 振る舞いの写し）。
async fn fetch(http: &reqwest::Client, url: &str) -> Result<(Option<String>, Vec<u8>), FetchError> {
    let mut sent = http.get(url).send().await;
    let dropped = |e: &reqwest::Error| !e.is_timeout() && (e.is_connect() || e.is_request());
    if sent.as_ref().is_err_and(dropped) {
        sent = http.get(url).send().await;
    }
    let response = sent.map_err(|e| FetchError::Other(e.to_string()))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(FetchError::Status(status));
    }
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body = response
        .bytes()
        .await
        .map_err(|e| FetchError::Other(e.to_string()))?;
    Ok((content_type, body.to_vec()))
}

/// aiohttp の `response.json(content_type=None)` の文字にする手順（`charset` があればその文字コード、無い・知らない
/// 文字コードなら UTF-8）。ここで読むのは UTF-8・US-ASCII・ISO-8859-1 だけ（ほかの名前は UTF-8 として読む。Python は
/// その文字コードで読む。為替の API は UTF-8 を返す）。
pub fn decode_text(body: &[u8], content_type: Option<&str>) -> Option<String> {
    let charset = content_type.and_then(|value| {
        value.split(';').skip(1).find_map(|param| {
            let (name, raw) = param.split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case("charset")
                .then(|| raw.trim().trim_matches('"').to_ascii_lowercase())
        })
    });
    match charset.as_deref() {
        Some("us-ascii" | "ascii") => body
            .is_ascii()
            .then(|| String::from_utf8(body.to_vec()).ok())
            .flatten(),
        Some("iso-8859-1" | "latin-1" | "latin1") => {
            Some(body.iter().map(|b| char::from(*b)).collect())
        }
        _ => String::from_utf8(body.to_vec()).ok(),
    }
}

/// `fetch_usdjpy_signal(session)`。`today_utc` は UTC の今日（Python の `datetime.now(timezone.utc).date()`）。
///
/// 取れない・読めない・形が違うときは [`FxSignal::empty`]（警告のログ）。
pub async fn fetch_usdjpy_signal(
    http: &reqwest::Client,
    base_url: &str,
    today_utc: NaiveDate,
) -> Result<FxSignal, Crash> {
    let start = today_utc
        .checked_sub_days(Days::new(FX_LOOKBACK_DAYS))
        .unwrap_or(today_utc);
    let url = format!(
        "{base_url}/{}..{}?from=USD&to=JPY",
        iso(start),
        iso(today_utc)
    );
    let loaded = match fetch(http, &url).await {
        Ok((content_type, body)) => match decode_text(&body, content_type.as_deref()) {
            Some(text) => pyjson::loads(&text).map_err(|e| e.to_string()),
            None => Err("応答の文字コードが読めない".to_string()),
        },
        Err(FetchError::Status(status)) => Err(format!("status={status}")),
        Err(FetchError::Other(reason)) => Err(reason),
    };
    match loaded {
        Ok(payload) => fx_from_payload(&payload),
        Err(reason) => {
            warn!("USD/JPYデータを取れなかった（為替の材料なしで予測する）: {reason}");
            Ok(FxSignal::empty())
        }
    }
}

/// 為替の API の答え（`json.loads` したもの）から材料を作る（`fetch_usdjpy_signal` の後半）。
pub fn fx_from_payload(payload: &PyJson) -> Result<FxSignal, Crash> {
    let rates = match payload.get("rates") {
        Some(PyJson::Dict(pairs)) if !pairs.is_empty() => pairs,
        _ => {
            warn!(
                "USD/JPYデータのレスポンス形式が想定外（為替の材料なしで予測する）: {}",
                py_repr(payload)
            );
            return Ok(FxSignal::empty());
        }
    };
    // sorted(rates.keys())（文字の順。UTF-8 のバイトの順は Python の符号位置の順と同じ）。
    let mut entries: Vec<&(String, PyJson)> = rates.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut dated: Vec<(String, f64)> = Vec::new();
    for (date, entry) in entries {
        let close = match entry {
            PyJson::Dict(_) => safe_float(entry.get("JPY"))?,
            _ => None,
        };
        if let Some(close) = close
            && close > 0.0
        {
            dated.push((date.clone(), close));
        }
    }
    if dated.len() < 2 {
        return Ok(FxSignal::empty());
    }
    let latest = dated[dated.len() - 1].1;
    let anchor = if dated.len() >= 6 {
        dated[dated.len() - 6].1
    } else {
        dated[0].1
    };
    let weekly_change = if anchor > 0.0 {
        (latest - anchor) / anchor
    } else {
        0.0
    };
    let mut daily_returns = Vec::new();
    let mut by_date = IndexMap::new();
    for pair in dated.windows(2) {
        let previous = pair[0].1;
        let (date, current) = (&pair[1].0, pair[1].1);
        if previous <= 0.0 {
            continue;
        }
        let value = (current - previous) / previous;
        daily_returns.push(value);
        by_date.insert(date.clone(), value);
    }
    let tail = daily_returns[daily_returns.len().saturating_sub(240)..].to_vec();
    Ok(FxSignal {
        available: true,
        source: USDJPY_SOURCE_NAME.to_string(),
        latest: Some(py_round(latest, 4)),
        weekly_change_pct: py_round(weekly_change * 100.0, 3),
        daily_factor: weekly_change / 5.0,
        daily_returns: tail,
        daily_returns_by_date: by_date,
    })
}

/// その語が、単語の境目つきで文の中にあるか（`_compile_token_pattern` の `\bw1\s+w2\b` の `search`）。
///
/// 語はどれも英字で始まり英字で終わるので、境目は「前が語の文字でない」「後ろが語の文字でない」で決まる。`\s+` は
/// 空白を全部読んでから次の語を比べる（語は空白で始まらないので、戻って読み直す道は無い）。
fn has_token(text: &[char], words: &[Vec<char>]) -> bool {
    let is_word = |c: char| python_chars::is(Class::Word, c);
    let is_space = |c: char| python_chars::is(Class::Space, c);
    'start: for start in 0..text.len() {
        if start > 0 && is_word(text[start - 1]) {
            continue;
        }
        let mut pos = start;
        for (index, word) in words.iter().enumerate() {
            if index > 0 {
                let spaces = pos;
                while pos < text.len() && is_space(text[pos]) {
                    pos += 1;
                }
                if pos == spaces {
                    continue 'start;
                }
            }
            let end = pos + word.len();
            if end > text.len() || text[pos..end] != word[..] {
                continue 'start;
            }
            pos = end;
        }
        if pos < text.len() && is_word(text[pos]) {
            continue;
        }
        return true;
    }
    false
}

/// 語を空白で分けたもの（`token.split()`）。
fn words_of(token: &str) -> Vec<Vec<char>> {
    token
        .split_whitespace()
        .map(|word| word.chars().collect())
        .collect()
}

/// 文の中にある語の数（同じ語は何回出ても 1）。
fn matching(text: &[char], tokens: &[&str]) -> i64 {
    tokens
        .iter()
        .filter(|token| has_token(text, &words_of(token)))
        .count() as i64
}

/// `_news_score(text)`（小文字にして、上がる語の数 − 下がる語の数）。
pub fn news_score(text: &str) -> i64 {
    let lowered: Vec<char> = python_chars::lower(text).chars().collect();
    matching(&lowered, &POSITIVE_TOKENS) - matching(&lowered, &NEGATIVE_TOKENS)
}

/// XML の文字コードに合わせて文字にする（expat がそのまま読む UTF-8・US-ASCII・ISO-8859-1・UTF-16。Bot の
/// `news::decode_xml` と同じ）。読めない文字コードなら `None`。
fn decode_xml(raw: &[u8]) -> Option<String> {
    let utf16 = |bytes: &[u8], big: bool| {
        let (pairs, rest) = bytes.as_chunks::<2>();
        let units: Vec<u16> = pairs
            .iter()
            .map(|p| {
                if big {
                    u16::from_be_bytes(*p)
                } else {
                    u16::from_le_bytes(*p)
                }
            })
            .collect();
        rest.is_empty()
            .then(|| String::from_utf16(&units).ok())
            .flatten()
    };
    match raw {
        [0xEF, 0xBB, 0xBF, rest @ ..] => return String::from_utf8(rest.to_vec()).ok(),
        [0xFF, 0xFE, rest @ ..] => return utf16(rest, false),
        [0xFE, 0xFF, rest @ ..] => return utf16(rest, true),
        [b'<', 0, ..] => return utf16(raw, false),
        [0, b'<', ..] => return utf16(raw, true),
        _ => {}
    }
    let head = String::from_utf8_lossy(&raw[..raw.len().min(200)]).to_ascii_lowercase();
    let declared = head
        .strip_prefix("<?xml")
        .and_then(|rest| rest.split("?>").next())
        .and_then(|decl| decl.split_once("encoding"))
        .and_then(|(_, rest)| {
            let rest = rest.trim_start().strip_prefix('=')?.trim_start();
            let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
            rest[1..].split(quote).next().map(str::to_string)
        });
    match declared.as_deref() {
        None | Some("utf-8") => String::from_utf8(raw.to_vec()).ok(),
        Some("us-ascii") => raw
            .is_ascii()
            .then(|| String::from_utf8(raw.to_vec()).ok())
            .flatten(),
        Some("iso-8859-1") => Some(raw.iter().map(|b| char::from(*b)).collect()),
        Some(_) => None,
    }
}

/// 名前空間の無い、その名前の要素か（ElementTree の `find("title")` は、名前空間つきの要素には当たらない）。
fn is_named(node: &roxmltree::Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().namespace().is_none() && node.tag_name().name() == name
}

/// `elem.findtext(name) or ""`（その名前の最初の子要素の、最初の子要素より前の文字。コメントは飛ばす）。
fn find_text(node: roxmltree::Node<'_, '_>, name: &str) -> String {
    let Some(child) = node.children().find(|n| is_named(n, name)) else {
        return String::new();
    };
    let mut text = String::new();
    for part in child.children() {
        if part.is_element() {
            break;
        }
        if part.is_text() {
            text.push_str(part.text().unwrap_or(""));
        }
    }
    text
}

/// [`NEWS_MAX_AGE_DAYS`] 日以内の記事か（`pubDate` を見る）。検索語の `when:7d` が効かなくなっても、古い記事を材料に
/// しないための確かめ。日付が無い・読めない記事は、検索の絞りに任せて残す。
fn is_recent(item: roxmltree::Node<'_, '_>, now: DateTime<Utc>) -> bool {
    DateTime::parse_from_rfc2822(find_text(item, "pubDate").trim())
        .ok()
        .is_none_or(|at| now.signed_duration_since(at) <= TimeDelta::days(NEWS_MAX_AGE_DAYS))
}

/// RSS の本文から（見出し, 感情）を作る（`_fetch_news_for_query` の後半）。読めない XML は `Err`（理由）。
///
/// `root.findall("./channel/item")[:limit]`（根のすぐ下の channel の、すぐ下の item。channel が 2 つあれば両方を
/// 並びの順に）。古い記事（`is_recent`）は limit に入れず、題が空の記事は数えない。
pub fn read_news(
    body: &[u8],
    limit: usize,
    now: DateTime<Utc>,
) -> Result<(Vec<String>, f64), String> {
    let text = decode_xml(body).ok_or_else(|| "読めない文字コード".to_string())?;
    let doc = roxmltree::Document::parse(&text).map_err(|e| e.to_string())?;
    let root = doc.root_element();
    let items = root
        .children()
        .filter(|node| is_named(node, "channel"))
        .flat_map(|channel| channel.children().filter(|node| is_named(node, "item")))
        .filter(|item| is_recent(*item, now))
        .take(limit);
    let mut titles = Vec::new();
    let mut raw_score = 0i64;
    for item in items {
        let title = find_text(item, "title");
        let title = python_strip(&title);
        let description = find_text(item, "description");
        let description = python_strip(&description);
        if title.is_empty() {
            continue;
        }
        titles.push(title.to_string());
        raw_score += news_score(&format!("{title} {description}"));
    }
    if titles.is_empty() {
        return Ok((Vec::new(), 0.0));
    }
    let scale = py_max(2.0, titles.len() as f64 * 1.4);
    Ok((titles, (raw_score as f64 / scale).tanh()))
}

/// Python の `quote_plus(text)`（英数字と `_.-~` 以外を `%XX` に、空白は `+`）。
pub fn quote_plus(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(char::from(byte));
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// `_fetch_news_for_query(session, query)`（取れない・読めないときは空と 0。警告のログ）。
pub async fn fetch_news_for_query(
    http: &reqwest::Client,
    template: &str,
    query: &str,
    now: DateTime<Utc>,
) -> (Vec<String>, f64) {
    let url = template.replace("{query}", &quote_plus(query));
    let body = match fetch(http, &url).await {
        Ok((_, body)) => body,
        Err(FetchError::Status(status)) => {
            warn!(
                "ニュースRSSを取れなかった（この検索語は記事なしで進める） query={query} err=status={status} url={url}"
            );
            return (Vec::new(), 0.0);
        }
        Err(FetchError::Other(reason)) => {
            warn!(
                "ニュースRSSを取れなかった（この検索語は記事なしで進める） query={query} err={reason}"
            );
            return (Vec::new(), 0.0);
        }
    };
    match read_news(&body, NEWS_LIMIT, now) {
        Ok(found) => found,
        Err(reason) => {
            let head = String::from_utf8_lossy(&body[..body.len().min(300)]).into_owned();
            warn!(
                "ニュースRSSを読めなかった（この検索語は記事なしで進める） query={query} err={reason} body_head={head:?}"
            );
            (Vec::new(), 0.0)
        }
    }
}

/// `fetch_news_signals(session)`（3 つの金属を同時に取る。1 つの失敗はほかに響かない）。
pub async fn fetch_news_signals(
    http: &reqwest::Client,
    template: &str,
    now: DateTime<Utc>,
) -> NewsSignal {
    let [gold, silver, platinum] = NEWS_QUERY_BY_METAL;
    let (first, second, third) = tokio::join!(
        fetch_news_for_query(http, template, gold.1, now),
        fetch_news_for_query(http, template, silver.1, now),
        fetch_news_for_query(http, template, platinum.1, now),
    );
    let mut signal = NewsSignal::empty();
    for ((metal, _), (titles, score)) in NEWS_QUERY_BY_METAL.iter().zip([first, second, third]) {
        signal
            .sentiment
            .insert(metal.to_string(), py_round(score, 4));
        signal
            .article_counts
            .insert(metal.to_string(), titles.len() as i64);
        let sample = titles.into_iter().take(HEADLINE_SAMPLE).collect();
        signal.sample_headlines.insert(metal.to_string(), sample);
    }
    signal.available = signal.article_counts.values().any(|count| *count > 0);
    signal
}

/// Groq への 1 回の呼び出し（Python の `create_json_chat_completion(_get_groq_client(timeout), bucket=…, …)`）。
#[derive(Clone, Debug, PartialEq)]
pub struct ChatCall {
    /// 用途。
    pub bucket: &'static str,
    /// `_get_groq_client(timeout)` に渡した秒数。
    pub timeout_seconds: f64,
    /// 本文の中身。
    pub request: JsonChatRequest,
}

/// Groq の答え（`(content, finish_reason)`）か、失敗の文。
pub type ChatFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(String, Option<String>), String>> + Send + 'a>>;

/// JSON の答えを求める口（本番は [`GroqChat`]。テストは呼び出しを控える偽物）。
pub trait JsonChat: Send + Sync {
    /// `GROQ_API_KEY` があるか。
    fn has_key(&self) -> bool;

    /// 呼ぶ。
    fn complete(&self, call: ChatCall) -> ChatFuture<'_>;
}

/// 本番の口（共有の土台の Groq）。
///
/// 1 回の送信の上限は、**最初に呼ばれたときの秒数**のまま使う（Python は用途ごとにクライアントを 1 つだけ作って使い
/// 回すので、2 回目の `_get_groq_client(timeout)` の秒数は効かない）。
pub struct GroqChat {
    groq: Arc<Groq>,
    timeout: OnceLock<f64>,
}

impl GroqChat {
    /// 作る。
    pub fn new(groq: Arc<Groq>) -> Self {
        Self {
            groq,
            timeout: OnceLock::new(),
        }
    }
}

impl std::fmt::Debug for GroqChat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroqChat")
            .field("timeout", &self.timeout.get())
            .finish_non_exhaustive()
    }
}

impl JsonChat for GroqChat {
    fn has_key(&self) -> bool {
        self.groq.has_key()
    }

    fn complete(&self, call: ChatCall) -> ChatFuture<'_> {
        let seconds = *self.timeout.get_or_init(|| call.timeout_seconds);
        Box::pin(async move {
            let timeout = Duration::try_from_secs_f64(seconds).unwrap_or(Duration::from_secs(20));
            self.groq
                .json_chat_completion(call.bucket, timeout, &call.request)
                .await
                .map_err(|e| e.to_string())
        })
    }
}

/// `_llm_metal_input(metal_key, …)`（1 金属ぶんの AI への入力）。
fn llm_metal_input(
    metal_key: &str,
    history: &HistoryByMetal,
    news: &NewsSignal,
    recent_accuracy: &IndexMap<String, f64>,
) -> Result<PyJson, Crash> {
    let items: &[Value] = history.get(metal_key).map_or(&[][..], Vec::as_slice);
    let prices = extract_prices(items)?;
    let (latest, trend, volatility) = match prices.last() {
        Some(last) => (
            PyJson::Float(py_round(*last, 2)),
            py_round(daily_trend(&prices, 14)? * 100.0, 4),
            py_round(daily_volatility(&prices, 14)? * 100.0, 4),
        ),
        None => (PyJson::None, 0.0, 0.0),
    };
    let headlines: Vec<PyJson> = news
        .sample_headlines
        .get(metal_key)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .take(HEADLINE_SAMPLE)
        .map(|title| PyJson::text(clip_text(title, 140)))
        .collect();
    let recent = recent_accuracy
        .get(metal_key)
        .map(|error| py_round(*error, 3));
    Ok(PyJson::dict(vec![
        ("latest_price_per_gram", latest),
        ("trend_14d_pct_per_day", PyJson::Float(trend)),
        ("volatility_14d_pct", PyJson::Float(volatility)),
        (
            "news_sentiment",
            PyJson::Float(news.sentiment.get(metal_key).copied().unwrap_or(0.0)),
        ),
        (
            "news_article_count",
            PyJson::Int(news.article_counts.get(metal_key).copied().unwrap_or(0)),
        ),
        ("headlines", PyJson::List(headlines)),
        (
            "recent_forecast_mean_abs_error_pct",
            PyJson::optional_float(recent),
        ),
    ]))
}

/// AI に渡す材料（為替と、金属ごとの値段・ニュース・直近の誤差）。
pub fn llm_inputs(
    history: &HistoryByMetal,
    fx: &FxSignal,
    news: &NewsSignal,
    recent_accuracy: &IndexMap<String, f64>,
) -> Result<PyJson, Crash> {
    let mut metals = Vec::new();
    for metal in METALS {
        metals.push((
            metal.key,
            llm_metal_input(metal.key, history, news, recent_accuracy)?,
        ));
    }
    Ok(PyJson::dict(vec![
        (
            "fx",
            PyJson::dict(vec![
                (
                    "usd_jpy_weekly_change_pct",
                    PyJson::Float(fx.weekly_change_pct),
                ),
                ("usd_jpy_latest", PyJson::optional_float(fx.latest)),
                ("available", PyJson::Bool(fx.available)),
            ]),
        ),
        ("metals", PyJson::dict(metals)),
    ]))
}

/// `_llm_prompts(user_payload)`（system と user）。
pub fn llm_prompts(user_payload: &PyJson) -> (String, String) {
    let user = format!(
        "Inputs JSON:\n{}\nReturn JSON schema:\n{}",
        pyjson::dumps(user_payload),
        LLM_SCHEMA_PARTS.concat()
    );
    (LLM_SYSTEM_PARTS.concat(), user)
}

/// `_llm_scores(parsed)`（金属は必ず 3 つとも。スコアは [-1,1]、確信度は [0,1] に丸めて round 4）。
pub fn llm_scores(parsed: &PyJson, model: &str) -> Result<LlmSignal, Crash> {
    let metals = parsed
        .get("metals")
        .filter(|value| matches!(value, PyJson::Dict(_)));
    let mut signal = LlmSignal::empty(model, "");
    signal.available = true;
    for metal in METALS {
        let item = metals
            .and_then(|map| map.get(metal.key))
            .filter(|value| matches!(value, PyJson::Dict(_)));
        let field = |name: &str| item.and_then(|item| item.get(name));
        let raw_score = safe_float_or(field("score"), 0.0)?;
        let raw_confidence = safe_float_or(field("confidence"), 0.0)?;
        let rationale = field("rationale").map_or_else(String::new, py_str);
        let key = metal.key.to_string();
        signal
            .scores
            .insert(key.clone(), py_round(clamp(raw_score, -1.0, 1.0), 4));
        signal
            .confidences
            .insert(key.clone(), py_round(clamp(raw_confidence, 0.0, 1.0), 4));
        signal
            .rationales
            .insert(key, clip_text(python_strip(&rationale), 140));
    }
    let comment = parsed
        .get("global_comment")
        .map_or_else(String::new, py_str);
    signal.global_comment = clip_text(python_strip(&comment), 180);
    Ok(signal)
}

/// 答えの先頭（ログ用。`content[:n]` の repr）。
fn head_repr(text: &str, chars: usize) -> String {
    repr_str(&text.chars().take(chars).collect::<String>())
}

/// `fetch_llm_signal(...)`（AI に価格・為替・ニュースを渡し、金属ごとのスコアと確信度を得る）。
///
/// 無効・鍵が無い・呼び出しの失敗・読めない答えのどれでも、例外にせず [`LlmSignal::empty`]（`global_comment` に理由）。
pub async fn fetch_llm_signal(
    chat: &dyn JsonChat,
    config: &SignalsConfig,
    history: &HistoryByMetal,
    fx: &FxSignal,
    news: &NewsSignal,
    recent_accuracy: &IndexMap<String, f64>,
) -> Result<LlmSignal, Crash> {
    if !config.llm_enabled {
        return Ok(LlmSignal::empty(
            &config.llm_model,
            "FORECAST_LLM_ENABLED=false",
        ));
    }
    if !chat.has_key() {
        return Ok(LlmSignal::empty(
            &config.llm_model,
            "GROQ_API_KEY not configured",
        ));
    }
    let (system, user) = llm_prompts(&llm_inputs(history, fx, news, recent_accuracy)?);
    let call = ChatCall {
        bucket: GROQ_BUCKET,
        timeout_seconds: config.llm_timeout_seconds as f64,
        request: JsonChatRequest {
            model: config.llm_model.clone(),
            messages: vec![("system".into(), system), ("user".into(), user)],
            max_completion_tokens: config.llm_max_completion_tokens,
            temperature: Some(0.15),
            reasoning_effort: config.effort(),
        },
    };
    let (content, finish_reason) = match chat.complete(call).await {
        Ok(answer) => answer,
        Err(reason) => {
            warn!("LLM予測判定を取れなかった（LLM の材料なしで予測する）: {reason}");
            return Ok(LlmSignal::empty(&config.llm_model, "LLM call failed"));
        }
    };
    match pyjson::extract_first_json_object(&content)? {
        Some(parsed) if parsed.truthy() => llm_scores(&parsed, &config.llm_model),
        _ => {
            warn!(
                "LLM予測判定をJSONとして読めなかった（LLM の材料なしで予測する）。finish_reason={} content_len={} content_head={}",
                finish_reason.as_deref().unwrap_or("None"),
                content.chars().count(),
                head_repr(&content, 200)
            );
            Ok(LlmSignal::empty(
                &config.llm_model,
                "LLM response not parseable",
            ))
        }
    }
}

/// `_range_direction(lower_pct, upper_pct)`（レンジ全体が 0.3% より上なら up、下なら down、両端が ±0.3% の内なら
/// flat、ほかは unclear）。
pub fn range_direction(lower_pct: f64, upper_pct: f64) -> &'static str {
    if lower_pct > FORECAST_FLAT_THRESHOLD_PCT {
        return "up";
    }
    if upper_pct < -FORECAST_FLAT_THRESHOLD_PCT {
        return "down";
    }
    if lower_pct.abs() <= FORECAST_FLAT_THRESHOLD_PCT
        && upper_pct.abs() <= FORECAST_FLAT_THRESHOLD_PCT
    {
        return "flat";
    }
    "unclear"
}

/// `_contradicts_direction(summary, direction)`（逆の語だけを含む文、unclear なのに片側を言い切る文を弾く。両方の語を
/// 含む文は弾かない）。
pub fn contradicts_direction(summary: &str, direction: &str) -> bool {
    let has_up = UP_WORDS.iter().any(|word| summary.contains(word));
    let has_down = DOWN_WORDS.iter().any(|word| summary.contains(word));
    if has_up && has_down {
        return false;
    }
    match direction {
        "up" => has_down,
        "down" => has_up,
        "unclear" => has_up || has_down,
        _ => false,
    }
}

/// `for d in (item.get("drivers") or [])`（並び・文字〔1 文字ずつ〕・辞書〔鍵〕を回す。ほかは `TypeError`）。
fn iterate(value: &PyJson) -> Result<Vec<PyJson>, Crash> {
    Ok(match value {
        PyJson::List(items) => items.clone(),
        PyJson::Str(text) => text.chars().map(|c| PyJson::text(c.to_string())).collect(),
        PyJson::Dict(pairs) => pairs
            .iter()
            .map(|(key, _)| PyJson::text(key.clone()))
            .collect(),
        other => {
            return Err(Crash::new(
                "TypeError",
                format!("'{}' object is not iterable", other.type_name()),
            ));
        }
    })
}

/// `_summary_input(item)`（1 金属ぶんの問い合わせの入力と、レンジの向き。根拠か区間が無ければ `None`）。
fn summary_input(item: Option<&PyJson>) -> Result<Option<(PyJson, &'static str)>, Crash> {
    let Some(item) = item.filter(|item| matches!(item, PyJson::Dict(_))) else {
        return Ok(None);
    };
    let drivers: Vec<PyJson> = match item.get("drivers").filter(|value| value.truthy()) {
        Some(value) => iterate(value)?
            .iter()
            .map(py_str)
            .filter(|text| !python_strip(text).is_empty())
            .map(PyJson::Str)
            .collect(),
        None => Vec::new(),
    };
    if drivers.is_empty() {
        return Ok(None);
    }
    let lower = safe_float(item.get("projected_lower_change_pct"))?;
    let upper = safe_float(item.get("projected_upper_change_pct"))?;
    let (Some(lower), Some(upper)) = (lower, upper) else {
        return Ok(None);
    };
    let direction = range_direction(lower, upper);
    let conclusion = PyJson::dict(vec![
        (
            "range_low_pct_over_next_7_days",
            PyJson::Float(py_round(lower, 2)),
        ),
        (
            "range_high_pct_over_next_7_days",
            PyJson::Float(py_round(upper, 2)),
        ),
        (
            "interval_probability",
            PyJson::optional_float(safe_float(item.get("interval_prob"))?),
        ),
        ("direction", PyJson::text(direction)),
        (
            "confidence_0_to_1",
            PyJson::optional_float(safe_float(item.get("confidence"))?),
        ),
    ]);
    let input = PyJson::dict(vec![
        ("conclusion", conclusion),
        ("supporting_notes", PyJson::List(drivers)),
    ]);
    Ok(Some((input, direction)))
}

/// `_summary_prompts(metals_input)`（system と user）。
pub fn summary_prompts(metals_input: &PyJson) -> (String, String) {
    let payload = PyJson::dict(vec![("metals", metals_input.clone())]);
    let user = format!(
        "Inputs JSON:\n{}\nReturn JSON schema:\n{SUMMARY_SCHEMA}{SUMMARY_TAIL}",
        pyjson::dumps(&payload)
    );
    (SUMMARY_SYSTEM_PARTS.concat(), user)
}

/// 全部の金属を空の文字にした要約。
fn empty_summaries() -> IndexMap<String, String> {
    METALS
        .iter()
        .map(|metal| (metal.key.to_string(), String::new()))
        .collect()
}

/// `_accepted_summaries(parsed, expected_direction)`（向きと矛盾しない要約だけ。200 字に切る）。
pub fn accepted_summaries(
    parsed: &PyJson,
    expected_direction: &IndexMap<String, &'static str>,
) -> IndexMap<String, String> {
    let raw = parsed
        .get("summaries")
        .filter(|value| matches!(value, PyJson::Dict(_)));
    let mut summaries = empty_summaries();
    for metal in METALS {
        let text = raw
            .and_then(|map| map.get(metal.key))
            .map_or_else(String::new, py_str);
        let text = python_strip(&text);
        if text.is_empty() {
            continue;
        }
        let direction = expected_direction.get(metal.key).copied().unwrap_or("flat");
        if contradicts_direction(text, direction) {
            warn!(
                "予測の向きと矛盾する要約を捨てた（この金属は要約なし） metal={} direction={direction} summary={}",
                metal.key,
                head_repr(text, 120)
            );
            continue;
        }
        summaries.insert(metal.key.to_string(), clip_text(text, 200));
    }
    summaries
}

/// 要約の問い。
pub struct SummaryQuestion {
    /// system の文。
    pub system: String,
    /// user の文。
    pub user: String,
    /// 金属 → レンジの向き（答えが矛盾していないかを見る）。
    pub directions: IndexMap<String, &'static str>,
}

/// 予測（金属 → 予測の辞書）から要約の問いを作る（尋ねる金属が無ければ `None`）。
pub fn summary_question(forecast: &PyJson) -> Result<Option<SummaryQuestion>, Crash> {
    let mut metals_input = PyJson::Dict(Vec::new());
    let mut directions = IndexMap::new();
    for metal in METALS {
        if let Some((input, direction)) = summary_input(forecast.get(metal.key))? {
            metals_input.set(metal.key, input);
            directions.insert(metal.key.to_string(), direction);
        }
    }
    if !metals_input.truthy() {
        return Ok(None);
    }
    let (system, user) = summary_prompts(&metals_input);
    Ok(Some(SummaryQuestion {
        system,
        user,
        directions,
    }))
}

/// `fetch_forecast_summaries(forecast=…)`（根拠を一般の人向けの短い日本語にさせる。`forecast` は金属 → 予測の辞書）。
///
/// 無効・鍵が無い・尋ねる金属が無い・呼び出しの失敗・読めない答えのどれでも、全部の金属が空の文字。
pub async fn fetch_forecast_summaries(
    chat: &dyn JsonChat,
    config: &SignalsConfig,
    forecast: &PyJson,
) -> Result<IndexMap<String, String>, Crash> {
    if !config.summary_enabled || !chat.has_key() {
        return Ok(empty_summaries());
    }
    let Some(SummaryQuestion {
        system,
        user,
        directions,
    }) = summary_question(forecast)?
    else {
        return Ok(empty_summaries());
    };
    let call = ChatCall {
        bucket: GROQ_BUCKET,
        timeout_seconds: config.summary_timeout_seconds as f64,
        request: JsonChatRequest {
            model: config.llm_model.clone(),
            messages: vec![("system".into(), system), ("user".into(), user)],
            max_completion_tokens: config.summary_max_completion_tokens,
            temperature: Some(SUMMARY_TEMPERATURE),
            reasoning_effort: config.effort(),
        },
    };
    let (content, finish_reason) = match chat.complete(call).await {
        Ok(answer) => answer,
        Err(reason) => {
            warn!("予測根拠の要約を取れなかった（要約なしで出す）: {reason}");
            return Ok(empty_summaries());
        }
    };
    match pyjson::extract_first_json_object(&content)? {
        Some(parsed) if parsed.truthy() => Ok(accepted_summaries(&parsed, &directions)),
        _ => {
            warn!(
                "予測根拠の要約をJSONとして読めなかった（要約なしで出す）。finish_reason={} content_len={} content_head={}",
                finish_reason.as_deref().unwrap_or("None"),
                content.chars().count(),
                head_repr(&content, 200)
            );
            Ok(empty_summaries())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 語の境目: up は support・upgrade に当たらず、複数語の語は空白の並びをまたぐ。同じ語は 1 回だけ数える。
    #[test]
    fn tokens_match_on_word_boundaries() {
        assert_eq!(news_score("Gold prices rise as dollar weakens"), 2);
        assert_eq!(news_score("support for upgrade breakdown"), 0);
        assert_eq!(news_score("Rate\t\n Cuts loom; up up UP"), 2);
        assert_eq!(news_score("gains, losses and a selloff"), -1);
        assert_eq!(news_score("rate_cut"), 0);
        assert_eq!(news_score("dollar\u{3000}weakens"), 1);
        assert_eq!(news_score("strong dollar-strengthens"), -1);
    }

    /// 為替の材料: 日付の順に並べ、0 以下と読めない値を飛ばし、6 つ前（無ければ最初）と比べる。
    #[test]
    fn fx_signals_follow_python() {
        let payload = pyjson::loads(
            r#"{"rates": {"2026-11-03": {"JPY": 150.0}, "2026-11-02": {"JPY": 149.0},
            "2026-11-04": {"JPY": "x"}, "2026-11-05": {"JPY": 0}, "2026-11-06": {"JPY": 151.5}}}"#,
        )
        .unwrap();
        let signal = fx_from_payload(&payload).unwrap();
        assert!(signal.available);
        assert_eq!(signal.latest, Some(151.5));
        assert_eq!(
            signal.weekly_change_pct,
            py_round((151.5 - 149.0) / 149.0 * 100.0, 3)
        );
        let dates: Vec<&str> = signal
            .daily_returns_by_date
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(dates, ["2026-11-03", "2026-11-06"]);
        let short = pyjson::loads(r#"{"rates": {"2026-11-03": {"JPY": 150.0}}}"#).unwrap();
        assert!(!fx_from_payload(&short).unwrap().available);
        let huge = pyjson::loads(&format!(
            r#"{{"rates": {{"d": {{"JPY": 1{}}}}}}}"#,
            "0".repeat(400)
        ))
        .unwrap();
        assert_eq!(fx_from_payload(&huge).unwrap_err().kind, "OverflowError");
    }

    /// RSS: 題の無い記事は数えず、先頭の limit 件だけを読み、壊れた XML は Err。
    #[test]
    fn news_bodies_are_read_like_element_tree() {
        let body = concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><rss><channel>",
            "<item><title> Gold prices rise </title><description>bullish</description></item>",
            "<item><title></title><description>surge</description></item>",
            "<item><title>Silver falls<b>x</b></title></item>",
            "</channel></rss>"
        );
        let now = DateTime::UNIX_EPOCH;
        let (titles, score) = read_news(body.as_bytes(), 18, now).unwrap();
        assert_eq!(titles, ["Gold prices rise", "Silver falls"]);
        assert_eq!(score, (1.0_f64 / 2.8).tanh());
        let (limited, _) = read_news(body.as_bytes(), 1, now).unwrap();
        assert_eq!(limited, ["Gold prices rise"]);
        assert!(read_news(b"<rss><channel>", 18, now).is_err());
        assert_eq!(read_news(b"<rss/>", 18, now).unwrap(), (Vec::new(), 0.0));
    }

    /// 7 日より前の記事は、読む件数にも点数にも入れないこと（ちょうど 7 日と、日付が読めない記事は残す）。
    #[test]
    fn old_articles_are_left_out() {
        let item = |title: &str, date: &str| {
            format!("<item><title>{title}</title><pubDate>{date}</pubDate></item>")
        };
        let body = format!(
            "<rss><channel>{}{}{}{}{}</channel></rss>",
            item("Gold falls to $1,900", "Thu, 30 Nov 2017 08:00:00 GMT"),
            item("Gold drops", "Tue, 15 Dec 2026 14:59:59 GMT"),
            item("Gold rises", "Tue, 15 Dec 2026 15:00:00 GMT"),
            item("Gold gains", "Tue, 22 Dec 2026 14:00:00 GMT"),
            item("Gold outlook", "yesterday"),
        );
        let now = "2026-12-22T15:00:00Z".parse().unwrap();
        let (titles, score) = read_news(body.as_bytes(), 18, now).unwrap();
        assert_eq!(titles, ["Gold rises", "Gold gains", "Gold outlook"]);
        assert_eq!(score, (2.0_f64 / (3.0 * 1.4)).tanh());
        let (limited, _) = read_news(body.as_bytes(), 1, now).unwrap();
        assert_eq!(limited, ["Gold rises"]);
    }

    /// quote_plus と、検索の URL。
    #[test]
    fn queries_are_quoted_like_quote_plus() {
        assert_eq!(quote_plus("gold price/xau é~"), "gold+price%2Fxau+%C3%A9~");
        let url = GOOGLE_NEWS_RSS_URL.replace("{query}", &quote_plus(NEWS_QUERY_BY_METAL[0].1));
        assert!(url.starts_with(
            "https://news.google.com/rss/search?q=intitle%3Agold+price+forecast+when%3A7d&"
        ));
        let window = format!(" when:{NEWS_MAX_AGE_DAYS}d");
        for (metal, query) in NEWS_QUERY_BY_METAL {
            assert!(query.starts_with(&format!("intitle:{metal} ")), "{query}");
            assert!(query.ends_with(&window), "{query}");
        }
        // 引用符つきの「題にこの語があれば除く」が、そのまま URL に載ること。
        assert_eq!(
            quote_plus(NEWS_QUERY_BY_METAL[2].1),
            "intitle%3Aplatinum+price+forecast+-intitle%3A%22stock+price%22+when%3A7d"
        );
    }

    /// AI の答えの読み方: 範囲外は丸め、無い金属は 0、-0.0 は 0.0、理由は 140 字。
    #[test]
    fn llm_scores_are_clamped_and_filled() {
        let parsed = pyjson::loads(
            r#"{"global_comment": " ok ", "metals": {"gold": {"score": 5, "confidence": "0.25", "rationale": 1.5},
            "silver": {"score": -0.0, "confidence": -3}, "platinum": "bad"}}"#,
        )
        .unwrap();
        let signal = llm_scores(&parsed, "m").unwrap();
        assert_eq!(signal.scores["gold"], 1.0);
        assert_eq!(signal.confidences["gold"], 0.25);
        assert_eq!(signal.rationales["gold"], "1.5");
        assert_eq!(signal.scores["silver"].to_bits(), 0.0_f64.to_bits());
        assert_eq!(signal.confidences["silver"], 0.0);
        assert_eq!(signal.scores["platinum"], 0.0);
        assert_eq!(signal.global_comment, "ok");
        let keys: Vec<&str> = signal.scores.keys().map(String::as_str).collect();
        assert_eq!(keys, ["gold", "silver", "platinum"]);
    }

    /// レンジの向きと、要約の矛盾の見分け方。
    #[test]
    fn directions_and_contradictions_follow_python() {
        assert_eq!(range_direction(0.31, 2.0), "up");
        assert_eq!(range_direction(-2.0, -0.31), "down");
        assert_eq!(range_direction(-0.3, 0.3), "flat");
        assert_eq!(range_direction(-1.0, 1.0), "unclear");
        assert!(contradicts_direction("上昇が期待できます", "down"));
        assert!(!contradicts_direction(
            "直近は上向きですが今後は値下がり",
            "down"
        ));
        assert!(contradicts_direction("値下がりしそう", "unclear"));
        assert!(!contradicts_direction("値下がりしそう", "flat"));
    }

    /// 設定の既定と読み方（推論の深さは、空と未設定を区別する）。
    #[test]
    fn settings_follow_forecast_signals() {
        let config = SignalsConfig::from_lookup(|_| None);
        assert!(config.llm_enabled && config.summary_enabled);
        assert_eq!(config.llm_model, "openai/gpt-oss-120b");
        assert_eq!(
            (config.llm_timeout_seconds, config.summary_timeout_seconds),
            (20, 20)
        );
        assert_eq!(config.llm_max_completion_tokens, 3000);
        assert_eq!(config.reasoning_effort, "low");
        let custom = SignalsConfig::from_lookup(|key| match key {
            "FORECAST_LLM_REASONING_EFFORT" => Some(" ".to_string()),
            "FORECAST_LLM_MODEL" => Some(" m ".to_string()),
            "FORECAST_LLM_TIMEOUT_SECONDS" => Some("3".to_string()),
            _ => None,
        });
        assert_eq!(custom.reasoning_effort, "");
        assert_eq!(custom.effort(), None);
        assert_eq!(custom.llm_model, "m");
        assert_eq!(custom.llm_timeout_seconds, 8);
    }

    /// 外の API の場所（為替は Frankfurter、ニュースは Google ニュースの RSS。Python の頃の `forecast_utils.py` と
    /// 同じ）。基準は偽物の配信元に当てるので、本番の場所はここで値として固定する。プロンプトと語の一覧は、基準
    /// （`tests/fixtures/forecast_signals/`・`forecast_e2e/`）が Groq へ送る本文と答えで確かめる。
    #[test]
    fn the_external_endpoints_are_fixed() {
        assert_eq!(USDJPY_TIMESERIES_BASE_URL, "https://api.frankfurter.dev/v1");
        assert_eq!(
            GOOGLE_NEWS_RSS_URL,
            "https://news.google.com/rss/search?q={query}&hl=en-US&gl=US&ceid=US:en"
        );
    }
}
