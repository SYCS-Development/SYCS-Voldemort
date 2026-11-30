//! FastAPI の `Query(…)` の読み方と、pydantic 2 の検証の誤り（422 の元）。計画の 3.。
//!
//! pydantic を丸ごとは写さない。**基準に出てくる入力の形について、同じ誤りを同じ言葉で返す**小さな検証を、型ごとに書く
//! （W3-1 は str と float。int・bool・date は使う塊〔W3-3〕が足す。管理画面の `apps/admin` の `params` に int の写しがある）。
//!
//! - 欄が無ければ既定の値（検証しない）。既定が無ければ `missing`（`Field required`）。空の値（`metal=`）は「無い」ではなく
//!   空の文字として検証する
//! - 誤りは pydantic の形（`{"type", "loc", "msg", "input"(, "ctx")}`）で集め、FastAPI と同じく引数を書いた順に並べる。
//!   公開サイトの 422 は、そのうち最初の 1 つの `loc` と `msg` だけを使う（[`crate::errors::validation_detail`]）
//! - float の制約は pydantic-core の順（`le` → `lt` → `ge` → `gt`）で見て、最初に外れたものを返す。NaN は `le` で落ちる
//!   （基準 `prices_calculate` の `nan_grams`）

use serde_json::{Map, Value, json};
use sycs_core::python_repr::repr_float;

/// `float_parsing` の文。
pub const FLOAT_PARSING: &str =
    "Input should be a valid number, unable to parse string as a number";
/// `missing` の文。
pub const FIELD_REQUIRED: &str = "Field required";

/// 引数の置き場所と名前（誤りの `loc`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field<'a> {
    /// `query`・`path`・`body`。
    pub loc: &'static str,
    /// 引数の名前。
    pub name: &'a str,
}

impl<'a> Field<'a> {
    /// 問い合わせの欄（`Query`）。
    pub fn query(name: &'a str) -> Self {
        Self { loc: "query", name }
    }
}

/// 制約の数（Python の `Query(gt=0)` に書いた値。int なら `0`、float なら repr で文に出る）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Num {
    /// int で書いたもの。
    Int(i64),
    /// float で書いたもの。
    Float(f64),
}

impl Num {
    fn value(self) -> f64 {
        match self {
            Self::Int(value) => value as f64,
            Self::Float(value) => value,
        }
    }

    fn text(self) -> String {
        match self {
            Self::Int(value) => value.to_string(),
            Self::Float(value) => repr_float(value),
        }
    }

    fn json(self) -> Value {
        match self {
            Self::Int(value) => Value::from(value),
            Self::Float(value) => Value::from(value),
        }
    }
}

/// float の制約（`Query(gt=…, ge=…, lt=…, le=…)`）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FloatBounds {
    /// より大きい（`gt`）。
    pub gt: Option<Num>,
    /// 以上（`ge`）。
    pub ge: Option<Num>,
    /// より小さい（`lt`）。
    pub lt: Option<Num>,
    /// 以下（`le`）。
    pub le: Option<Num>,
}

/// float の制約の 1 つ（制約の数・誤りの type・文の言い回し・ctx の鍵・満たすかの比べ方）。
type Check = (
    Option<Num>,
    &'static str,
    &'static str,
    &'static str,
    fn(f64, f64) -> bool,
);

/// pydantic の誤りの 1 件（`{"type", "loc", "msg", "input"(, "ctx")}`）。
pub fn error(
    kind: &str,
    field: Field<'_>,
    msg: String,
    input: Value,
    ctx: Option<(&str, Value)>,
) -> Value {
    let mut map = Map::new();
    map.insert("type".to_string(), Value::String(kind.to_string()));
    map.insert("loc".to_string(), json!([field.loc, field.name]));
    map.insert("msg".to_string(), Value::String(msg));
    map.insert("input".to_string(), input);
    if let Some((key, value)) = ctx {
        let mut inner = Map::new();
        inner.insert(key.to_string(), value);
        map.insert("ctx".to_string(), Value::Object(inner));
    }
    Value::Object(map)
}

