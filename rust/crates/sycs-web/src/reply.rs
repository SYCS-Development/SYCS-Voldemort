//! 返す答え（状態・見出し・本文）。starlette の `Response` とその仲間（`JSONResponse`・`PlainTextResponse`・
//! `RedirectResponse`）の見出しの付け方と、`MutableHeaders` の書き換え方の写し。
//!
//! - 見出しは、渡したものを先に並べ、本文の大きさ（`content-length`。1xx・204・304 には付けない）と種類
//!   （`content-type`。`text/` で始まり charset が無ければ `; charset=utf-8` を足す）をあとに足す（`init_headers`）
//! - `set` は同じ名前の最初の位置に入れてほかを消す（`headers[name] = value`）。`add_vary` は `, ` でつなぐ
//! - JSON は starlette の `JSONResponse`（`ensure_ascii=False`・`separators=(",", ":")`。小数は Python の `repr`）
//!
//! 管理画面（`apps/admin` の `app::Reply`）にも同じ写しがある。そちらをここへ寄せるのは、管理画面の塊と並んで動いて
//! いる間は避けた（W3-1 の HANDBACK）。

use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use sycs_core::python_json::{self, COMPACT};
use tracing::warn;

/// starlette の `RedirectResponse` が `Location` を逃がすときに残す記号。
pub const LOCATION_SAFE: &str = ":/%#?=@[]!$&'()*+,;";

/// 返す答え（状態・見出し・本文）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    /// 状態。
    pub status: u16,
    /// 見出し（名前は小文字。足した順）。
    pub headers: Vec<(String, String)>,
    /// 本文。
    pub body: Vec<u8>,
}

impl Reply {
    /// starlette の `Response(body, status, headers, media_type)`（見出しの並びはモジュールの説明）。
    pub fn with_headers(
        status: u16,
        media_type: Option<&str>,
        body: Vec<u8>,
        headers: &[(&str, &str)],
    ) -> Self {
        let mut list: Vec<(String, String)> = headers
            .iter()
            .map(|(name, value)| (name.to_ascii_lowercase(), (*value).to_string()))
            .collect();
        let given = |name: &str| list.iter().any(|(n, _)| n == name);
        let length = !given("content-length") && !(status < 200 || status == 204 || status == 304);
        let kind = !given("content-type");
        if length {
            list.push(("content-length".to_string(), body.len().to_string()));
        }
        if let Some(media_type) = media_type.filter(|_| kind) {
            let value = if media_type.starts_with("text/")
                && !media_type.to_ascii_lowercase().contains("charset=")
            {
                format!("{media_type}; charset=utf-8")
            } else {
                media_type.to_string()
            };
            list.push(("content-type".to_string(), value));
        }
        Self {
            status,
            headers: list,
            body,
        }
    }

    /// 見出しを渡さない `Response`。
    pub fn new(status: u16, media_type: Option<&str>, body: Vec<u8>) -> Self {
        Self::with_headers(status, media_type, body, &[])
    }

    /// `JSONResponse(value, status_code=status)`。
    pub fn json(status: u16, value: &Value) -> Self {
        Self::json_with_headers(status, value, &[])
    }

    /// `JSONResponse(value, status_code=status, headers=headers)`。
    pub fn json_with_headers(status: u16, value: &Value, headers: &[(&str, &str)]) -> Self {
        let body = python_json::dumps(value, COMPACT).into_bytes();
        Self::with_headers(status, Some("application/json"), body, headers)
    }

    /// `PlainTextResponse(text, status_code=status)`（`text/plain; charset=utf-8`）。
    pub fn plain(status: u16, text: &str) -> Self {
        Self::new(status, Some("text/plain"), text.as_bytes().to_vec())
    }

    /// `RedirectResponse(url, status_code=status)`（`Location` は `quote` で逃がす。本文は空）。
    pub fn redirect(status: u16, url: &str) -> Self {
        let location = crate::path::quote(url, LOCATION_SAFE);
        Self::with_headers(status, None, Vec::new(), &[("location", location.as_str())])
    }

