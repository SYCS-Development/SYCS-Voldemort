//! 1 件の送り方。Python の `webapp/push_service.py` の `send_push` と、それが呼ぶ pywebpush 2.5.0 の `webpush`・
//! `WebPusher`（`__init__`・`encode`・`_prepare_send_data`・`send`）の写し。計画の 6.4。
//!
//! # 順（Python と同じ。どこで止まるかで、答えと残すログが決まる）
//!
//! 0. VAPID の秘密鍵か subject が無ければ、何もせずに失敗（ログなし。`send_push` の最初の確かめ）
//! 1. `aud`（送り先の URL。読めなければ想定外）と `exp`（今＋12 時間）。[`super::jwt`]
//! 2. 秘密鍵を読む（ファイルの名前なら py_vapid の `from_file`〔読めなければ `VapidException`〕、ほかは
//!    `from_string`〔読めなければ base64 や DER の誤りがそのまま出る＝想定外〕）
//! 3. JWT（`sub`・`aud` の確かめ。通らなければ `VapidException`）
//! 4. 購読の鍵（pywebpush の `_repad` で `=` を足し、Python の strict でない base64url で読む。読めなければ想定外。
//!    p256dh が 65 バイトでなければ `WebPushException`〔空なら `IndexError`＝想定外〕）
//! 5. 本文が空でなければ暗号にする（auth が空なら `WebPushException`。使い捨ての鍵と salt は乱数。受け手の公開鍵が
//!    点でなければ想定外）。[`super::ece`]
//! 6. POST（見出しは `authorization`・`content-encoding: aes128gcm`〔本文が空なら付けない〕・`ttl: 0`）。
//!    **時間切れは付けない**（Python の requests も `timeout=None`。計画 11. の 7）。つながらなければ想定外
//! 7. 状態が 202 を超えたら `WebPushException`（404・410 なら購読を消す。ほかは警告のログ）
//!
//! 送る HTTP の道具が自分で付ける見出し（Python の requests は `User-Agent: python-requests/2.34.2`・
//! `Accept-Encoding`・`Accept: */*`・`Connection: keep-alive`、Rust の reqwest は `accept: */*`）は合わせない
//! （Push サービスが見ない。基準 `webpush` もこれらを比べない）。転送（リダイレクト）は、どちらも道具の既定のまま
//! たどる。

use std::path::Path;
use std::sync::Arc;

use p256::SecretKey;
use tracing::{error, warn};

use super::ece::{self, RECORD_SIZE, SALT_LENGTH};
use super::jwt::{self, EXPIRY_SECONDS, JwtError};
use crate::clock::Clock;
use crate::push::pybase64::urlsafe_b64decode;
use crate::push::vapid::{VapidConfig, random_secret_key};

/// 送り先 1 つ（購読の表の 1 行の、送るのに使う列）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subscription<'a> {
    /// 送り先の URL（`endpoint`）。
    pub endpoint: &'a str,
    /// 受け手の公開鍵（`p256dh`。base64url）。
    pub p256dh: &'a str,
    /// 受け手の認証の秘密（`auth`。base64url）。
    pub auth: &'a str,
}

/// 1 件を送った結果（Python の `send_push` の `(success, remove_subscription)` と、その途中の例外の種類）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// 送れた（状態が 202 以下）。
    Sent {
        /// Push サービスの答えの状態。
        status: u16,
    },
    /// VAPID の秘密鍵か subject が無い（何もしない）。
    NotConfigured,
    /// pywebpush の `WebPushException`（Push サービスが断った、か購読の鍵が足りない）。
    Rejected {
        /// Push サービスの答えの状態（答えの前に断ったなら `None`）。
        status: Option<u16>,
        /// Python の例外の文（ログに出す）。
        message: String,
    },
    /// py_vapid の `VapidException`（鍵のファイルが読めない・claims が通らない）。
    Vapid(String),
    /// ほかの例外（購読の鍵が読めない・つながらない・URL が読めないなど。Python は traceback つきのログ）。
    Unexpected(String),
}

impl Outcome {
    /// 送れたか（Python の `success`）。
    pub fn ok(&self) -> bool {
        matches!(self, Self::Sent { .. })
    }

    /// 購読を消すか（Python の `remove_subscription`。Push サービスが 404 か 410 で断った）。
    pub fn remove(&self) -> bool {
        matches!(
            self,
            Self::Rejected {
                status: Some(404 | 410),
                ..
            }
        )
    }

    /// 結果の種類（基準と比べる名前: `sent`・`not_configured`・`push_error`・`vapid_error`・`unexpected`）。
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Sent { .. } => "sent",
            Self::NotConfigured => "not_configured",
            Self::Rejected { .. } => "push_error",
            Self::Vapid(_) => "vapid_error",
            Self::Unexpected(_) => "unexpected",
        }
    }

    /// `WebPushException` の状態（ほかは `None`）。
    pub fn rejected_status(&self) -> Option<u16> {
        match self {
            Self::Rejected { status, .. } => *status,
            _ => None,
        }
    }
}

