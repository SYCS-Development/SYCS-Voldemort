//! RFC 8292（VAPID）の JWT と `Authorization` の見出し。pywebpush 2.5.0 の `webpush`（`aud` と `exp` の決め方）と、
//! py_vapid 1.9.6 の `Vapid02.sign`・`Vapid01._base_sign`・`jwt.sign` の写し。計画の 6.4。
//!
//! - `aud`: 送り先の URL を Python 3.13 の `urlparse` で読んだ `f"{scheme}://{netloc}"`（scheme は小文字、netloc は
//!   書いたまま。ユーザー名やポートも入る）。URL が読めなければ Python は `ValueError`
//! - `exp`: `int(time.time()) + 12 時間`（pywebpush は claims を毎回作り直すので、送るたびに今から決める）
//! - `sub`: VAPID の subject（W3-7 が決めたもの）
//! - claims の確かめ（`_base_sign`）: `sub` が py_vapid の `_check_sub` の形でなければ、次に `aud` が
//!   `^https?://[^/:]+(:\d+)?$`（大文字小文字を問わない。`\d` は Unicode の数字）でなければ `VapidException`
//! - JWT: 頭は決まった文字 `{"typ":"JWT","alg":"ES256"}`、claims は `json.dumps(claims, separators=(",", ":"),
//!   sort_keys=True)`（**ASCII 以外は `\uXXXX`**。鍵は aud・exp・sub の順）。どちらも base64url（`=` 無し）で、
//!   `頭.claims` を ES256（P-256 と SHA-256）で署名し、r と s を 32 バイトずつつないで base64url にする
//! - 見出し: `vapid t=<JWT>,k=<公開鍵>`（公開鍵は秘密鍵から作った非圧縮の点の base64url）
//!
//! 署名は、Python（cryptography）は乱数の k、Rust（p256）は RFC 6979 の決まった k を使う。どちらも同じ公開鍵で
//! 検証できる（Push サービスが見るのはそれだけ）ので、基準 `webpush` は署名のバイトではなく、`頭.claims` の文字と
//! 検証できるかを比べる。

use p256::ecdsa::Signature;
use p256::ecdsa::signature::Signer;
use serde_json::{Map, Value};
use sycs_core::python_chars::{self, Class};
use sycs_core::python_json::{Style, dumps};

use crate::push::pybase64::urlsafe_b64encode_unpadded;
use crate::push::vapid::{VapidKeys, is_valid_vapid_subject};

/// JWT の頭（py_vapid の `jwt.sign` が書く決まった文字）。
pub const JWT_HEADER: &str = r#"{"typ":"JWT","alg":"ES256"}"#;
/// `exp` を今から何秒先にするか（pywebpush の「encryption lives for 12 hours」）。
pub const EXPIRY_SECONDS: i64 = 12 * 60 * 60;
/// `sub` が形に合わないとき（py_vapid の文）。
pub const MISSING_SUB: &str =
    "Missing 'sub' from claims. 'sub' is your admin email as a mailto: link.";
/// `aud` が形に合わないとき（py_vapid の文）。
pub const MISSING_AUD: &str = "Missing 'aud' from claims. 'aud' is the scheme, host and optional port for this \
     transaction e.g. https://example.com:8080";
/// claims の書き方（`json.dumps(claims, separators=(",", ":"), sort_keys=True)`。ensure_ascii は既定の真）。
const CLAIMS_STYLE: Style = Style {
    ensure_ascii: true,
    item_separator: ",",
    key_separator: ":",
};

/// JWT を作れなかった（Python の例外の種類ごと）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JwtError {
    /// 送り先の URL が読めない（`urlparse` の `ValueError`。`send_push` は「想定外」として扱う）。
    InvalidUrl(String),
    /// claims が py_vapid の確かめを通らない（`VapidException`）。
    Claims(&'static str),
}

impl JwtError {
    /// Python の例外の型の名前（基準と比べる）。
    pub fn python_kind(&self) -> &'static str {
        match self {
            Self::InvalidUrl(_) => "ValueError",
            Self::Claims(_) => "VapidException",
        }
    }
}

impl std::fmt::Display for JwtError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUrl(reason) => write!(f, "送り先の URL が読めません（{reason}）"),
            Self::Claims(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for JwtError {}

/// Python 3.13 の `urlsplit(url).scheme`（前の制御文字と空白を落とし、タブと改行を除いてから、最初の `:` の前が
/// ASCII の英字で始まり英数字と `+-.` だけなら、それを小文字にしたもの。ほかは空）。
pub fn url_scheme(url: &str) -> String {
    let url: String = url
        .trim_start_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    match url.find(':') {
        Some(at)
            if at > 0
                && url.as_bytes()[0].is_ascii_alphabetic()
                && url[..at]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) =>
        {
            url[..at].to_ascii_lowercase()
        }
        _ => String::new(),
    }
}

