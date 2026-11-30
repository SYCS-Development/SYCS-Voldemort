//! FastAPI の `Query(…)` の読み方と、pydantic 2 の検証の誤り（422 の元）。計画の 3.。
//!
//! pydantic を丸ごとは写さない。**基準に出てくる入力の形について、同じ誤りを同じ言葉で返す**小さな検証を、型ごとに書く
//! （str・float は W3-1、int・bool・date は W3-3。int は管理画面の `apps/admin` の `params` の写し、date の読み方は
//! [`crate::dates`]）。
//!
//! - 欄が無ければ既定の値（検証しない）。既定が無ければ `missing`（`Field required`）。空の値（`metal=`）は「無い」ではなく
//!   空の文字として検証する
//! - 誤りは pydantic の形（`{"type", "loc", "msg", "input"(, "ctx")}`）で集め、FastAPI と同じく引数を書いた順に並べる。
//!   公開サイトの 422 は、そのうち最初の 1 つの `loc` と `msg` だけを使う（[`crate::errors::validation_detail`]）
//! - float の制約は pydantic-core の順（`le` → `lt` → `ge` → `gt`）で見て、最初に外れたものを返す。NaN は `le` で落ちる
//!   （基準 `prices_calculate` の `nan_grams`）
//! - int の制約も同じ順（`le` → `ge`）。bool は `0`・`1` と、大文字小文字を問わない `f`・`n`・`no`・`off`・`false`・`t`・
//!   `y`・`on`・`yes`・`true` だけを読む（前後の空白は落とさない。見立て。基準 `prices_history` で確かめる）

use chrono::NaiveDate;
use serde_json::{Map, Value, json};
use sycs_core::python_repr::repr_float;

use crate::dates::{self, DateError};

/// `float_parsing` の文。
pub const FLOAT_PARSING: &str =
    "Input should be a valid number, unable to parse string as a number";
/// `missing` の文。
pub const FIELD_REQUIRED: &str = "Field required";
/// `int_parsing` の文。
pub const INT_PARSING: &str =
    "Input should be a valid integer, unable to parse string as an integer";
/// `int_parsing_size` の文。
pub const INT_PARSING_SIZE: &str =
    "Unable to parse input string as an integer, exceeded maximum size";
/// `bool_parsing` の文。
pub const BOOL_PARSING: &str = "Input should be a valid boolean, unable to interpret input";
/// `date_from_datetime_inexact` の文。
pub const DATE_INEXACT: &str =
    "Datetimes provided to dates should have zero time - e.g. be exact dates";
/// 年 0 の日付を Python の `date` にしようとしたときの `ValueError` の文（pydantic の `date_parsing` の文に入る）。
pub const YEAR_ZERO: &str = "year 0 is out of range";
/// pydantic-core が「文字 → int」で読む長さの上限（バイト。超えたら `int_parsing_size`）。
pub const MAX_INT_TEXT: usize = 4300;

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

/// pydantic が読んだ整数（Python の `int`。大きさに限りが無い）。管理画面の `apps/admin` の `params::Int` の写し。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Int {
    /// `i128` に収まるもの。
    Small(i128),
    /// 収まらないもの（符号つきの 10 進。前の 0 は無い）。
    Huge(String),
}

impl Int {
    /// 符号と 10 進の数字（ASCII。前の 0 はあってよい）から作る。
    fn from_digits(negative: bool, digits: &str) -> Self {
        let trimmed = digits.trim_start_matches('0');
        if trimmed.is_empty() {
            return Self::Small(0);
        }
        let text = if negative {
            format!("-{trimmed}")
        } else {
            trimmed.to_string()
        };
        match text.parse::<i128>() {
            Ok(value) => Self::Small(value),
            Err(_) => Self::Huge(text),
        }
    }

    /// `i128` に収まれば、その値。
    pub fn get(&self) -> Option<i128> {
        match self {
            Self::Small(value) => Some(*value),
            Self::Huge(_) => None,
        }
    }

    /// `bound` 以上か（`ge`。`i128` に収まらない大きさは、符号だけで決まる）。
    fn at_least(&self, bound: i128) -> bool {
        match self {
            Self::Small(value) => *value >= bound,
            Self::Huge(text) => !text.starts_with('-'),
        }
    }

    /// `bound` 以下か（`le`）。
    fn at_most(&self, bound: i128) -> bool {
        match self {
            Self::Small(value) => *value <= bound,
            Self::Huge(text) => text.starts_with('-'),
        }
    }
}

/// pydantic が「文字 → int」で読めなかった理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntError {
    /// `int_parsing`（数として読めない）。
    Parsing,
    /// `int_parsing_size`（長すぎる）。
    Size,
}

