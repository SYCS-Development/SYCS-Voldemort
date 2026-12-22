//! Cloudflare Workers AI の呼び出し（投稿の判定に使う、判定専用のモデル Clef 2）。
//!
//! Groq の無料枠はモデルごとに 1 日 100 回で、荒らしがまとめて来ると使い切る。Workers AI の無料枠は 1 日 10,000 Neurons
//! （Clef 2 なら約 2,000 件ぶん。毎日 00:00 UTC に戻る）なので、先にこちらへ尋ねる。
//!
//! 再試行はしない。失敗したら、呼ぶ側（[`crate::moderation`]）がすぐ Groq に尋ね直す。1 日の無料枠を使い切ったら
//! （コード 3036）、戻るまで（上限 [`MAX_HOLD_SECONDS`]）送らない。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sycs_core::env::Env;
use sycs_core::metrics::{Labels, Reporter};
use tracing::warn;

/// API トークンの環境変数（権限は「Workers AI: 読み取り」だけでよい）。
pub const TOKEN_ENV: &str = "WORKERS_AI_API_TOKEN";
/// アカウント ID の環境変数。
pub const ACCOUNT_ENV: &str = "WORKERS_AI_ACCOUNT_ID";
/// モデルを決める環境変数。
pub const MODEL_ENV: &str = "MODERATION_WORKERS_AI_MODEL";
/// モデルの既定。
pub const MODEL: &str = "@cf/cloudflare/clef-2";
/// API の場所。
pub const DEFAULT_BASE_URL: &str = "https://api.cloudflare.com";
/// 1 回の送信の上限（ふつうは 0.2〜1.2 秒。遅いときは待たずに Groq へ回す）。
pub const TIMEOUT: Duration = Duration::from_secs(5);
/// 無料枠を使い切ったときに送らない長さの上限（秒）。過ぎたら 1 回送って確かめる。
pub const MAX_HOLD_SECONDS: u64 = 3600;

/// 1 日の無料枠を使い切ったときのコード（状態は 429。混み合っているだけなら 3040）。
const DAILY_LIMIT_CODE: i64 = 3036;

/// 接続の設定。
#[derive(Clone)]
pub struct WorkersAiConfig {
    /// API トークン。
    pub api_token: String,
    /// アカウント ID。
    pub account_id: String,
    /// モデル。
    pub model: String,
    /// API の場所（テストが差し替える）。
    pub base_url: String,
    /// 1 回の送信の上限。
    pub timeout: Duration,
}

/// トークンとアカウント ID はログに出さない。
impl std::fmt::Debug for WorkersAiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkersAiConfig")
            .field("model", &self.model)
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
                model: env.string(MODEL_ENV, MODEL),
                base_url: DEFAULT_BASE_URL.to_string(),
                timeout: TIMEOUT,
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
        }
    }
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

/// 呼び出し口。
pub struct WorkersAi {
    config: WorkersAiConfig,
    http: reqwest::Client,
    held_until: Mutex<Option<Instant>>,
    reporter: Option<Arc<Reporter>>,
}

impl WorkersAi {
    /// 作る。
    pub fn new(config: WorkersAiConfig) -> Self {
        let http = reqwest::Client::builder()
            .user_agent("sycs-bot (workers-ai)")
            .build()
            .unwrap_or_default();
        Self {
            config,
            http,
            held_until: Mutex::new(None),
            reporter: None,
        }
    }

    /// 回数を `workers_ai_requests_total{app,model,result}` に、読ませた量を `workers_ai_input_tokens_total{app,model}` に
    /// 数える。`result` は Groq と同じ（`ok`・`limited`〔429〕・`error`・`held`〔送らなかった〕）。
    #[must_use]
    pub fn with_reporter(mut self, reporter: Arc<Reporter>) -> Self {
        self.reporter = Some(reporter);
        self
    }

    /// 使うモデル。
    pub fn model(&self) -> &str {
        &self.config.model
    }

    /// 1 回尋ねる（返すのは、答えの包みの `result`）。
    pub async fn run(&self, body: &Value) -> Result<Value, WorkersAiError> {
        if self.is_held() {
            self.count("workers_ai_requests_total", Some("held"), 1);
            return Err(WorkersAiError::Held);
        }
        let outcome = self.send(body).await;
        let result = match &outcome {
            Ok(_) => "ok",
            Err(WorkersAiError::Status { status: 429, .. }) => "limited",
            Err(_) => "error",
        };
        self.count("workers_ai_requests_total", Some(result), 1);
        match &outcome {
            Ok(answer) => {
                let tokens = answer["usage"]["input_tokens"].as_i64().unwrap_or(0);
                self.count("workers_ai_input_tokens_total", None, tokens);
            }
            Err(WorkersAiError::Status { body, .. }) if is_daily_limit(body) => self.hold(),
            Err(_) => {}
        }
        outcome
    }

    async fn send(&self, body: &Value) -> Result<Value, WorkersAiError> {
        let url = format!(
            "{}/client/v4/accounts/{}/ai/run/{}",
            self.config.base_url, self.config.account_id, self.config.model
        );
        let sent = self
            .http
            .post(&url)
            .bearer_auth(&self.config.api_token)
            .header("Content-Type", "application/json")
            .timeout(self.config.timeout)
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

    fn count(&self, name: &str, result: Option<&str>, amount: i64) {
        let Some(reporter) = &self.reporter else {
            return;
        };
        let mut labels = Labels::new();
        labels.insert("app".to_string(), reporter.app().to_string());
        labels.insert("model".to_string(), self.config.model.clone());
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
        assert_eq!(c.model, MODEL);
        assert_eq!(c.base_url, DEFAULT_BASE_URL);
        let shown = format!("{c:?}");
        assert!(!shown.contains("secret-token"), "{shown}");
        assert!(!shown.contains(ACCOUNT), "{shown}");
        let other = config(&[
            (TOKEN_ENV, "t"),
            (ACCOUNT_ENV, ACCOUNT),
            (MODEL_ENV, "@cf/cloudflare/clef-flash"),
        ]);
        assert_eq!(other.unwrap().model, "@cf/cloudflare/clef-flash");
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
