//! 購読の API の本文（JSON）の読み方と、pydantic のモデル（`PushSubscribeRequest`・`PushUnsubscribeRequest`）の検証。
//! FastAPI 0.165.0 の `get_request_handler`（本文の読み方）と `request_body_to_args`（モデル 1 つの本文）の写し。計画の 3.。
//!
//! # 本文の読み方（FastAPI 0.165.0。`fastapi/routing.py`）
//!
//! - 本文が空 → 値が無い（422 `Field required`。loc は `["body"]` なので、答えは `{"detail":"Field required"}`）
//! - `Content-Type` が無い・空 → **読まない**（0.165.0 の既定 `strict_content_type=True`）。本文はバイトのまま
//! - `Content-Type` の `;` より前を Python の strip と lower にし、`/` がちょうど 1 つで、前が `application`、後ろが `json`
//!   か `+json` で終わるときだけ JSON として読む（`email.message.Message` の `get_content_maintype`・`get_content_subtype`）。
//!   ほかはバイトのまま
//! - JSON が読めない → 422 `<位置>: JSON decode error`（[`super::pyjson`]）。文字の読み方などの誤り → 400
//!   `There was an error parsing the body`
//!
//! # モデルの検証（pydantic 2.14 の lax。`validate_python(value, from_attributes=True)`）
//!
//! 誤りは欄の順（endpoint → keys〔p256dh → auth〕→ expirationTime）に全部集まり、公開サイトの 422 はその最初の 1 つ:
//!
//! | 入力 | 誤り |
//! |---|---|
//! | 値が無い・本文の dict に欄が無い | `missing`（`Field required`） |
//! | モデルに dict でないもの（バイト・null・list・数・文字） | `model_attributes_type` |
//! | str の欄に str でないもの | `string_type` |
//! | str に単独のサロゲート | `string_unicode`（見立て） |
//! | str の長さ（文字の数） | `string_too_short`・`string_too_long` |
//! | `expirationTime`（`int \| None`） | null・bool・int は通る。小数は `finite_number`・`int_from_float`・`int_parsing_size`（見立て）、文字は int の読み方（[`crate::params::parse_int`]）、list・dict は `int_type` |
//!
//! 知らない欄は捨てる（pydantic の既定）。同じ鍵が 2 つあれば後ろ（Python の dict）。

use serde_json::{Value, json};
use sycs_core::python_chars;
use sycs_web::proxy::python_strip;

use super::pyjson::{self, LoadError, PyStr, PyValue};
use crate::app::Req;
use crate::errors::{Failure, HttpError};
use crate::params::{self, FIELD_REQUIRED, INT_PARSING, INT_PARSING_SIZE, IntError};

/// `model_attributes_type` の文。
pub const MODEL_ATTRIBUTES_TYPE: &str =
    "Input should be a valid dictionary or object to extract fields from";
/// `string_type` の文。
pub const STRING_TYPE: &str = "Input should be a valid string";
/// `string_unicode` の文。
pub const STRING_UNICODE: &str =
    "Input should be a valid string, unable to parse raw data as a unicode string";
/// `int_type` の文。
pub const INT_TYPE: &str = "Input should be a valid integer";
/// `int_from_float` の文。
pub const INT_FROM_FLOAT: &str =
    "Input should be a valid integer, got a number with a fractional part";
/// `finite_number` の文。
pub const FINITE_NUMBER: &str = "Input should be a finite number";
/// 本文を読めなかったときの 400 の文（FastAPI）。
pub const BODY_PARSE_ERROR: &str = "There was an error parsing the body";
/// endpoint の長さの上限（`Field(min_length=1, max_length=4096)`）。
pub const ENDPOINT_MAX: usize = 4096;
/// 鍵の長さの上限（`Field(min_length=1, max_length=2048)`）。
pub const KEY_MAX: usize = 2048;

/// FastAPI が読んだ本文。
#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    /// 本文が空（値が無い）。
    Missing,
    /// JSON として読まなかった（Python ではバイトのまま）。
    Bytes,
    /// JSON として読んだ値。
    Json(PyValue),
}

/// `Content-Type` が JSON のものか（モジュールの説明）。
pub fn is_json_content_type(value: &str) -> bool {
    let before = value.split_once(';').map_or(value, |(head, _)| head);
    let content_type = python_chars::lower(python_strip(before));
    if content_type.matches('/').count() != 1 {
        return false;
    }
    let Some((main, sub)) = content_type.split_once('/') else {
        return false;
    };
    main == "application" && (sub == "json" || sub.ends_with("+json"))
}

