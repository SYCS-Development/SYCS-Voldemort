//! Cloudflare Workers AI の呼び出し。AI を使うところは、どれもここへ先に尋ね、駄目なら Groq（[`crate::groq`]）に
//! 尋ね直す。
//!
//! - 判断（投稿の判定・相場の予測の点数）は、判定専用のモデル [`DECISION_MODEL`]。[`decision_body`] で作った問いを
//!   [`WorkersAi::run`] に渡すと、選択肢ごとの確からしさが返る。文章は書けない
//! - 文章（AI の会話・予測の根拠の要約）は [`TEXT_MODEL`]。[`WorkersAi::write`] で書かせる
//!
//! 無料枠は 1 日 10,000 Neurons で、アカウントの全部の用途が分け合う（毎日 00:00 UTC に戻る）。1 回に使うのは、投稿の
//! 判定が約 5、会話が 14〜50（履歴が長いほど多い）、予測の判定が約 28、要約が約 50（2026-12-22 に測った値）。
//!
//! 再試行はしない。失敗したら、呼ぶ側がすぐ Groq に尋ね直す。1 日の無料枠を使い切ったら（コード 3036）、戻るまで
//! （上限 [`MAX_HOLD_SECONDS`]）どの用途からも送らない。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tracing::{info, warn};

use crate::env::Env;
use crate::metrics::{Labels, Reporter};

/// API トークンの環境変数（権限は「Workers AI: 読み取り」だけでよい）。
pub const TOKEN_ENV: &str = "WORKERS_AI_API_TOKEN";
/// アカウント ID の環境変数。
pub const ACCOUNT_ENV: &str = "WORKERS_AI_ACCOUNT_ID";
/// 判断に使うモデルの既定。
pub const DECISION_MODEL: &str = "@cf/cloudflare/clef-2";
/// 文章を書かせるモデルの既定。
///
/// Groq で使っているものと同じモデル。2026-12-22 に比べた中で、答えがいちばん正しく、1〜6 秒で安定して返った
/// （gemma-4-26b は 1 通 2〜4 Neurons で済むが、曜日を間違え、混んでいると 50 秒かかった）。
pub const TEXT_MODEL: &str = "@cf/openai/gpt-oss-120b";
/// API の場所。
pub const DEFAULT_BASE_URL: &str = "https://api.cloudflare.com";
/// 無料枠を使い切ったときに送らない長さの上限（秒）。過ぎたら 1 回送って確かめる。
pub const MAX_HOLD_SECONDS: u64 = 3600;

/// Bot が名乗る送り手の名前。
const BOT_USER_AGENT: &str = "sycs-bot (workers-ai)";
/// 1 日の無料枠を使い切ったときのコード（状態は 429。混み合っているだけなら 3040）。
const DAILY_LIMIT_CODE: i64 = 3036;

/// 接続の設定。
#[derive(Clone)]
pub struct WorkersAiConfig {
    /// API トークン。
    pub api_token: String,
    /// アカウント ID。
    pub account_id: String,
    /// API の場所（テストが差し替える）。
    pub base_url: String,
}

/// トークンとアカウント ID はログに出さない。
impl std::fmt::Debug for WorkersAiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkersAiConfig")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl WorkersAiConfig {
    /// 環境変数から読む。トークンとアカウント ID がそろっていなければ `None`（Workers AI を使わない）。
    pub fn from_env(env: &Env) -> Option<Self> {
        match (env.raw(TOKEN_ENV), env.raw(ACCOUNT_ENV)) {
            (None, None) => None,
            (Some(api_token), Some(account_id)) if is_account_id(&account_id) => Some(Self {
                api_token,
                account_id,
                base_url: DEFAULT_BASE_URL.to_string(),
            }),
            _ => {
                warn!(
                    "Workers AI を使いません。{TOKEN_ENV} と {ACCOUNT_ENV}（16 進の 32 桁）の両方を設定してください"
                );
                None
            }
        }
    }
}