/// pydantic-core の「文字 → int」（`str_as_int`。管理画面の `params::parse_int` の写し）。前後の空白を落とし、
/// 4300 バイトを超えれば `int_parsing_size`。19 バイト未満は Rust の `i64` の読み方（`+`・`-` の 1 文字と ASCII の
/// 数字）、19 バイト以上は num-bigint の読み方（`_` を飛ばす）。読めなければ、小数点のあとが 0 だけなら小数点の前を、
/// それも無ければ `_` を 1 つずつ挟んだもの（先頭・末尾・続けての `_` は駄目）を読み直す。全角の数字は読まない。
pub fn parse_int(text: &str) -> Result<Int, IntError> {
    let text = text.trim();
    let len = text.len();
    if len > MAX_INT_TEXT {
        return Err(IntError::Size);
    }
    if let Some(value) = parse_plain(text, len) {
        return Ok(value);
    }
    if let Some(stripped) = strip_decimal_zeros(text) {
        return parse_plain(stripped, len).ok_or(IntError::Parsing);
    }
    if let Some(stripped) = strip_underscores(text) {
        return parse_plain(&stripped, len).ok_or(IntError::Parsing);
    }
    Err(IntError::Parsing)
}

/// pydantic-core の `_parse_str`（長さは、空白を落としたあとの元の文字のもの）。
fn parse_plain(text: &str, len: usize) -> Option<Int> {
    if len < 19 {
        let value = text.parse::<i64>().ok()?;
        return Some(Int::Small(i128::from(value)));
    }
    parse_big(text)
}

/// num-bigint の `BigInt::from_str`（先頭の `-` か `+` を 1 つ、そのあとは数字と `_`。最初は数字）。
fn parse_big(text: &str) -> Option<Int> {
    let (negative, rest) = match text.strip_prefix('-') {
        Some(tail) if !tail.starts_with('+') => (true, tail),
        _ => (false, text),
    };
    let rest = match rest.strip_prefix('+') {
        Some(tail) if !tail.starts_with('+') => tail,
        _ => rest,
    };
    if rest.is_empty() || rest.starts_with('_') {
        return None;
    }
    let mut digits = String::with_capacity(rest.len());
    for c in rest.chars() {
        match c {
            '0'..='9' => digits.push(c),
            '_' => {}
            _ => return None,
        }
    }
    Some(Int::from_digits(negative, &digits))
}

/// 小数点のあとが 0 だけ（空も含む）なら、小数点の前（pydantic-core の `strip_decimal_zeros`）。
fn strip_decimal_zeros(text: &str) -> Option<&str> {
    let dot = text.find('.')?;
    if text[dot + 1..].chars().all(|c| c == '0') {
        Some(&text[..dot])
    } else {
        None
    }
}

/// `_` を 1 つずつ挟んだ数なら、`_` を落としたもの（pydantic-core の `strip_underscores`）。
fn strip_underscores(text: &str) -> Option<String> {
    if text.starts_with('_') || text.ends_with('_') || text.contains("__") || !text.contains('_') {
        return None;
    }
    Some(text.replace('_', ""))
}

/// int の制約（`Query(ge=…, le=…)`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IntBounds {
    /// 以上（`ge`）。
    pub ge: Option<i128>,
    /// 以下（`le`）。
    pub le: Option<i128>,
}

/// 制約の数を JSON に（`ctx` の値。制約は小さい数だけ）。
fn bound_json(bound: i128) -> Value {
    match i64::try_from(bound) {
        Ok(value) => Value::from(value),
        Err(_) => Value::String(bound.to_string()),
    }
}

/// int の引数（`Query(default=…, ge=…, le=…)`）。欄が無ければ既定（無ければ `missing`）。読めない・範囲の外なら
/// `errors` に足して `None`。
pub fn int_value(
    errors: &mut Vec<Value>,
    field: Field<'_>,
    raw: Option<&str>,
    default: Option<i128>,
    bounds: IntBounds,
) -> Option<Int> {
    let Some(raw) = raw else {
        if default.is_none() {
            missing(errors, field);
        }
        return default.map(Int::Small);
    };
    let input = || Value::String(raw.to_string());
    let value = match parse_int(raw) {
        Ok(value) => value,
        Err(reason) => {
            let (kind, msg) = match reason {
                IntError::Parsing => ("int_parsing", INT_PARSING),
                IntError::Size => ("int_parsing_size", INT_PARSING_SIZE),
            };
            errors.push(error(kind, field, msg.to_string(), input(), None));
            return None;
        }
    };
    if let Some(le) = bounds.le.filter(|le| !value.at_most(*le)) {
        let msg = format!("Input should be less than or equal to {le}");
        let ctx = Some(("le", bound_json(le)));
        errors.push(error("less_than_equal", field, msg, input(), ctx));
        return None;
    }
    if let Some(ge) = bounds.ge.filter(|ge| !value.at_least(*ge)) {
        let msg = format!("Input should be greater than or equal to {ge}");
        let ctx = Some(("ge", bound_json(ge)));
        errors.push(error("greater_than_equal", field, msg, input(), ctx));
        return None;
    }
    Some(value)
}

