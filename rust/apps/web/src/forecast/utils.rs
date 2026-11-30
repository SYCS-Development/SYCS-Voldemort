//! Python の `webapp/forecast_utils.py` のうち、予測の計算が使う純粋な関数（`clamp`・`safe_float`・`clip_text`）と、
//! JSON の値に Python の `float()` と `dict.get` を当てる読み方。
//!
//! 同じファイルの `as_decimal`（保存の桁）・`json_dumps`／`json_loads`・`extract_first_json_object`（LLM の答えの読み方）は
//! 保存と材料の塊（W3-6）が写す（基準も W3-6 の forecast_signals・forecast_store_pg。HANDBACK）。

use serde_json::{Map, Value};

use super::pymath::{py_max, py_min};
use crate::errors::Crash;

/// `clamp(value, lower, upper)`（`max(lower, min(upper, value))`。NaN は `upper` になる。Python の min・max のとおり）。
pub fn clamp(value: f64, lower: f64, upper: f64) -> f64 {
    py_max(lower, py_min(upper, value))
}

/// Python の `str.isspace()`（Rust の空白に、区切りの制御文字 U+001C〜U+001F を足したもの。`sycs_web::proxy` と同じ）。
pub fn is_python_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// C の `Py_ISSPACE`（ASCII の空白 6 つ。`float()` が前後から落とす）。
fn is_c_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r')
}

/// `_Py_string_to_number_with_underscores` の `_` の決まり（数字と数字の間だけ。最後は駄目）。守っていれば落とした文字。
fn without_underscores(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut previous = '\0';
    for c in text.chars() {
        if c == '_' {
            if !previous.is_ascii_digit() {
                return None;
            }
        } else {
            if previous == '_' && !c.is_ascii_digit() {
                return None;
            }
            out.push(c);
        }
        previous = c;
    }
    (previous != '_').then_some(out)
}

/// `float(text)`（Python 3.13 の `PyFloat_FromString`）。読めなければ `None`（`ValueError`）。
///
/// ASCII 以外の空白は空白に、ほかの ASCII 以外の文字は読めない印にしてから（`_PyUnicode_TransformDecimalAndSpaceToASCII`）、
/// `_` を数字の間だけ許して落とし、前後の ASCII の空白を落として、10 進の小数・`inf`・`infinity`・`nan`（大文字小文字は
/// 問わない。符号つき）を読む。Rust の `str::parse::<f64>` は同じ形を同じく正しく丸めて読む。
///
/// Python と違うのは、ASCII 以外の 10 進の数字（全角の `１２` など。Python は読む）を読まないところだけ（値段と
/// 予測の材料には出てこない。HANDBACK の「Python と変えたところ」）。
pub fn python_float_str(text: &str) -> Option<f64> {
    let ascii: String = text
        .chars()
        .map(|c| {
            if u32::from(c) < 127 {
                c
            } else if is_python_space(c) {
                ' '
            } else {
                '?'
            }
        })
        .collect();
    // C の文字列は NUL で終わるので、途中の NUL から先は読み残しになり ValueError。
    if ascii.contains('\0') {
        return None;
    }
    let cleaned = if ascii.contains('_') {
        without_underscores(&ascii)?
    } else {
        ascii
    };
    let trimmed = cleaned.trim_matches(is_c_space);
    if trimmed.is_empty() {
        return None;
    }
    trimmed.parse().ok()
}

