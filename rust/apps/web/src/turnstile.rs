//! Push 通知の登録（`POST /api/push/subscribe`）の前に置く Cloudflare Turnstile（ボット除け）。
//!
//! 公開サイトで誰でも送れる口は、Push 通知の登録だけ。ボットに大量に登録されると購読の表が膨らみ、上限
//! （`PUSH_MAX_SUBSCRIPTIONS`）に達して本物の利用者が登録できなくなる。画面は Turnstile の見えないウィジェットで
//! トークンを取り、見出し `X-Turnstile-Token` に入れて送る。ここで Cloudflare の Siteverify に確かめてから登録する。
//!
//! | 環境変数 | 中身 |
//! |---|---|
//! | `TURNSTILE_SITE_KEY` | ウィジェットの公開のキー（画面へ渡す。`GET /api/push/turnstile`）。秘密ではない |
//! | `TURNSTILE_SECRET_KEY` | 確かめに使う秘密のキー（k8s は Secret の `sycs-app`）。**無ければ確かめない**（compose・手元） |
//! | `TURNSTILE_VERIFY_URL` | Siteverify の場所（テストで偽物に向ける。既定は Cloudflare） |
//!
//! 確かめられないとき（Cloudflare に届かない・答えが読めない）は、登録を断る（503）。通すとボット除けの意味が
//! 無くなるため。トークンが無い・Cloudflare が「失敗」と答えたときは 403。

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use sycs_core::env::Env;
use sycs_web::reply::Reply;
use tracing::{debug, error, warn};

use crate::app::{Req, WebApp};
use crate::errors::{Failure, HttpError};
use crate::security::NO_STORE;

/// Cloudflare の Siteverify。
pub const DEFAULT_VERIFY_URL: &str = "https://challenges.cloudflare.com/turnstile/v0/siteverify";
/// 画面がトークンを入れる見出し。
pub const TOKEN_HEADER: &str = "x-turnstile-token";
/// Siteverify に待つ長さ。
const VERIFY_TIMEOUT: Duration = Duration::from_secs(10);
/// トークンの長さの上限（Cloudflare の決まりは 2048 文字まで）。
const MAX_TOKEN_LEN: usize = 2048;

/// トークンが無いときの文（403）。
pub const MISSING_DETAIL: &str = "ボット確認（Turnstile）のトークンがありません。ページを読み込み直してから、もう一度試してください。";
/// Cloudflare が「失敗」と答えたときの文（403）。
pub const FAILED_DETAIL: &str =
    "ボット確認（Turnstile）に失敗しました。ページを読み込み直してから、もう一度試してください。";
/// Cloudflare に確かめられなかったときの文（503）。
pub const UNAVAILABLE_DETAIL: &str =
    "ボット確認（Turnstile）を確かめられませんでした。時間をおいてから、もう一度試してください。";

/// Turnstile の設定と、Siteverify へ送る口。
pub struct Turnstile {
    site_key: Option<String>,
    secret: Option<String>,
    verify_url: String,
    http: reqwest::Client,
}

/// 秘密のキーは出さない。
impl std::fmt::Debug for Turnstile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Turnstile")
            .field("site_key", &self.site_key)
            .field("enforced", &self.secret.is_some())
            .field("verify_url", &self.verify_url)
            .finish_non_exhaustive()
    }
}

impl Turnstile {
    /// 確かめない（設定なし。テストと、環境変数が無いとき）。
    pub fn disabled() -> Self {
        Self::new(None, None, DEFAULT_VERIFY_URL.to_string())
    }

    /// 値を渡して作る。
    pub fn new(site_key: Option<String>, secret: Option<String>, verify_url: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(VERIFY_TIMEOUT)
            .build()
            .unwrap_or_default();
        Self {
            site_key,
            secret,
            verify_url,
            http,
        }
    }

    /// 環境変数から読む（モジュールの説明の表）。
    pub fn from_env(env: &Env) -> Self {
        Self::new(
            env.raw("TURNSTILE_SITE_KEY"),
            env.raw("TURNSTILE_SECRET_KEY"),
            env.raw("TURNSTILE_VERIFY_URL")
                .unwrap_or_else(|| DEFAULT_VERIFY_URL.to_string()),
        )
    }

    /// 画面へ渡す公開のキー。秘密のキーが無ければ渡さない（画面がトークンを取りに行かないように）。
    pub fn site_key(&self) -> Option<&str> {
        self.secret.as_ref()?;
        self.site_key.as_deref()
    }

    /// 確かめるか（秘密のキーがあるときだけ）。
    pub fn enforced(&self) -> bool {
        self.secret.is_some()
    }