fn missing(errors: &mut Vec<Value>, field: Field<'_>) {
    errors.push(error(
        "missing",
        field,
        FIELD_REQUIRED.to_string(),
        Value::Null,
        None,
    ));
}

/// str の引数（`Query(…, min_length=…, max_length=…)`）。長さは文字（符号位置）の数。
pub fn str_value(
    errors: &mut Vec<Value>,
    field: Field<'_>,
    raw: Option<&str>,
    default: Option<&str>,
    min_length: Option<usize>,
    max_length: Option<usize>,
) -> Option<String> {
    let Some(raw) = raw else {
        if default.is_none() {
            missing(errors, field);
        }
        return default.map(str::to_string);
    };
    let length = raw.chars().count();
    let input = || Value::String(raw.to_string());
    if let Some(min) = min_length.filter(|min| length < *min) {
        let plural = if min == 1 { "" } else { "s" };
        let msg = format!("String should have at least {min} character{plural}");
        let ctx = Some(("min_length", Value::from(min)));
        errors.push(error("string_too_short", field, msg, input(), ctx));
        return None;
    }
    if let Some(max) = max_length.filter(|max| length > *max) {
        let plural = if max == 1 { "" } else { "s" };
        let msg = format!("String should have at most {max} character{plural}");
        let ctx = Some(("max_length", Value::from(max)));
        errors.push(error("string_too_long", field, msg, input(), ctx));
        return None;
    }
    Some(raw.to_string())
}

/// pydantic-core の「文字 → float」（lax）。前後の空白を落として Rust の `f64` の読み方で読み、読めなければ `_` を
/// 落として読み直す（先頭・末尾・続けての `_` は駄目）。`nan`・`inf`・`1e3`・`+10`・`10.`・`.5` は読み、`0x10` は読まない。
///
/// pydantic-core は Rust で書かれていて、同じ `str::parse::<f64>` で読んでいる（見立て。基準の float の例で確かめた）。
pub fn parse_float(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    if let Ok(value) = trimmed.parse::<f64>() {
        return Some(value);
    }
    if trimmed.starts_with('_')
        || trimmed.ends_with('_')
        || trimmed.contains("__")
        || !trimmed.contains('_')
    {
        return None;
    }
    trimmed.replace('_', "").parse::<f64>().ok()
}