/// pydantic-core の「文字 → bool」（lax の `str_as_bool`。モジュールの説明の語だけ）。
pub fn parse_bool(text: &str) -> Option<bool> {
    const FALSE: [&str; 5] = ["f", "n", "no", "off", "false"];
    const TRUE: [&str; 5] = ["t", "y", "on", "yes", "true"];
    let named = |words: [&str; 5]| words.iter().any(|word| text.eq_ignore_ascii_case(word));
    if text == "0" || named(FALSE) {
        Some(false)
    } else if text == "1" || named(TRUE) {
        Some(true)
    } else {
        None
    }
}

/// bool の引数（`Query(default=…)`）。欄が無ければ既定（無ければ `missing`）。読めなければ `errors` に足して `None`。
pub fn bool_value(
    errors: &mut Vec<Value>,
    field: Field<'_>,
    raw: Option<&str>,
    default: Option<bool>,
) -> Option<bool> {
    let Some(raw) = raw else {
        if default.is_none() {
            missing(errors, field);
        }
        return default;
    };
    let value = parse_bool(raw);
    if value.is_none() {
        let input = Value::String(raw.to_string());
        let msg = BOOL_PARSING.to_string();
        errors.push(error("bool_parsing", field, msg, input, None));
    }
    value
}

/// date の引数（`Query(default=None)` の `date | None`）。欄が無ければ `None`（検証しない）。読めなければ `errors` に
/// 足して `None`（読み方は [`crate::dates`]）。
///
/// 年 0 の日付（`0000-01-01`）は、speedate は読めるが Python の `date` にできない。pydantic-core は、`date` を作る
/// ときの `ValueError`（`year 0 is out of range`）を拾って、`date_parsing` の誤りにする（422）。最初は「拾わずに
/// 500 になる」と見立てて書いていて、基準（Python の答え）で 422 と分かった。
pub fn date_value(
    errors: &mut Vec<Value>,
    field: Field<'_>,
    raw: Option<&str>,
) -> Option<NaiveDate> {
    let raw = raw?;
    let input = Value::String(raw.to_string());
    match dates::parse_date(raw) {
        Ok(date) if dates::in_python_range(date) => Some(date),
        Ok(_) => {
            let msg = format!("Input should be a valid date in the format YYYY-MM-DD, {YEAR_ZERO}");
            let ctx = Some(("error", Value::String(YEAR_ZERO.to_string())));
            errors.push(error("date_parsing", field, msg, input, ctx));
            None
        }
        Err(DateError::Parsing(reason)) => {
            let doc = reason.documentation();
            let msg = format!("Input should be a valid date or datetime, {doc}");
            let ctx = Some(("error", Value::String(doc.to_string())));
            errors.push(error("date_from_datetime_parsing", field, msg, input, ctx));
            None
        }
        Err(DateError::Inexact) => {
            let msg = DATE_INEXACT.to_string();
            errors.push(error("date_from_datetime_inexact", field, msg, input, None));
            None
        }
    }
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

    /// pydantic-core の int の読み方（管理画面の写しと同じ規則）: 空白・符号・前の 0・小数点のあとの 0・`_`・長い数。
    #[test]
    fn integers_are_read_like_pydantic() {
        let read = |text: &str| parse_int(text).ok().and_then(|value| value.get());
        for (text, want) in [
            ("30", 30),
            (" 30 ", 30),
            ("\u{3000}30\n", 30),
            ("+30", 30),
            ("030", 30),
            ("30.0", 30),
            ("30.", 30),
            ("3_0", 30),
            ("-7", -7),
            ("99999999999999999999", 99_999_999_999_999_999_999),
        ] {
            assert_eq!(read(text), Some(want), "{text:?}");
        }
        for bad in [
            "", " ", "abc", "30.5", ".0", "1e2", "0x10", "_1", "1_", "1__0", "--5", "３０", "3 0",
        ] {
            assert_eq!(parse_int(bad), Err(IntError::Parsing), "{bad:?}");
        }
        assert_eq!(parse_int(&"1".repeat(4301)), Err(IntError::Size));
        let huge = parse_int(&"9".repeat(50)).unwrap();
        assert_eq!(huge.get(), None);
        assert!(huge.at_least(7) && !huge.at_most(3650));
        let negative = parse_int(&format!("-{}", "9".repeat(50))).unwrap();
        assert!(!negative.at_least(7) && negative.at_most(3650));
    }

    /// int の制約は le → ge の順で、文・ctx・既定・無い欄が pydantic と同じこと（範囲の端は含む）。
    #[test]
    fn int_errors_have_the_pydantic_shape() {
        let days = Field::query("days");
        let bounds = IntBounds {
            ge: Some(7),
            le: Some(3650),
        };
        let huge = "9".repeat(50);
        let negative = format!("-{huge}");
        let mut errors = Vec::new();
        for raw in ["6", "3651", huge.as_str(), negative.as_str(), "abc"] {
            let got = int_value(&mut errors, days, Some(raw), Some(365), bounds);
            assert_eq!(got, None, "{raw}");
        }
        let msgs: Vec<&str> = errors.iter().map(|e| e["msg"].as_str().unwrap()).collect();
        assert_eq!(
            msgs,
            [
                "Input should be greater than or equal to 7",
                "Input should be less than or equal to 3650",
                "Input should be less than or equal to 3650",
                "Input should be greater than or equal to 7",
                INT_PARSING,
            ]
        );
        assert_eq!(
            errors[0],
            json!({"type": "greater_than_equal", "loc": ["query", "days"],
                   "msg": "Input should be greater than or equal to 7", "input": "6", "ctx": {"ge": 7}})
        );
        let mut fine = Vec::new();
        for (raw, want) in [(None, 365), (Some("7"), 7), (Some("3650"), 3650)] {
            let got = int_value(&mut fine, days, raw, Some(365), bounds);
            assert_eq!(got, Some(Int::Small(want)), "{raw:?}");
        }
        assert!(fine.is_empty());
        assert_eq!(int_value(&mut fine, days, None, None, bounds), None);
        assert_eq!(fine[0]["msg"], FIELD_REQUIRED);
    }

    /// pydantic-core の bool の読み方（決まった語だけ。大文字小文字は問わない。空白は落とさない）。
    #[test]
    fn booleans_are_read_like_pydantic() {
        for word in [
            "1", "t", "T", "y", "Y", "on", "On", "yes", "YES", "true", "True",
        ] {
            assert_eq!(parse_bool(word), Some(true), "{word:?}");
        }
        for word in ["0", "f", "n", "N", "no", "off", "OFF", "false", "False"] {
            assert_eq!(parse_bool(word), Some(false), "{word:?}");
        }
        for word in ["", "2", " true", "true ", "truee", "null", "ｔｒｕｅ", "00"] {
            assert_eq!(parse_bool(word), None, "{word:?}");
        }
        let all = Field::query("all");
        let mut errors = Vec::new();
        assert_eq!(bool_value(&mut errors, all, None, Some(false)), Some(false));
        assert_eq!(
            bool_value(&mut errors, all, Some("maybe"), Some(false)),
            None
        );
        let want = json!({"type": "bool_parsing", "loc": ["query", "all"], "msg": BOOL_PARSING, "input": "maybe"});
        assert_eq!(errors, [want]);
    }

    /// date の引数: 無ければ None、読めなければ pydantic の誤り（読めない・0 時でない・年 0）。
    #[test]
    fn dates_are_checked_like_pydantic() {
        let start = Field::query("start");
        let mut errors = Vec::new();
        assert_eq!(date_value(&mut errors, start, None), None);
        assert!(errors.is_empty());
        let day = NaiveDate::from_ymd_opt(2026, 11, 1);
        assert_eq!(date_value(&mut errors, start, Some("2026-11-01")), day);
        assert!(errors.is_empty());
        assert_eq!(date_value(&mut errors, start, Some("2026-13-01")), None);
        let inexact = date_value(&mut errors, start, Some("2026-11-01T09:30"));
        assert_eq!(inexact, None);
        // 年 0 は、日付でも・0 時の日時でも・UNIX 時刻（絶対値が大きいのでミリ秒として読まれる）でも同じ誤り
        // （読めたあと、Python の date にできない）。
        for text in ["0000-01-01", "0000-12-31T00:00:00", "-62167219200000"] {
            assert_eq!(date_value(&mut errors, start, Some(text)), None, "{text:?}");
        }
        let msgs: Vec<&str> = errors.iter().map(|e| e["msg"].as_str().unwrap()).collect();
        let year_zero =
            "Input should be a valid date in the format YYYY-MM-DD, year 0 is out of range";
        assert_eq!(
            msgs,
            [
                "Input should be a valid date or datetime, month value is outside expected range of 1-12",
                DATE_INEXACT,
                year_zero,
                year_zero,
                year_zero,
            ]
        );
        assert_eq!(errors[0]["type"], "date_from_datetime_parsing");
        assert_eq!(errors[0]["loc"], json!(["query", "start"]));
        assert_eq!(errors[1]["type"], "date_from_datetime_inexact");
        assert_eq!(errors[2]["type"], "date_parsing");
        assert_eq!(errors[2]["ctx"], json!({"error": "year 0 is out of range"}));
    }
}