/// 送るたびの乱数（使い捨ての鍵と salt）。本番は [`OsRandomness`]、基準のテストは決めた値（[`FixedRandomness`]）。
pub trait Randomness: Send + Sync {
    /// 使い捨ての鍵（pywebpush の `ec.generate_private_key(ec.SECP256R1())`）。
    fn ephemeral_key(&self) -> Result<SecretKey, String>;

    /// salt（http_ece の `os.urandom(16)`）。
    fn salt(&self) -> Result<[u8; SALT_LENGTH], String>;
}

/// OS の乱数。
#[derive(Clone, Copy, Debug, Default)]
pub struct OsRandomness;

impl Randomness for OsRandomness {
    fn ephemeral_key(&self) -> Result<SecretKey, String> {
        random_secret_key().map_err(|error| error.to_string())
    }

    fn salt(&self) -> Result<[u8; SALT_LENGTH], String> {
        let mut salt = [0u8; SALT_LENGTH];
        getrandom::fill(&mut salt).map_err(|error| error.to_string())?;
        Ok(salt)
    }
}

/// 決めた乱数（基準のテスト用。Python の道具も同じ値に差し替えて、本文がバイトまで同じになることを比べる。本番では
/// 使わない）。
#[derive(Clone)]
pub struct FixedRandomness {
    /// 使い捨ての鍵。
    pub ephemeral: SecretKey,
    /// salt。
    pub salt: [u8; SALT_LENGTH],
}

impl Randomness for FixedRandomness {
    fn ephemeral_key(&self) -> Result<SecretKey, String> {
        Ok(self.ephemeral.clone())
    }

    fn salt(&self) -> Result<[u8; SALT_LENGTH], String> {
        Ok(self.salt)
    }
}

/// pywebpush の `_repad`（`data + b"===="[: len(data) % 4]`。4 の倍数より 1 つ多いときも `=` は 1 つだけ）。
fn repad(data: &str) -> Vec<u8> {
    let mut padded = data.as_bytes().to_vec();
    padded.extend_from_slice(&b"===="[..data.len() % 4]);
    padded
}

/// Push サービスへ送るもの。
pub struct PushSender {
    client: reqwest::Client,
    clock: Arc<dyn Clock>,
    randomness: Arc<dyn Randomness>,
}

impl std::fmt::Debug for PushSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushSender").finish_non_exhaustive()
    }
}