/// 本文を読む（FastAPI の `get_request_handler` の本文のところ）。
pub fn read_body(req: &Req) -> Result<Body, Failure> {
    if req.body.is_empty() {
        return Ok(Body::Missing);
    }
    let content_type = req.header("content-type").unwrap_or_default();
    if content_type.is_empty() || !is_json_content_type(&content_type) {
        return Ok(Body::Bytes);
    }
    match pyjson::loads(&req.body) {
        Ok(value) => Ok(Body::Json(value)),
        Err(LoadError::Decode { pos, msg }) => Err(Failure::Validation(vec![json!({
            "type": "json_invalid",
            "loc": ["body", pos],
            "msg": "JSON decode error",
            "input": {},
            "ctx": {"error": msg},
        })])),
        Err(LoadError::Other(_)) => Err(HttpError::new(400, BODY_PARSE_ERROR).into()),
    }
}

/// `POST /api/push/subscribe` の本文（`PushSubscribeRequest`。使う欄だけ）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubscribeBody {
    /// `endpoint`（strip する前）。
    pub endpoint: String,
    /// `keys.p256dh`。
    pub p256dh: String,
    /// `keys.auth`。
    pub auth: String,
}

/// pydantic の誤り（`validation_detail` が使う `loc` と `msg`）。
fn error(kind: &str, loc: &[&str], msg: &str) -> Value {
    json!({"type": kind, "loc": loc, "msg": msg})
}

/// モデルの値（dict でなければ `model_attributes_type`）。
fn model<'a>(body: &'a Body, loc: &[&str], errors: &mut Vec<Value>) -> Option<&'a PyValue> {
    match body {
        Body::Missing => {
            errors.push(error("missing", loc, FIELD_REQUIRED));
            None
        }
        Body::Json(value @ PyValue::Dict(Some(_))) => Some(value),
        _ => {
            errors.push(error("model_attributes_type", loc, MODEL_ATTRIBUTES_TYPE));
            None
        }
    }
}

/// str の欄（`Field(min_length=1, max_length=…)`）。
fn string_field(
    parent: &PyValue,
    name: &str,
    loc: &[&str],
    max: usize,
    errors: &mut Vec<Value>,
) -> Option<String> {
    let Some(value) = parent.get(name) else {
        errors.push(error("missing", loc, FIELD_REQUIRED));
        return None;
    };
    let PyValue::Str(PyStr {
        text,
        has_surrogate,
    }) = value
    else {
        errors.push(error("string_type", loc, STRING_TYPE));
        return None;
    };
    if *has_surrogate {
        errors.push(error("string_unicode", loc, STRING_UNICODE));
        return None;
    }
    let length = text.chars().count();
    if length < 1 {
        let msg = "String should have at least 1 character";
        errors.push(error("string_too_short", loc, msg));
        return None;
    }
    if length > max {
        let msg = format!("String should have at most {max} characters");
        errors.push(error("string_too_long", loc, &msg));
        return None;
    }
    Some(text.clone())
}

/// `int | None` の欄（pydantic の lax の int。値は使わないので、誤りだけを見る）。
fn optional_int_field(parent: &PyValue, name: &str, loc: &[&str], errors: &mut Vec<Value>) {
    let Some(value) = parent.get(name) else {
        return;
    };
    let failure = match value {
        PyValue::Null | PyValue::Bool(_) | PyValue::Int(_) => None,
        PyValue::Float(number) => float_as_int(*number),
        PyValue::Str(text) if text.has_surrogate => Some(("int_parsing", INT_PARSING)),
        PyValue::Str(text) => match params::parse_int(&text.text) {
            Ok(_) => None,
            Err(IntError::Parsing) => Some(("int_parsing", INT_PARSING)),
            Err(IntError::Size) => Some(("int_parsing_size", INT_PARSING_SIZE)),
        },
        PyValue::List(_) | PyValue::Dict(_) => Some(("int_type", INT_TYPE)),
    };
    if let Some((kind, msg)) = failure {
        errors.push(error(kind, loc, msg));
    }
}