/// アカウント ID の形（URL に入れるので、違う形のものは使わない）。
fn is_account_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 呼び出しの失敗。
#[derive(Debug)]
pub enum WorkersAiError {
    /// 1 日の無料枠を使い切ったので、送っていない。
    Held,
    /// 4xx・5xx。
    Status {
        /// 状態の番号。
        status: u16,
        /// 本文。
        body: String,
    },
    /// 時間切れ。
    Timeout,
    /// 接続などの失敗。
    Connection(String),
    /// 応答を JSON として読めなかった。
    Decode(String),
    /// 答えの文が空だった。
    Empty,
}

impl std::fmt::Display for WorkersAiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Held => f.write_str("1 日の無料枠を使い切ったので、送っていません"),
            Self::Status { status, body } => {
                let head: String = body.chars().take(300).collect();
                write!(f, "状態 {status} - {head}")
            }
            Self::Timeout => f.write_str("時間切れ"),
            Self::Connection(e) => write!(f, "接続の失敗（{e}）"),
            Self::Decode(e) => write!(f, "応答を読めませんでした: {e}"),
            Self::Empty => f.write_str("答えの文がありません"),
        }
    }
}

/// 読ませた量の名前（判断のモデル・文章のモデル）。
const INPUT_TOKENS: [&str; 2] = ["input_tokens", "prompt_tokens"];
/// 書いた量の名前（判断のモデル〔いつも 0〕・文章のモデル）。
const OUTPUT_TOKENS: [&str; 2] = ["output_tokens", "completion_tokens"];

/// 答えに付いてくるトークンの数（名前はモデルで違う。無ければ 0）。
fn tokens(answer: &Value, names: [&str; 2]) -> i64 {
    names
        .iter()
        .find_map(|name| answer["usage"][*name].as_i64())
        .unwrap_or(0)
}

/// 1 日の無料枠を使い切ったという答えか。
pub fn is_daily_limit(body: &str) -> bool {
    let coded = serde_json::from_str::<Value>(body).is_ok_and(|v| {
        v["errors"]
            .as_array()
            .is_some_and(|errors| errors.iter().any(|e| e["code"] == DAILY_LIMIT_CODE))
    });
    coded || body.contains("daily free allocation")
}

/// 無料枠を使い切ったときに送らない長さ（秒）。枠が戻る 00:00 UTC まで、上限 [`MAX_HOLD_SECONDS`]。
pub fn hold_seconds(unix_seconds: u64) -> u64 {
    (86_400 - unix_seconds % 86_400).min(MAX_HOLD_SECONDS)
}

/// 判定専用のモデル（Clef）へ送る本文。`questions` は「問いの名前 → 問い」（形は Cloudflare の文書の Decision models）。
pub fn decision_body(model: &str, state: Value, questions: Value) -> Value {
    json!({
        // 本文の側には、名前の最後の部分だけを書く決まり。
        "model": model.rsplit('/').next().unwrap_or(model),
        "state": state,
        "questions": questions,
    })
}

/// 文章を書かせる依頼。
#[derive(Clone, Debug)]
pub struct Writing<'a> {
    /// モデル。
    pub model: &'a str,
    /// 1 回の送信の上限。
    pub timeout: Duration,
    /// やり取り（`[{"role": …, "content": …}]`）。
    pub messages: Value,
    /// 揺らぎ。
    pub temperature: f64,
    /// 書く量の上限（トークン。無ければモデルに任せる）。
    pub max_tokens: Option<i64>,
    /// JSON だけで答えさせるか。
    pub json: bool,
}

impl Writing<'_> {
    /// 送る本文。
    pub fn body(&self) -> Value {
        let mut body = json!({
            "messages": self.messages,
            "temperature": self.temperature,
            // 考える量を減らす（考えたぶんも枠を使い、返事も遅くなる）。gpt-oss は reasoning_effort を、gemma・glm は
            // chat_template_kwargs を見る。知らない指定は読み飛ばされるので、モデルを替えてもこのままでよい。
            "reasoning_effort": "low",
            "chat_template_kwargs": {"enable_thinking": false},
        });
        if let Some(max_tokens) = self.max_tokens {
            body["max_completion_tokens"] = json!(max_tokens);
        }
        if self.json {
            body["response_format"] = json!({"type": "json_object"});
        }
        body
    }
}

/// 呼び出し口。無料枠を使い切ったことを全部の用途で分け合うので、プロセスに 1 つだけ作る。
pub struct WorkersAi {
    config: WorkersAiConfig,
    http: reqwest::Client,
    held_until: Mutex<Option<Instant>>,
    reporter: Option<Arc<Reporter>>,
}

