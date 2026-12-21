//! 読み上げの声の一覧（合成の API）。Python の `webapp_admin/schema/choices.py` の `_tts_voices`（3 秒で見切る）の写し。
//!
//! 2026-12-21 に合成の相手を Mac 専用の「OSX TTS API」（`/api/v1/voices`）から Style-Bert-VITS2 に替えた。声の一覧は
//! Bot（/tts の補完）と同じ作り方（[`sycs_core::tts_voices`]）:
//!
//! - `GET {TTS_BASE_URL}/models/info`（1 回 10 秒）。200 以外・JSON でない・つながらないときは空（失敗はログに残す）
//! - 名前は「モデル名」と、既定（Neutral）でないスタイルごとの「モデル名/スタイル」（モデルの番号の順、スタイルは
//!   style2id の番号の順）。`TTS_VOICES` で絞っていれば、その中だけ
//! - 選択肢は `{"value": 名前, "label": 名前}`。3 秒（`_VOICES_TIMEOUT`）で答えが無ければ見切る（その供給元は空）
//!
//! 管理画面は Bot の crate に依存しない（serenity と songbird がイメージに入る）。共有の土台（`sycs_core`）の同じ
//! 関数を使う。

use std::time::Duration;

use serde_json::Value;
use sycs_core::env::Env;
use sycs_core::tts_voices;
use tracing::warn;

use crate::python;

/// `TTS_BASE_URL` の既定（Bot と同じ。Style-Bert-VITS2 の `server_fastapi.py` の既定の口）。
pub const DEFAULT_BASE_URL: &str = tts_voices::DEFAULT_BASE_URL;
/// 1 回の問い合わせの待ち時間（Python の `fetch_voices` の `ClientTimeout(total=10)` と同じ）。
pub const REQUEST_TIMEOUT: Duration = tts_voices::MODELS_TIMEOUT;
/// 選択肢として待つ時間（`choices._VOICES_TIMEOUT`）。
pub const VOICES_TIMEOUT: Duration = Duration::from_secs(3);

/// 声の一覧を取る口。
pub struct Voices {
    target: Option<(String, reqwest::Client)>,
    timeout: Duration,
    allowed: Vec<String>,
}

impl std::fmt::Debug for Voices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Voices")
            .field("base_url", &self.target.as_ref().map(|(base, _)| base))
            .field("timeout", &self.timeout)
            .field("allowed", &self.allowed)
            .finish()
    }
}

impl Voices {
    /// 場所（末尾の `/` は落とす）と、選択肢として待つ時間を決めて作る。環境変数のプロキシは使わない（aiohttp の
    /// 既定 `trust_env=False`）。声は絞らない（絞るのは [`Voices::with_allowed`]）。
    pub fn new(base_url: &str, timeout: Duration) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .no_proxy()
            .build()?;
        Ok(Self {
            target: Some((base_url.trim_end_matches('/').to_string(), http)),
            timeout,
            allowed: Vec::new(),
        })
    }

    /// 出す声を絞る（`TTS_VOICES` の並び。空なら絞らない。Bot の補完と同じ絞り方）。
    pub fn with_allowed(mut self, allowed: Vec<String>) -> Self {
        self.allowed = allowed;
        self
    }

    /// 環境変数 `TTS_BASE_URL`（無ければ `http://localhost:5000`）と `TTS_VOICES` から作る。
    pub fn from_env(env: &Env) -> Result<Self, reqwest::Error> {
        let base = env
            .raw("TTS_BASE_URL")
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        let allowed = tts_voices::parse_voice_list(env.raw("TTS_VOICES").as_deref());
        Ok(Self::new(&base, VOICES_TIMEOUT)?.with_allowed(allowed))
    }

    /// どこにも問い合わせない口（選択肢はいつも空。テストと `--self-check` 用）。
    pub fn disabled() -> Self {
        Self {
            target: None,
            timeout: VOICES_TIMEOUT,
            allowed: Vec::new(),
        }
    }

    /// 声の名前の一覧（取れなければ空。失敗はログに残す）。
    pub async fn fetch_voices(&self) -> Vec<Value> {
        let Some((base, http)) = &self.target else {
            return Vec::new();
        };
        match tts_voices::fetch_models(http, base, None).await {
            Ok(models) => tts_voices::voice_names(&models, &self.allowed)
                .into_iter()
                .map(Value::String)
                .collect(),
            Err(e) => {
                warn!("読み上げの声の一覧を取れませんでした（声の選択肢は空にします）: {e}");
                Vec::new()
            }
        }
    }

    /// `_tts_voices`（`fetch_voices()` を待つ時間で見切り、`{"value": 名前, "label": 名前}` の並びにする）。
    pub async fn choices(&self) -> Result<Vec<Value>, String> {
        match tokio::time::timeout(self.timeout, self.fetch_voices()).await {
            Ok(names) => Ok(names
                .into_iter()
                .map(|name| python::object(vec![("value", name.clone()), ("label", name)]))
                .collect()),
            Err(_) => Err(format!(
                "タイムアウト（{} 秒以内に応答なし）",
                self.timeout.as_secs_f64()
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 待つ時間が 3.0 秒（Python の頃の `_VOICES_TIMEOUT` と同じ）で、どこにも問い合わせない口は空を返すこと。
    #[tokio::test]
    async fn the_timeout_is_three_seconds_and_disabled_is_empty() {
        assert_eq!(VOICES_TIMEOUT, Duration::from_secs_f64(3.0));
        assert_eq!(Voices::disabled().choices().await, Ok(Vec::new()));
    }

    /// 場所の既定は Bot と同じ Style-Bert-VITS2 の口。TTS_VOICES を読む。
    #[test]
    fn the_environment_is_read_like_the_bot() {
        let voices = Voices::from_env(&Env::from_fn(|_| None)).unwrap();
        assert_eq!(
            voices.target.as_ref().map(|(base, _)| base.as_str()),
            Some("http://localhost:5000")
        );
        assert!(voices.allowed.is_empty());
        let voices = Voices::from_env(&Env::from_fn(|key| match key {
            "TTS_BASE_URL" => Some("http://tts-01.example:5000/".to_string()),
            "TTS_VOICES" => Some("amitaro, jvnv-F1-jp/Sad".to_string()),
            _ => None,
        }))
        .unwrap();
        assert_eq!(
            voices.target.as_ref().map(|(base, _)| base.as_str()),
            Some("http://tts-01.example:5000")
        );
        assert_eq!(voices.allowed, ["amitaro", "jvnv-F1-jp/Sad"]);
    }
}