/// `float(raw)`（JSON の値に。読めない型〔None・配列・辞書〕と読めない文字は `None`）。
///
/// 数はそのまま（整数は最も近い f64。Python の `float(int)` と同じく偶数への丸め）、真偽は 1.0・0.0、文字は
/// [`python_float_str`]。
pub fn py_float(raw: &Value) -> Option<f64> {
    match raw {
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        Value::Number(number) => number.as_f64(),
        Value::String(text) => python_float_str(text),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

/// `safe_float(raw)`（`float()` で読めて、NaN でも無限大でもない値だけ）。`raw` が無い（`dict.get` が None）も `None`。
pub fn safe_float(raw: Option<&Value>) -> Option<f64> {
    let value = py_float(raw?)?;
    value.is_finite().then_some(value)
}

/// Python の型の名前（`type(value).__name__`。JSON から読んだ値について）。
pub fn python_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_i64() || number.is_u64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// 辞書として読む（`item.get(…)` を呼ぶ前の形の確かめ。辞書でなければ Python と同じ `AttributeError`）。
pub fn as_dict(item: &Value) -> Result<&Map<String, Value>, Crash> {
    item.as_object().ok_or_else(|| {
        Crash::new(
            "AttributeError",
            format!(
                "'{}' object has no attribute 'get'",
                python_type_name(item)
            ),
        )
    })
}

/// `clip_text(text, max_chars)`（空白の並びを 1 つの空白に畳み、長ければ `max_chars − 1` 文字と `…` にする）。
///
/// 長さは文字（コードポイント）で数える（Python の `len(str)`）。切り方は Python のスライス（`max_chars` が 0 なら
/// `[:-1]`）。
pub fn clip_text(text: &str, max_chars: usize) -> String {
    let trimmed = text
        .split(is_python_space)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let length = trimmed.chars().count();
    if length <= max_chars {
        return trimmed;
    }
    // trimmed[: max_chars - 1]（負の終わりは後ろから数える。ここでは length ≥ 1）。
    let stop = max_chars.checked_sub(1).unwrap_or(length - 1);
    let head: String = trimmed.chars().take(stop).collect();
    format!("{head}\u{2026}")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// clamp は min・max の順のまま（NaN は上の端、-0.0 は 0.0 の端に寄る）。
    #[test]
    fn clamp_follows_python() {
        assert_eq!(clamp(0.5, 0.0, 1.0), 0.5);
        assert_eq!(clamp(-3.0, 0.0, 1.0), 0.0);
        assert_eq!(clamp(3.0, 0.0, 1.0), 1.0);
        assert_eq!(clamp(f64::NAN, 0.0, 1.0), 1.0);
        assert_eq!(clamp(-0.0, 0.0, 1.0).to_bits(), 0.0_f64.to_bits());
    }

    /// float() の読み方（空白・_・inf・nan・読めないもの）と、safe_float が NaN・無限大を落とすこと。
    #[test]
    fn floats_are_read_like_python() {
        for (text, want) in [
            ("1.5", Some(1.5)),
            (" 2 ", Some(2.0)),
            ("1_000", Some(1000.0)),
            ("1_0.2_5", Some(10.25)),
            ("_1", None),
            ("1_", None),
            ("1__0", None),
            ("1._5", None),
            ("1e5", Some(100_000.0)),
            (".5", Some(0.5)),
            ("5.", Some(5.0)),
            ("-Infinity", Some(f64::NEG_INFINITY)),
            ("0x10", None),
            ("", None),
            ("  ", None),
            ("1e", None),
            ("\u{3000}3\u{3000}", Some(3.0)),
            ("\u{1c}3", None),
            ("3\0", None),
            ("abc", None),
        ] {
            assert_eq!(python_float_str(text), want, "{text:?}");
        }
        assert!(python_float_str("nan").unwrap().is_nan());
        assert_eq!(py_float(&json!(true)), Some(1.0));
        assert_eq!(py_float(&json!(3)), Some(3.0));
        assert_eq!(py_float(&json!(null)), None);
        assert_eq!(py_float(&json!([1])), None);
        assert_eq!(safe_float(Some(&json!("inf"))), None);
        assert_eq!(safe_float(Some(&json!("nan"))), None);
        assert_eq!(safe_float(None), None);
        assert_eq!(safe_float(Some(&json!(" 7 "))), Some(7.0));
    }

    /// clip_text は空白を畳み、長さを文字で数え、切ったら … を付ける。
    #[test]
    fn clip_text_collapses_and_cuts() {
        assert_eq!(clip_text("  a  b\tc\u{3000}d ", 180), "a b c d");
        assert_eq!(clip_text("abcdef", 4), "abc\u{2026}");
        assert_eq!(clip_text("abc", 3), "abc");
        assert_eq!(clip_text("abc", 1), "\u{2026}");
        assert_eq!(clip_text("abc", 0), "ab\u{2026}");
        assert_eq!(clip_text("日本語の見出し", 5), "日本語の\u{2026}");
    }

    /// 辞書でない行は Python と同じ AttributeError の文になる。
    #[test]
    fn non_dicts_raise_attribute_error() {
        let crash = as_dict(&json!("x")).unwrap_err();
        assert_eq!(crash.message, "'str' object has no attribute 'get'");
        assert_eq!(python_type_name(&json!(1.5)), "float");
        assert_eq!(python_type_name(&json!(null)), "NoneType");
    }
}