    /// トークンを Siteverify に確かめる。確かめないときは何もしない。
    pub async fn verify(
        &self,
        token: Option<&str>,
        remote_ip: Option<&str>,
    ) -> Result<(), Failure> {
        let Some(secret) = self.secret.as_deref() else {
            return Ok(());
        };
        let token = token.map(str::trim).unwrap_or_default();
        if token.is_empty() || token.len() > MAX_TOKEN_LEN {
            return Err(HttpError::new(403, MISSING_DETAIL).into());
        }
        let mut body = json!({"secret": secret, "response": token});
        if let Some(ip) = remote_ip.filter(|ip| !ip.is_empty()) {
            body["remoteip"] = Value::from(ip);
        }
        let sent = self
            .http
            .post(&self.verify_url)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await;
        let answer = match sent {
            Ok(response) => match response.bytes().await {
                Ok(bytes) => serde_json::from_slice::<Value>(&bytes).ok(),
                Err(e) => {
                    warn!("Turnstile の答えを読めません（503 を返します）: {e}");
                    None
                }
            },
            Err(e) => {
                warn!("Turnstile の Siteverify に届きません（503 を返します）: {e}");
                None
            }
        };
        let Some(answer) = answer else {
            return Err(HttpError::new(503, UNAVAILABLE_DETAIL).into());
        };
        if answer.get("success").and_then(Value::as_bool) == Some(true) {
            return Ok(());
        }
        // tracing のマクロの中では Value が tracing の Value（trait）に読まれるので、外で作ってから渡す。
        let codes = answer
            .get("error-codes")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        // 訪問者ごとに起きる失敗（期限切れ・使い回し・Bot）は debug。秘密鍵が無い・違うときだけは、全員が通れないので
        // error にする（直すのは人）。
        let secret_broken = codes.as_array().is_some_and(|list| {
            list.iter().any(|code| {
                matches!(
                    code.as_str(),
                    Some("missing-input-secret" | "invalid-input-secret")
                )
            })
        });
        if secret_broken {
            error!("Turnstile の秘密鍵が無いか違います（全員に 403 を返します）: {codes}");
        } else {
            debug!("Turnstile の確かめに通りませんでした（403 を返します）: {codes}");
        }
        Err(HttpError::new(403, FAILED_DETAIL).into())
    }
}

/// `GET /api/push/turnstile`（画面が使う公開のキー。確かめないときは null）。
pub async fn site_key(app: Arc<WebApp>, _req: Req) -> Result<Reply, Failure> {
    let payload = json!({"site_key": app.turnstile().site_key()});
    Ok(Reply::json_with_headers(
        200,
        &payload,
        &[("Cache-Control", NO_STORE)],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// 決めた本文を 1 回ずつ答える偽物の Siteverify。受けた本文を返す。
    async fn fake(answer: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/siteverify", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let n = sock.read(&mut tmp).await.unwrap();
                buf.extend_from_slice(&tmp[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + length || n == 0 {
                        let reply = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                            answer.len()
                        );
                        sock.write_all(reply.as_bytes()).await.unwrap();
                        return text[end + 4..].to_string();
                    }
                }
            }
        });
        (url, handle)
    }

    fn status(result: Result<(), Failure>) -> u16 {
        match result {
            Ok(()) => 200,
            Err(Failure::Http(e)) => e.status,
            Err(other) => panic!("{other:?}"),
        }
    }

    /// 秘密のキーが無ければ確かめず、公開のキーも画面へ渡さない（compose・手元）。
    #[tokio::test]
    async fn without_the_secret_nothing_is_checked() {
        let t = Turnstile::new(Some("site".into()), None, DEFAULT_VERIFY_URL.into());
        assert!(!t.enforced());
        assert_eq!(t.site_key(), None);
        assert_eq!(status(t.verify(None, None).await), 200);
    }

    /// トークンが無い・空・長すぎるなら、Cloudflare に聞かずに 403。
    #[tokio::test]
    async fn a_missing_token_is_refused() {
        let t = Turnstile::new(
            Some("site".into()),
            Some("secret".into()),
            "http://127.0.0.1:9/".into(),
        );
        assert_eq!(t.site_key(), Some("site"));
        assert_eq!(status(t.verify(None, None).await), 403);
        assert_eq!(status(t.verify(Some("  "), None).await), 403);
        let long = "x".repeat(MAX_TOKEN_LEN + 1);
        assert_eq!(status(t.verify(Some(&long), None).await), 403);
    }

    /// Cloudflare が成功と答えれば通す。送る本文は秘密・トークン・接続元。
    #[tokio::test]
    async fn a_good_token_passes() {
        let (url, seen) = fake(r#"{"success":true,"error-codes":[]}"#).await;
        let t = Turnstile::new(Some("site".into()), Some("secret".into()), url);
        assert_eq!(
            status(t.verify(Some("tok"), Some("198.51.100.7")).await),
            200
        );
        let body: Value = serde_json::from_str(&seen.await.unwrap()).unwrap();
        assert_eq!(
            body,
            json!({"secret": "secret", "response": "tok", "remoteip": "198.51.100.7"})
        );
    }

    /// Cloudflare が失敗と答えれば 403。
    #[tokio::test]
    async fn a_bad_token_is_refused() {
        let (url, _seen) =
            fake(r#"{"success":false,"error-codes":["invalid-input-response"]}"#).await;
        let t = Turnstile::new(None, Some("secret".into()), url);
        assert_eq!(status(t.verify(Some("tok"), None).await), 403);
    }

    /// 確かめられない（届かない・読めない答え）なら、通さずに 503。
    #[tokio::test]
    async fn an_unreachable_check_is_not_a_pass() {
        let t = Turnstile::new(
            None,
            Some("secret".into()),
            "http://127.0.0.1:9/siteverify".into(),
        );
        assert_eq!(status(t.verify(Some("tok"), None).await), 503);
        let (url, _seen) = fake("not json").await;
        let t = Turnstile::new(None, Some("secret".into()), url);
        assert_eq!(status(t.verify(Some("tok"), None).await), 503);
    }
}