/// pywebpush の `aud`（`f"{url.scheme}://{url.netloc}"`。netloc は sycs-core の urlsplit の写し）。
pub fn audience(endpoint: &str) -> Result<String, JwtError> {
    let netloc =
        sycs_core::url_safety::netloc(endpoint).map_err(|error| JwtError::InvalidUrl(error.0))?;
    Ok(format!("{}://{netloc}", url_scheme(endpoint)))
}

/// py_vapid の `_base_sign` の `aud` の確かめ（`re.match(r"^https?://[^/:]+(:\d+)?$", aud, re.IGNORECASE)`）。
pub fn audience_is_valid(aud: &str) -> bool {
    let lower = |prefix: &str| {
        aud.get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .map(|_| &aud[prefix.len()..])
    };
    let Some(rest) = lower("https://").or_else(|| lower("http://")) else {
        return false;
    };
    // `[^/:]+` は `/` と `:` のほかは何でも（改行も）。そのあとの `(:\d+)?` と `$`（最後の改行 1 つの前でも当たる）。
    let host_end = rest.find(['/', ':']).unwrap_or(rest.len());
    if host_end == 0 {
        return false;
    }
    let tail = &rest[host_end..];
    if tail.is_empty() {
        return true;
    }
    let Some(port) = tail.strip_prefix(':') else {
        return false;
    };
    let digits = port.strip_suffix('\n').unwrap_or(port);
    !digits.is_empty() && digits.chars().all(|c| python_chars::is(Class::Digit, c))
}

/// claims の文字（`{"aud":…,"exp":…,"sub":…}`。鍵の順は sort_keys のとおり）。
pub fn claims_json(aud: &str, exp: i64, sub: &str) -> String {
    let mut claims = Map::new();
    claims.insert("aud".to_string(), Value::from(aud));
    claims.insert("exp".to_string(), Value::from(exp));
    claims.insert("sub".to_string(), Value::from(sub));
    dumps(&Value::Object(claims), CLAIMS_STYLE)
}

/// 署名する部分（`base64url(頭).base64url(claims)`）。
pub fn signing_input(claims: &str) -> String {
    format!(
        "{}.{}",
        urlsafe_b64encode_unpadded(JWT_HEADER.as_bytes()),
        urlsafe_b64encode_unpadded(claims.as_bytes())
    )
}

/// JWT を作る（py_vapid の `Vapid02.sign` の `t`。claims の確かめは `sub` が先、`aud` があと）。
pub fn token(keys: &VapidKeys, aud: &str, exp: i64) -> Result<String, JwtError> {
    if !is_valid_vapid_subject(&keys.subject) {
        return Err(JwtError::Claims(MISSING_SUB));
    }
    if !audience_is_valid(aud) {
        return Err(JwtError::Claims(MISSING_AUD));
    }
    let input = signing_input(&claims_json(aud, exp, &keys.subject));
    let signature: Signature = keys.signing.sign(input.as_bytes());
    Ok(format!(
        "{input}.{}",
        urlsafe_b64encode_unpadded(&signature.to_bytes())
    ))
}

/// `Authorization` の値（`vapid t=<JWT>,k=<公開鍵>`）。
pub fn authorization(token: &str, public_b64url: &str) -> String {
    format!("vapid t={token},k={public_b64url}")
}

#[cfg(test)]
mod tests {
    use p256::SecretKey;
    use p256::ecdsa::signature::Verifier;
    use p256::ecdsa::{SigningKey, VerifyingKey};

    use super::*;
    use crate::push::pybase64::pyvapid_b64urldecode;
    use crate::push::vapid::public_key_b64url;

