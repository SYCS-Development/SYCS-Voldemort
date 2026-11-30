//! 断るときの形。FastAPI の例外の係（`http_exception_handler`）と、Web の 422 の係
//! （`webapp/app.py` の `validation_exception_handler`）。計画の 1.3。
//!
//! 経路の係は [`Failure`] を返す。層（[`crate::app`]）がそれを答えにする:
//!
//! | 失敗 | 答え |
//! |---|---|
//! | [`Failure::Http`] | その状態で `{"detail": "…"}`（渡した見出しも。405 の `Allow` など） |
//! | [`Failure::Validation`] | 422 `{"detail": "<loc>: <msg>"}`（最初の誤り 1 つだけ。[`validation_detail`]） |
//! | [`Failure::Crash`] | 拾えなかった例外（素の 500。見出しの層より外なので、セキュリティの見出しも付かない） |

use serde_json::{Value, json};
use sycs_web::reply::Reply;

use crate::decimal::DecimalError;

/// 入力の誤りが無いときの文（`validation_exception_handler` の既定）。
pub const INVALID_INPUT: &str = "入力値が不正です。";

/// 拾えなかった例外（Python の例外の型の名前と `str(exc)`。ログに出す）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crash {
    /// 型の名前（`RuntimeError` など）。
    pub kind: String,
    /// `str(exc)`。
    pub message: String,
}

impl Crash {
    /// 作る。
    pub fn new(kind: &str, message: impl Into<String>) -> Self {
        Self {
            kind: kind.to_string(),
            message: message.into(),
        }
    }
}

impl From<DecimalError> for Crash {
    fn from(error: DecimalError) -> Self {
        let kind = match error {
            DecimalError::Invalid(_) => "InvalidOperation",
            DecimalError::Overflow => "OverflowError",
        };
        Self::new(kind, error.to_string())
    }
}

/// starlette の `HTTPException(status_code, detail, headers)`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpError {
    /// 状態。
    pub status: u16,
    /// 理由（`{"detail": …}` に入る文）。
    pub detail: String,
    /// 足す見出し（名前は小文字）。
    pub headers: Vec<(String, String)>,
}

impl HttpError {
    /// 作る。
    pub fn new(status: u16, detail: &str) -> Self {
        Self {
            status,
            detail: detail.to_string(),
            headers: Vec::new(),
        }
    }

    /// 見出しを足す。
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers
            .push((name.to_ascii_lowercase(), value.to_string()));
        self
    }

    /// FastAPI の `http_exception_handler`（`JSONResponse({"detail": detail}, status, headers)`。本文を持てない状態
    /// 〔1xx・204・304〕は本文なし）。
    pub fn reply(&self) -> Reply {
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        if self.status < 200 || self.status == 204 || self.status == 304 {
            return Reply::with_headers(self.status, None, Vec::new(), &headers);
        }
        Reply::json_with_headers(self.status, &json!({"detail": self.detail}), &headers)
    }
}

/// 経路の係が返す失敗。
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// `HTTPException`。
    Http(HttpError),
    /// pydantic の検証の誤り（`RequestValidationError`。誤りは [`crate::params`] の形）。
    Validation(Vec<Value>),
    /// 拾えなかった例外。
    Crash(Crash),
}

impl From<HttpError> for Failure {
    fn from(error: HttpError) -> Self {
        Self::Http(error)
    }
}

impl From<Crash> for Failure {
    fn from(crash: Crash) -> Self {
        Self::Crash(crash)
    }
}

impl From<DecimalError> for Failure {
    fn from(error: DecimalError) -> Self {
        Self::Crash(error.into())
    }
}

/// `validation_exception_handler` の文。最初の誤りの `loc` から `query`・`body`・`path` を除いて `.` でつなぎ、
/// `<loc>: <msg>`（loc が空なら msg だけ。msg が空なら「入力値が不正です。」）。誤りが無ければ「入力値が不正です。」。
pub fn validation_detail(errors: &[Value]) -> String {
    let Some(first) = errors.first() else {
        return INVALID_INPUT.to_string();
    };
    let field: Vec<String> = first["loc"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| !matches!(part.as_str(), Some("query" | "body" | "path")))
        .map(|part| match part {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .collect();
    let msg = first["msg"]
        .as_str()
        .filter(|msg| !msg.is_empty())
        .unwrap_or(INVALID_INPUT);
    if field.is_empty() {
        msg.to_string()
    } else {
        format!("{}: {msg}", field.join("."))
    }
}

/// 422 の答え（`JSONResponse({"detail": message}, status_code=422)`）。
pub fn validation_reply(errors: &[Value]) -> Reply {
    Reply::json(422, &json!({"detail": validation_detail(errors)}))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 422 の文は最初の誤りの loc（query などを除く）と msg。loc の数は str() の形でつなぐ。
    #[test]
    fn validation_messages_follow_the_web_handler() {
        let errors = vec![
            json!({"loc": ["query", "metal"], "msg": "Field required"}),
            json!({"loc": ["query", "grams"], "msg": "Field required"}),
        ];
        assert_eq!(validation_detail(&errors), "metal: Field required");
        let body = vec![json!({"loc": ["body", 0, "endpoint"], "msg": "x"})];
        assert_eq!(validation_detail(&body), "0.endpoint: x");
        let bare = vec![json!({"loc": ["body"], "msg": "JSON decode error"})];
        assert_eq!(validation_detail(&bare), "JSON decode error");
        let empty = vec![json!({"loc": ["query", "x"], "msg": ""})];
        assert_eq!(validation_detail(&empty), "x: 入力値が不正です。");
        assert_eq!(validation_detail(&[]), INVALID_INPUT);
        let reply = validation_reply(&errors);
        assert_eq!(reply.status, 422);
        assert_eq!(
            reply.body,
            "{\"detail\":\"metal: Field required\"}".as_bytes()
        );
    }

    /// HTTPException の答えは {"detail": …} と、渡した見出しが先（405 の Allow）。
    #[test]
    fn http_errors_are_json_with_their_headers() {
        let reply = HttpError::new(405, "Method Not Allowed")
            .header("Allow", "GET")
            .reply();
        assert_eq!(reply.headers[0], ("allow".to_string(), "GET".to_string()));
        assert_eq!(reply.body, br#"{"detail":"Method Not Allowed"}"#);
        let empty = HttpError::new(304, "Not Modified").reply();
        assert!(empty.body.is_empty());
    }
}