impl WorkersAi {
    /// 作る（Bot の名前で名乗る）。
    pub fn new(config: WorkersAiConfig) -> Self {
        Self::with_user_agent(config, BOT_USER_AGENT)
    }

    /// 送り手の名前を決めて作る（Web の予測が使う）。
    pub fn with_user_agent(config: WorkersAiConfig, user_agent: &str) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(user_agent)
            .build()
            .unwrap_or_default();
        Self {
            config,
            http,
            held_until: Mutex::new(None),
            reporter: None,
        }
    }

    /// 回数を `workers_ai_requests_total{app,model,result}` に、読ませた量と書かせた量を
    /// `workers_ai_input_tokens_total`・`workers_ai_output_tokens_total`（`{app,model}`）に数える。`result` は Groq と
    /// 同じ（`ok`・`limited`〔429〕・`error`・`held`〔送らなかった〕）。
    #[must_use]
    pub fn with_reporter(mut self, reporter: Arc<Reporter>) -> Self {
        self.reporter = Some(reporter);
        self
    }

    /// 文章を書かせる。答えの文が空なら失敗にする。
    pub async fn write(&self, ask: &Writing<'_>) -> Result<String, WorkersAiError> {
        let result = self.run(ask.model, ask.timeout, &ask.body()).await?;
        let text = result["choices"][0]["message"]["content"]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or(WorkersAiError::Empty)?;
        info!(
            "Workers AI に書かせました model={} 読ませた量={} 書いた量={}",
            ask.model,
            tokens(&result, INPUT_TOKENS),
            tokens(&result, OUTPUT_TOKENS),
        );
        Ok(text.to_string())
    }

    /// 1 回尋ねる（返すのは、答えの包みの `result`）。
    pub async fn run(
        &self,
        model: &str,
        timeout: Duration,
        body: &Value,
    ) -> Result<Value, WorkersAiError> {
        if self.is_held() {
            self.count("workers_ai_requests_total", model, Some("held"), 1);
            return Err(WorkersAiError::Held);
        }
        let outcome = self.send(model, timeout, body).await;
        let result = match &outcome {
            Ok(_) => "ok",
            Err(WorkersAiError::Status { status: 429, .. }) => "limited",
            Err(_) => "error",
        };
        self.count("workers_ai_requests_total", model, Some(result), 1);
        match &outcome {
            Ok(answer) => {
                let read = tokens(answer, INPUT_TOKENS);
                let written = tokens(answer, OUTPUT_TOKENS);
                self.count("workers_ai_input_tokens_total", model, None, read);
                self.count("workers_ai_output_tokens_total", model, None, written);
            }
            Err(WorkersAiError::Status { body, .. }) if is_daily_limit(body) => self.hold(),
            Err(_) => {}
        }
        outcome
    }

    async fn send(
        &self,
        model: &str,
        timeout: Duration,
        body: &Value,
    ) -> Result<Value, WorkersAiError> {
        let url = format!(
            "{}/client/v4/accounts/{}/ai/run/{model}",
            self.config.base_url, self.config.account_id
        );
        let sent = self
            .http
            .post(&url)
            .bearer_auth(&self.config.api_token)
            .header("Content-Type", "application/json")
            .timeout(timeout)
            .body(body.to_string())
            .send()
            .await;
        let outcome = match sent {
            Ok(response) => {
                let status = response.status().as_u16();
                response.bytes().await.map(|bytes| (status, bytes))
            }
            Err(e) => Err(e),
        };
        let (status, bytes) = outcome.map_err(|e| {
            if e.is_timeout() {
                WorkersAiError::Timeout
            } else {
                // URL にはアカウント ID が入っているので、ログに出る文から外す。
                WorkersAiError::Connection(e.without_url().to_string())
            }
        })?;
        if status >= 400 {
            return Err(WorkersAiError::Status {
                status,
                body: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        let mut value: Value =
            serde_json::from_slice(&bytes).map_err(|e| WorkersAiError::Decode(e.to_string()))?;
        let result = value.get_mut("result").map(Value::take);
        Ok(result.filter(|r| !r.is_null()).unwrap_or(value))
    }

    fn is_held(&self) -> bool {
        let until = *self.held_until.lock().unwrap_or_else(|p| p.into_inner());
        until.is_some_and(|at| Instant::now() < at)
    }

    fn hold(&self) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let seconds = hold_seconds(now);
        warn!("Workers AI の 1 日の無料枠を使い切りました。{seconds} 秒のあいだ送りません");
        let until = Instant::now() + Duration::from_secs(seconds);
        *self.held_until.lock().unwrap_or_else(|p| p.into_inner()) = Some(until);
    }

    fn count(&self, name: &str, model: &str, result: Option<&str>, amount: i64) {
        let Some(reporter) = self.reporter.as_ref().filter(|_| amount > 0) else {
            return;
        };
        let mut labels = Labels::new();
        labels.insert("app".to_string(), reporter.app().to_string());
        labels.insert("model".to_string(), model.to_string());
        if let Some(result) = result {
            labels.insert("result".to_string(), result.to_string());
        }
        reporter.counters().add(name, &labels, amount);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";

    fn config(pairs: &'static [(&'static str, &'static str)]) -> Option<WorkersAiConfig> {
        WorkersAiConfig::from_env(&Env::from_fn(move |k| {
            pairs
                .iter()
                .find(|(name, _)| *name == k)
                .map(|(_, value)| value.to_string())
        }))
    }

    /// トークンとアカウント ID がそろったときだけ使うこと。どちらもデバッグの表示に出ないこと。
    #[test]
    fn both_the_token_and_the_account_are_needed() {
        assert!(config(&[]).is_none());
        assert!(config(&[(TOKEN_ENV, "secret-token")]).is_none());
        assert!(config(&[(ACCOUNT_ENV, ACCOUNT)]).is_none());
        assert!(config(&[(TOKEN_ENV, "secret-token"), (ACCOUNT_ENV, "../x")]).is_none());
        let c = config(&[(TOKEN_ENV, "secret-token"), (ACCOUNT_ENV, ACCOUNT)]).unwrap();
        assert_eq!(c.base_url, DEFAULT_BASE_URL);
        let shown = format!("{c:?}");
        assert!(!shown.contains("secret-token"), "{shown}");
        assert!(!shown.contains(ACCOUNT), "{shown}");
    }

    /// 文章の依頼は、考える量を減らすこと。書く量の上限と JSON の指定は、頼んだときだけ付くこと。
    #[test]
    fn a_writing_request_keeps_the_thinking_short() {
        let mut ask = Writing {
            model: TEXT_MODEL,
            timeout: Duration::from_secs(1),
            messages: json!([{"role": "user", "content": "問い"}]),
            temperature: 0.45,
            max_tokens: None,
            json: false,
        };
        assert_eq!(
            ask.body(),
            json!({
                "messages": [{"role": "user", "content": "問い"}],
                "temperature": 0.45,
                "reasoning_effort": "low",
                "chat_template_kwargs": {"enable_thinking": false},
            })
        );
        ask.max_tokens = Some(3000);
        ask.json = true;
        let body = ask.body();
        assert_eq!(body["max_completion_tokens"], 3000);
        assert_eq!(body["response_format"], json!({"type": "json_object"}));
    }

    /// 1 日の無料枠（3036）と、混み合っているだけの 429（3040）を分けること。
    #[test]
    fn the_daily_limit_is_told_apart_from_capacity() {
        assert!(is_daily_limit(
            r#"{"success":false,"errors":[{"code":3036,"message":"x"}]}"#
        ));
        assert!(is_daily_limit(
            "you have used up your daily free allocation of 10,000 neurons"
        ));
        assert!(!is_daily_limit(
            r#"{"success":false,"errors":[{"code":3040,"message":"No more data centers"}]}"#
        ));
        assert!(!is_daily_limit(""));
    }

    /// 枠が戻る 00:00 UTC まで、長くても 1 時間。
    #[test]
    fn the_hold_ends_when_the_quota_resets() {
        assert_eq!(hold_seconds(0), MAX_HOLD_SECONDS);
        assert_eq!(hold_seconds(86_400 - 600), 600);
        assert_eq!(hold_seconds(5 * 86_400 - 1), 1);
    }
}