/// pydantic-core の `float_as_int`（無限大・NaN・小数部・i64 に入らない大きさ）。
fn float_as_int(number: f64) -> Option<(&'static str, &'static str)> {
    if !number.is_finite() {
        return Some(("finite_number", FINITE_NUMBER));
    }
    if number % 1.0 != 0.0 {
        return Some(("int_from_float", INT_FROM_FLOAT));
    }
    if (i64::MIN as f64) < number && number < (i64::MAX as f64) {
        None
    } else {
        Some(("int_parsing_size", INT_PARSING_SIZE))
    }
}

/// `PushSubscribeRequest`（`endpoint` 1〜4096・`keys.p256dh`・`keys.auth` 1〜2048・`expirationTime` int か null）。
pub fn subscribe_body(body: &Body) -> Result<SubscribeBody, Vec<Value>> {
    let mut errors = Vec::new();
    let Some(root) = model(body, &["body"], &mut errors) else {
        return Err(errors);
    };
    let endpoint = string_field(
        root,
        "endpoint",
        &["body", "endpoint"],
        ENDPOINT_MAX,
        &mut errors,
    );
    let mut keys = (None, None);
    match root.get("keys") {
        None => errors.push(error("missing", &["body", "keys"], FIELD_REQUIRED)),
        Some(value @ PyValue::Dict(Some(_))) => {
            let p256dh = string_field(
                value,
                "p256dh",
                &["body", "keys", "p256dh"],
                KEY_MAX,
                &mut errors,
            );
            let auth = string_field(
                value,
                "auth",
                &["body", "keys", "auth"],
                KEY_MAX,
                &mut errors,
            );
            keys = (p256dh, auth);
        }
        Some(_) => errors.push(error(
            "model_attributes_type",
            &["body", "keys"],
            MODEL_ATTRIBUTES_TYPE,
        )),
    }
    optional_int_field(
        root,
        "expirationTime",
        &["body", "expirationTime"],
        &mut errors,
    );
    match (endpoint, keys, errors.is_empty()) {
        (Some(endpoint), (Some(p256dh), Some(auth)), true) => Ok(SubscribeBody {
            endpoint,
            p256dh,
            auth,
        }),
        _ => Err(errors),
    }
}

/// `PushUnsubscribeRequest`（`endpoint` 1〜4096）。答えは strip する前の endpoint。
pub fn unsubscribe_body(body: &Body) -> Result<String, Vec<Value>> {
    let mut errors = Vec::new();
    let Some(root) = model(body, &["body"], &mut errors) else {
        return Err(errors);
    };
    match string_field(
        root,
        "endpoint",
        &["body", "endpoint"],
        ENDPOINT_MAX,
        &mut errors,
    ) {
        Some(endpoint) => Ok(endpoint),
        None => Err(errors),
    }
}

#[cfg(test)]
mod tests {
    use crate::errors::validation_detail;

    use super::*;

    fn json_body(text: &str) -> Body {
        Body::Json(pyjson::loads(text.as_bytes()).unwrap())
    }

    fn subscribe_detail(body: &Body) -> String {
        match subscribe_body(body) {
            Ok(parsed) => format!("ok:{}:{}:{}", parsed.endpoint, parsed.p256dh, parsed.auth),
            Err(errors) => validation_detail(&errors),
        }
    }

    /// Content-Type の読み方（`;` の前・strip・lower・`/` は 1 つ・`+json`）。
    #[test]
    fn json_content_types_follow_the_email_parser() {
        for good in [
            "application/json",
            "Application/JSON; charset=utf-8",
            " application/json ",
            "application/json;",
            "application/merge-patch+json",
        ] {
            assert!(is_json_content_type(good), "{good:?}");
        }
        for bad in [
            "",
            "text/plain",
            "application / json",
            "application/json/x",
            "application",
            "text/json",
            "application/jsonx",
        ] {
            assert!(!is_json_content_type(bad), "{bad:?}");
        }
    }