/// float の引数（`Query(…, gt=…, le=…)`）。欄が無ければ既定（無ければ `missing`）。
pub fn float_value(
    errors: &mut Vec<Value>,
    field: Field<'_>,
    raw: Option<&str>,
    default: Option<f64>,
    bounds: FloatBounds,
) -> Option<f64> {
    let Some(raw) = raw else {
        if default.is_none() {
            missing(errors, field);
        }
        return default;
    };
    let input = || Value::String(raw.to_string());
    let Some(value) = parse_float(raw) else {
        errors.push(error(
            "float_parsing",
            field,
            FLOAT_PARSING.to_string(),
            input(),
            None,
        ));
        return None;
    };
    // pydantic-core の ConstrainedFloatValidator の順（le → lt → ge → gt）。比べ方は「満たさない」（NaN はどれも満たさない）。
    let checks: [Check; 4] = [
        (
            bounds.le,
            "less_than_equal",
            "less than or equal to",
            "le",
            |x, b| x <= b,
        ),
        (bounds.lt, "less_than", "less than", "lt", |x, b| x < b),
        (
            bounds.ge,
            "greater_than_equal",
            "greater than or equal to",
            "ge",
            |x, b| x >= b,
        ),
        (bounds.gt, "greater_than", "greater than", "gt", |x, b| {
            x > b
        }),
    ];
    for (bound, kind, words, key, holds) in checks {
        let Some(bound) = bound else {
            continue;
        };
        if !holds(value, bound.value()) {
            let msg = format!("Input should be {words} {}", bound.text());
            errors.push(error(kind, field, msg, input(), Some((key, bound.json()))));
            return None;
        }
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// pydantic の float の読み方（基準の例の形と、`_` の置き方）。
    #[test]
    fn floats_are_read_like_pydantic() {
        for (text, want) in [
            ("10", 10.0),
            ("2.5", 2.5),
            ("1e3", 1000.0),
            ("0.00001", 0.00001),
            (" 10 ", 10.0),
            ("+10", 10.0),
            ("10.", 10.0),
            (".5", 0.5),
            ("1_000", 1000.0),
            ("1_0.5", 10.5),
        ] {
            assert_eq!(parse_float(text), Some(want), "{text:?}");
        }
        assert!(parse_float("nan").is_some_and(f64::is_nan));
        assert_eq!(parse_float("inf"), Some(f64::INFINITY));
        for bad in ["", " ", "abc", "0x10", "_1", "1_", "1__0", "1 0", "１０"] {
            assert_eq!(parse_float(bad), None, "{bad:?}");
        }
    }

    /// 制約の順（le が先。NaN と inf は le で落ちる）・文・ctx・無い欄が pydantic と同じこと。
    #[test]
    fn float_errors_have_the_pydantic_shape() {
        let grams = Field::query("grams");
        let bounds = FloatBounds {
            gt: Some(Num::Int(0)),
            le: Some(Num::Int(100_000)),
            ..FloatBounds::default()
        };
        let mut errors = Vec::new();
        for raw in ["0", "-1", "100000.0001", "nan", "inf", "abc"] {
            assert_eq!(
                float_value(&mut errors, grams, Some(raw), None, bounds),
                None,
                "{raw}"
            );
        }
        assert_eq!(float_value(&mut errors, grams, None, None, bounds), None);
        let msgs: Vec<&str> = errors.iter().map(|e| e["msg"].as_str().unwrap()).collect();
        assert_eq!(
            msgs,
            [
                "Input should be greater than 0",
                "Input should be greater than 0",
                "Input should be less than or equal to 100000",
                "Input should be less than or equal to 100000",
                "Input should be less than or equal to 100000",
                FLOAT_PARSING,
                FIELD_REQUIRED,
            ]
        );
        assert_eq!(
            errors[0],
            json!({"type": "greater_than", "loc": ["query", "grams"], "msg": "Input should be greater than 0",
                   "input": "0", "ctx": {"gt": 0}})
        );
        let mut fine = Vec::new();
        assert_eq!(
            float_value(&mut fine, grams, Some("100000"), None, bounds),
            Some(100_000.0)
        );
        assert_eq!(
            float_value(&mut fine, grams, None, Some(1.5), bounds),
            Some(1.5)
        );
        assert!(fine.is_empty());
        let half = FloatBounds {
            ge: Some(Num::Float(0.5)),
            ..FloatBounds::default()
        };
        assert_eq!(
            float_value(&mut fine, grams, Some("0.25"), None, half),
            None
        );
        assert_eq!(
            fine[0]["msg"],
            "Input should be greater than or equal to 0.5"
        );
    }

    /// str の長さ（空白も 1 文字に数える）と、無い欄・空の欄の違い。
    #[test]
    fn strings_are_checked_like_pydantic() {
        let metal = Field::query("metal");
        let mut errors = Vec::new();
        assert_eq!(
            str_value(&mut errors, metal, Some(""), None, Some(1), None),
            None
        );
        assert_eq!(
            str_value(&mut errors, metal, None, None, Some(1), None),
            None
        );
        assert_eq!(
            str_value(&mut errors, metal, Some("ab"), None, None, Some(1)),
            None
        );
        assert_eq!(
            str_value(&mut errors, metal, Some("  "), None, Some(1), None).as_deref(),
            Some("  ")
        );
        assert_eq!(
            str_value(&mut errors, metal, None, Some("gold"), Some(1), None).as_deref(),
            Some("gold")
        );
        let msgs: Vec<&str> = errors.iter().map(|e| e["msg"].as_str().unwrap()).collect();
        assert_eq!(
            msgs,
            [
                "String should have at least 1 character",
                FIELD_REQUIRED,
                "String should have at most 1 character",
            ]
        );
        assert_eq!(errors[1]["input"], Value::Null);
        assert_eq!(errors[1]["loc"], json!(["query", "metal"]));
    }
}