    /// テスト用の決め打ちの鍵（RFC 6979 の A.2.5 の P-256 の例の鍵。本番では使わない）。
    fn keys(subject: &str) -> VapidKeys {
        let scalar = "c9afa9d845ba75166b5c215767b1d6934e50c3db36e89b127b8a622b120f6721";
        let bytes: Vec<u8> = (0..scalar.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&scalar[at..at + 2], 16).unwrap())
            .collect();
        let secret = SecretKey::from_slice(&bytes).unwrap();
        VapidKeys {
            public_b64url: public_key_b64url(&secret),
            signing: SigningKey::from(&secret),
            subject: subject.to_string(),
        }
    }

    /// aud は scheme を小文字に、netloc は書いたまま（ユーザー名・ポート・大文字も）。URL が読めなければ ValueError。
    #[test]
    fn audiences_follow_urlparse() {
        let aud = |endpoint: &str| audience(endpoint).unwrap();
        assert_eq!(
            aud("https://fcm.googleapis.com/fcm/send/a:b"),
            "https://fcm.googleapis.com"
        );
        assert_eq!(
            aud("HTTPS://Push.Example.COM:8443/a?b#c"),
            "https://Push.Example.COM:8443"
        );
        assert_eq!(
            aud(" \thttps://user@push.example.com/x"),
            "https://user@push.example.com"
        );
        assert_eq!(aud("https://push.example.com"), "https://push.example.com");
        assert_eq!(aud("push.example.com/x"), "://");
        assert_eq!(aud("1http://x/"), "://");
        assert_eq!(
            audience("https://[abc/x").unwrap_err().python_kind(),
            "ValueError"
        );
        assert_eq!(url_scheme("web+push:x"), "web+push");
        assert_eq!(url_scheme("ｈttps://x"), "");
    }

    /// aud の確かめ（`^https?://[^/:]+(:\d+)?$`）: ポートは Unicode の数字も、ユーザー名の `@` も通し、`:` の続く
    /// ユーザー名・IPv6・空のポート・英字のポート・scheme の無いものは断る。
    #[test]
    fn audiences_are_checked_like_py_vapid() {
        for good in [
            "https://push.example.com",
            "http://127.0.0.1:8080",
            "HTTPS://push.example.com:443",
            "https://user@push.example.com",
            "https://例え.jp",
            "https://push.example.com:\u{ff13}",
            "https://push.example.com:443\n",
        ] {
            assert!(audience_is_valid(good), "{good:?}");
        }
        for bad in [
            "https://",
            "https://user:pw@push.example.com",
            "https://[2001:db8::1]",
            "https://push.example.com:",
            "https://push.example.com:abc",
            "https://push.example.com/",
            "ftp://push.example.com",
            "://",
            "https://a:1:2",
        ] {
            assert!(!audience_is_valid(bad), "{bad:?}");
        }
    }

    /// claims は鍵の順が aud・exp・sub、区切りに空白なし、ASCII 以外は小文字の \u。署名は公開鍵で検証でき、r と s の
    /// 64 バイト。確かめは sub が先。
    #[test]
    fn tokens_are_signed_like_py_vapid() {
        assert_eq!(
            claims_json("https://例え.jp", 1_764_500_000, "mailto:a\"b@example.com"),
            r#"{"aud":"https://\u4f8b\u3048.jp","exp":1764500000,"sub":"mailto:a\"b@example.com"}"#
        );
        let vapid = keys("mailto:push-test@example.com");
        let jwt = token(&vapid, "https://fcm.googleapis.com", 1_764_500_000).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], "eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzI1NiJ9");
        let claims = pyvapid_b64urldecode(parts[1].as_bytes()).unwrap();
        assert_eq!(
            String::from_utf8(claims).unwrap(),
            r#"{"aud":"https://fcm.googleapis.com","exp":1764500000,"sub":"mailto:push-test@example.com"}"#
        );
        let signature = pyvapid_b64urldecode(parts[2].as_bytes()).unwrap();
        assert_eq!(signature.len(), 64);
        let public = pyvapid_b64urldecode(vapid.public_b64url.as_bytes()).unwrap();
        let verifying = VerifyingKey::from_sec1_bytes(&public).unwrap();
        let signature = Signature::from_slice(&signature).unwrap();
        let input = format!("{}.{}", parts[0], parts[1]);
        assert!(verifying.verify(input.as_bytes(), &signature).is_ok());
        assert_eq!(
            authorization(&jwt, &vapid.public_b64url),
            format!("vapid t={jwt},k={}", vapid.public_b64url)
        );
        assert_eq!(
            token(&keys("not a subject"), "ftp://x", 0),
            Err(JwtError::Claims(MISSING_SUB))
        );
        assert_eq!(
            token(&vapid, "https://a:b@c", 0),
            Err(JwtError::Claims(MISSING_AUD))
        );
        assert_eq!(
            JwtError::Claims(MISSING_AUD).python_kind(),
            "VapidException"
        );
    }
}