impl PushSender {
    /// 作る（HTTP の道具は既定のまま。時間切れなし・転送は 10 回まで・TLS は rustls）。
    pub fn new(clock: Arc<dyn Clock>, randomness: Arc<dyn Randomness>) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            client,
            clock,
            randomness,
        })
    }

    /// 1 件送る（Python の `send_push`。失敗の種類ごとのログもここで残す）。
    pub async fn send(
        &self,
        vapid: &VapidConfig,
        subscription: Subscription<'_>,
        payload: &str,
    ) -> Outcome {
        let outcome = self.attempt(vapid, subscription, payload).await;
        match &outcome {
            Outcome::Rejected { status, message } if !outcome.remove() => {
                let status = status.map_or_else(|| "None".to_string(), |code| code.to_string());
                warn!("WebPush送信エラー: status={status} message={message}");
            }
            Outcome::Vapid(reason) => warn!("WebPush VAPID設定エラー: {reason}"),
            Outcome::Unexpected(reason) => {
                error!("WebPush送信中に想定外エラー（{reason}）");
            }
            _ => {}
        }
        outcome
    }

    async fn attempt(
        &self,
        vapid: &VapidConfig,
        subscription: Subscription<'_>,
        payload: &str,
    ) -> Outcome {
        // push_service.send_push の最初の確かめ。
        let Some(private) = vapid.private_key.as_deref().filter(|key| !key.is_empty()) else {
            return Outcome::NotConfigured;
        };
        if vapid.subject.is_empty() {
            return Outcome::NotConfigured;
        }
        // 1. aud と exp（pywebpush は claims を送るたびに作り直す）。
        let aud = match jwt::audience(subscription.endpoint) {
            Ok(aud) => aud,
            Err(error) => return Outcome::Unexpected(error.to_string()),
        };
        let exp = self.clock.now().timestamp() + EXPIRY_SECONDS;
        // 2. 秘密鍵（ファイルの名前なら from_file。誤りは VapidException に包まれる）。
        let from_file = Path::new(private).is_file();
        let keys = match vapid.signing_keys() {
            Ok(keys) => keys,
            Err(error) if from_file => return Outcome::Vapid(error.0),
            Err(error) => return Outcome::Unexpected(error.0),
        };
        // 3. JWT。
        let token = match jwt::token(&keys, &aud, exp) {
            Ok(token) => token,
            Err(error @ JwtError::Claims(_)) => return Outcome::Vapid(error.to_string()),
            Err(error) => return Outcome::Unexpected(error.to_string()),
        };
        let authorization = jwt::authorization(&token, &keys.public_b64url);
        // 4. 購読の鍵（WebPusher.__init__）。
        let receiver = match urlsafe_b64decode(&repad(subscription.p256dh)) {
            Ok(receiver) => receiver,
            Err(error) => return Outcome::Unexpected(error.to_string()),
        };
        if receiver.len() != 65 {
            // Python の `len(receiver_raw) != 65 and receiver_raw[0] != "\x04"` は、空なら `[0]` で IndexError になり、
            // ほかの長さなら（int と str の比べは真なので）いつも断る。
            if receiver.is_empty() {
                return Outcome::Unexpected("IndexError: index out of range".to_string());
            }
            return Outcome::Rejected {
                status: None,
                message: "Invalid p256dh key specified".to_string(),
            };
        }
        let auth = match urlsafe_b64decode(&repad(subscription.auth)) {
            Ok(auth) => auth,
            Err(error) => return Outcome::Unexpected(error.to_string()),
        };
        // 5. 暗号（WebPusher.encode。本文が空なら暗号にせず、content-encoding も付けない）。
        let mut request = self
            .client
            .post(subscription.endpoint)
            .header(reqwest::header::AUTHORIZATION, authorization);
        if payload.is_empty() {
            // requests は本文の無い POST に `Content-Length: 0` を付ける。
            request = request
                .header(reqwest::header::CONTENT_LENGTH, "0")
                .body(Vec::new());
        } else {
            if auth.is_empty() {
                return Outcome::Rejected {
                    status: None,
                    message: "No keys specified in subscription info".to_string(),
                };
            }
            let body = match self.encrypt(payload, &receiver, &auth) {
                Ok(body) => body,
                Err(reason) => return Outcome::Unexpected(reason),
            };
            request = request
                .header(reqwest::header::CONTENT_ENCODING, "aes128gcm")
                .body(body);
        }
        // 6. POST（pywebpush の既定の TTL は 0）。
        let response = match request.header("ttl", "0").send().await {
            Ok(response) => response,
            Err(error) => return Outcome::Unexpected(error.to_string()),
        };
        // 7. 202 を超えたら失敗。
        let status = response.status();
        if status.as_u16() > 202 {
            let reason = status.canonical_reason().unwrap_or("");
            let text = response.text().await.unwrap_or_default();
            return Outcome::Rejected {
                status: Some(status.as_u16()),
                message: format!(
                    "Push failed: {} {reason}\nResponse body:{text}",
                    status.as_u16()
                ),
            };
        }
        Outcome::Sent {
            status: status.as_u16(),
        }
    }

    /// 本文を暗号にする（pywebpush は使い捨ての鍵を作ってから、http_ece が salt を作る）。
    fn encrypt(&self, payload: &str, receiver: &[u8], auth: &[u8]) -> Result<Vec<u8>, String> {
        let ephemeral = self.randomness.ephemeral_key()?;
        let salt = self.randomness.salt()?;
        ece::encrypt(
            payload.as_bytes(),
            &salt,
            &ephemeral,
            receiver,
            auth,
            RECORD_SIZE,
        )
        .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// pywebpush の `_repad`: 2 字余れば `==`、3 字なら `===`、1 字なら `=`（足りないが Python のまま）。
    #[test]
    fn padding_follows_pywebpush() {
        assert_eq!(repad("Zg"), b"Zg==");
        assert_eq!(repad("Zm8"), b"Zm8===");
        assert_eq!(repad("Zm9v"), b"Zm9v");
        assert_eq!(repad("A"), b"A=");
        assert_eq!(urlsafe_b64decode(&repad("Zm8")).unwrap(), b"fo");
        assert!(urlsafe_b64decode(&repad("A")).is_err());
    }

    /// 結果の種類と、成功・購読を消すかの組（Python の `send_push` の戻り値）。
    #[test]
    fn outcomes_map_to_send_push() {
        let rejected = |status| Outcome::Rejected {
            status,
            message: String::new(),
        };
        assert!(Outcome::Sent { status: 201 }.ok());
        assert!(!Outcome::Sent { status: 202 }.remove());
        assert!(rejected(Some(404)).remove());
        assert!(rejected(Some(410)).remove());
        assert!(!rejected(Some(400)).remove());
        assert!(!rejected(None).remove());
        assert!(!rejected(Some(410)).ok());
        assert_eq!(rejected(Some(500)).rejected_status(), Some(500));
        assert_eq!(Outcome::Vapid(String::new()).kind(), "vapid_error");
        assert_eq!(Outcome::Unexpected(String::new()).kind(), "unexpected");
        assert_eq!(Outcome::NotConfigured.kind(), "not_configured");
        assert_eq!(rejected(None).kind(), "push_error");
        let python = include_str!("../../../../../webapp/push_service.py");
        for line in [
            "if not config.private_key or not config.subject:",
            "if status_code in {404, 410}:",
            "vapid_claims={\"sub\": config.subject},",
        ] {
            assert!(python.contains(line), "{line}");
        }
    }
}