    /// 誤りは欄の順で最初の 1 つが答えになり、loc から body を除いた形になること。
    #[test]
    fn subscribe_errors_come_in_field_order() {
        let cases = [
            (Body::Missing, "Field required"),
            (Body::Bytes, MODEL_ATTRIBUTES_TYPE),
            (json_body("null"), MODEL_ATTRIBUTES_TYPE),
            (json_body("[]"), MODEL_ATTRIBUTES_TYPE),
            (json_body("{}"), "endpoint: Field required"),
            (
                json_body(r#"{"endpoint": ""}"#),
                "endpoint: String should have at least 1 character",
            ),
            (
                json_body(r#"{"endpoint": 5, "keys": 1}"#),
                "endpoint: Input should be a valid string",
            ),
            (
                json_body(r#"{"endpoint": "e", "keys": "x"}"#),
                "keys: Input should be a valid dictionary or object to extract fields from",
            ),
            (
                json_body(r#"{"endpoint": "e", "keys": {"p256dh": "a"}}"#),
                "keys.auth: Field required",
            ),
            (
                json_body(r#"{"endpoint": "e", "keys": {"p256dh": [1], "auth": "a"}}"#),
                "keys.p256dh: Input should be a valid string",
            ),
            (
                json_body(r#"{"endpoint": "\ud800", "keys": {}}"#),
                "endpoint: Input should be a valid string, unable to parse raw data as a unicode string",
            ),
            (
                json_body(
                    r#"{"endpoint": "e", "keys": {"p256dh": "a", "auth": "b"}, "expirationTime": "soon"}"#,
                ),
                "expirationTime: Input should be a valid integer, unable to parse string as an integer",
            ),
            (
                json_body(
                    r#"{"endpoint": "e", "keys": {"p256dh": "a", "auth": "b"}, "expirationTime": 1.5}"#,
                ),
                "expirationTime: Input should be a valid integer, got a number with a fractional part",
            ),
            (
                json_body(
                    r#"{"endpoint": "e", "keys": {"p256dh": "a", "auth": "b"}, "expirationTime": 1e20}"#,
                ),
                "expirationTime: Unable to parse input string as an integer, exceeded maximum size",
            ),
            (
                json_body(
                    r#"{"endpoint": "e", "keys": {"p256dh": "a", "auth": "b"}, "expirationTime": NaN}"#,
                ),
                "expirationTime: Input should be a finite number",
            ),
            (
                json_body(
                    r#"{"endpoint": "e", "keys": {"p256dh": "a", "auth": "b"}, "expirationTime": {}}"#,
                ),
                "expirationTime: Input should be a valid integer",
            ),
        ];
        for (body, want) in cases {
            assert_eq!(subscribe_detail(&body), want, "{body:?}");
        }
        let long = format!(
            r#"{{"endpoint": "{}", "keys": {{"p256dh": "a", "auth": "b"}}}}"#,
            "e".repeat(ENDPOINT_MAX + 1)
        );
        assert_eq!(
            subscribe_detail(&json_body(&long)),
            "endpoint: String should have at most 4096 characters"
        );
    }

    /// 通る形: 知らない欄・null・bool・文字の int・同じ鍵は後ろ。
    #[test]
    fn subscribe_accepts_the_lax_forms() {
        for text in [
            r#"{"endpoint": "e", "keys": {"p256dh": "a", "auth": "b"}}"#,
            r#"{"endpoint": "e", "keys": {"p256dh": "a", "auth": "b"}, "expirationTime": null, "x": 1}"#,
            r#"{"endpoint": "e", "keys": {"p256dh": "a", "auth": "b"}, "expirationTime": true}"#,
            r#"{"endpoint": "e", "keys": {"p256dh": "a", "auth": "b"}, "expirationTime": " 12 "}"#,
            r#"{"endpoint": "e", "keys": {"p256dh": "a", "auth": "b"}, "expirationTime": 12.0}"#,
            r#"{"endpoint": "x", "endpoint": "e", "keys": {"p256dh": "a", "auth": "b"}}"#,
        ] {
            assert_eq!(subscribe_detail(&json_body(text)), "ok:e:a:b", "{text}");
        }
        // 長さの上限ちょうどは通る（4096 字の endpoint と 2048 字の鍵）。
        let longest = format!(
            r#"{{"endpoint": "{}", "keys": {{"p256dh": "{}", "auth": "b"}}}}"#,
            "e".repeat(ENDPOINT_MAX),
            "p".repeat(KEY_MAX)
        );
        assert!(subscribe_body(&json_body(&longest)).is_ok());
        let unsubscribe = unsubscribe_body(&json_body(r#"{"endpoint": "  e  "}"#));
        assert_eq!(unsubscribe, Ok("  e  ".to_string()));
        let empty = unsubscribe_body(&json_body(r#"{"endpoint": ""}"#)).unwrap_err();
        assert_eq!(
            validation_detail(&empty),
            "endpoint: String should have at least 1 character"
        );
    }
}