    /// starlette の `ServerErrorMiddleware` の答え（`PlainTextResponse("Internal Server Error", 500)`）。
    pub fn plain_server_error() -> Self {
        Self::plain(500, "Internal Server Error")
    }

    /// その名前の最初の見出し。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// 見出しを置き換える（starlette の `headers[name] = value`。最初の位置に入れ、ほかの同じ名前は消す）。
    pub fn set(&mut self, name: &str, value: &str) {
        let mut seen = false;
        self.headers.retain_mut(|(n, v)| {
            if n != name {
                return true;
            }
            if seen {
                return false;
            }
            seen = true;
            *v = value.to_string();
            true
        });
        if !seen {
            self.append(name, value);
        }
    }

    /// 見出しを足す。
    pub fn append(&mut self, name: &str, value: &str) {
        self.headers.push((name.to_string(), value.to_string()));
    }

    /// `Vary` に足す（starlette の `add_vary_header`。あれば `, ` でつなぐ）。
    pub fn add_vary(&mut self, vary: &str) {
        let value = match self.header("vary") {
            Some(existing) => format!("{existing}, {vary}"),
            None => vary.to_string(),
        };
        self.set("vary", &value);
    }
}

impl IntoResponse for Reply {
    fn into_response(self) -> Response {
        let mut response = Response::new(Body::from(self.body));
        *response.status_mut() =
            StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        for (name, value) in self.headers {
            // 見出しの値は latin-1 として書く（Python の `str.encode("latin-1")`）。
            let bytes: Vec<u8> = value
                .chars()
                .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
                .collect();
            match (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_bytes(&bytes),
            ) {
                (Ok(name), Ok(value)) => {
                    response.headers_mut().append(name, value);
                }
                _ => warn!("見出し {name} に入れられない文字があったので落としました"),
            }
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// 渡した見出しが先、大きさと種類があと。text/ には charset を足し、204 には大きさを付けないこと。
    #[test]
    fn headers_are_initialised_like_starlette() {
        let detail = json!({"detail": "Method Not Allowed"});
        let reply = Reply::json_with_headers(405, &detail, &[("Allow", "GET")]);
        assert_eq!(
            reply.headers,
            vec![
                ("allow".to_string(), "GET".to_string()),
                ("content-length".to_string(), "31".to_string()),
                ("content-type".to_string(), "application/json".to_string()),
            ]
        );
        assert_eq!(reply.body, br#"{"detail":"Method Not Allowed"}"#);
        let plain = Reply::plain(400, "Invalid host header");
        assert_eq!(
            plain.header("content-type"),
            Some("text/plain; charset=utf-8")
        );
        assert_eq!(plain.header("content-length"), Some("19"));
        assert_eq!(Reply::new(204, None, Vec::new()).headers, Vec::new());
        let redirect = Reply::redirect(307, "http://www.example.com/a b?x=1");
        assert_eq!(
            redirect.header("location"),
            Some("http://www.example.com/a%20b?x=1")
        );
        assert_eq!(redirect.header("content-length"), Some("0"));
        assert_eq!(redirect.header("content-type"), None);
    }

    /// 見出しの置き換えと Vary の足し方が starlette と同じこと。
    #[test]
    fn headers_are_set_like_starlette() {
        let mut reply = Reply::new(200, None, Vec::new());
        reply.append("vary", "Accept");
        reply.append("x", "1");
        reply.append("x", "2");
        reply.set("x", "3");
        reply.add_vary("Accept-Encoding");
        assert_eq!(reply.header("vary"), Some("Accept, Accept-Encoding"));
        assert_eq!(reply.headers.iter().filter(|(n, _)| n == "x").count(), 1);
        assert_eq!(reply.header("x"), Some("3"));
    }
}
