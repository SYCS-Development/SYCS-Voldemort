//! Python の `json.dumps` の書き方（JSON の値を、Python が書くのと同じ文字にする）。
//!
//! serde_json の書き方とは、小数（Python は `repr`。`1e-05`・`10.0`。serde_json は `1e-5`・`10.0`）と、区切りの
//! 空白（Python の既定は `", "`・`": "`）と、ASCII 以外の逃がし方（`ensure_ascii`）が違う。starlette の `JSONResponse`
//! （`ensure_ascii=False, separators=(",", ":")`）と、Python の共有キャッシュ（`services/shared_cache.py` の
//! `set_json`。同じ形）が書くものを、Rust からも同じ文字で書くために使う。
//!
//! - 鍵の並びは値の並びのまま（serde_json の `preserve_order`。Python の dict と同じく入れた順）
//! - 整数はそのまま、小数は [`crate::python_repr::repr_float`]
//! - serde_json の値には NaN と無限大が入らない（`Number::from_f64` が断る）ので、Python の `allow_nan` は考えなくて
//!   よい。小数を値にするときに断られたものを見落とさないこと（`serde_json::json!` は黙って `null` にする）
//!
//! 管理画面（`apps/admin` の `python::dumps`）にも同じものがある。そちらをここへの `pub use` に替えるのは、管理画面の
//! 塊と並んで動いている間は避けた（W3-1 の HANDBACK）。

use std::fmt::Write as _;

use serde_json::{Number, Value};

use crate::python_repr::repr_float;

/// `json.dumps` の書き方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    /// ASCII 以外を `\uXXXX` にするか（Python の `ensure_ascii`）。
    pub ensure_ascii: bool,
    /// 要素の区切り。
    pub item_separator: &'static str,
    /// 鍵と値の区切り。
    pub key_separator: &'static str,
}

/// `json.dumps(value)`（既定）。
pub const DEFAULT: Style = Style {
    ensure_ascii: true,
    item_separator: ", ",
    key_separator: ": ",
};

/// `json.dumps(value, ensure_ascii=False, separators=(",", ":"))`。starlette の `JSONResponse` と共有キャッシュの形。
pub const COMPACT: Style = Style {
    ensure_ascii: false,
    item_separator: ",",
    key_separator: ":",
};

/// `json.dumps(value)` を、その書き方で。
pub fn dumps(value: &Value, style: Style) -> String {
    let mut out = String::new();
    write_value(&mut out, value, style);
    out
}

fn write_value(out: &mut String, value: &Value, style: Style) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&number_text(number)),
        Value::String(text) => write_string(out, text, style.ensure_ascii),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(style.item_separator);
                }
                write_value(out, item, style);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (key, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push_str(style.item_separator);
                }
                write_string(out, key, style.ensure_ascii);
                out.push_str(style.key_separator);
                write_value(out, item, style);
            }
            out.push('}');
        }
    }
}

/// 数の書き方（整数はそのまま、小数は Python の `repr`。NaN と無限大は `json.dumps` の既定の綴り。serde_json の
/// 値には入らないので、管理画面の写しと同じ形にしておくためだけのもの）。
pub fn number_text(number: &Number) -> String {
    if let Some(u) = number.as_u64() {
        return u.to_string();
    }
    if let Some(i) = number.as_i64() {
        return i.to_string();
    }
    let x = number.as_f64().unwrap_or(f64::NAN);
    if x.is_nan() {
        "NaN".to_string()
    } else if x.is_infinite() {
        if x > 0.0 { "Infinity" } else { "-Infinity" }.to_string()
    } else {
        repr_float(x)
    }
}

/// 文字列を JSON の文字にする。Python の `encode_basestring_ascii`（`ensure_ascii`）と `encode_basestring`。
///
/// どちらも `"`・`\`・制御文字（0x20 未満。5 つは短い形）を逃がす。`ensure_ascii` なら、空白〜`~` の外を全部
/// `\uXXXX`（小文字の 16 進。BMP の外はサロゲートの組）にする（0x7F も逃がす）。
fn write_string(out: &mut String, text: &str, ensure_ascii: bool) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c if ensure_ascii && !(' '..='~').contains(&c) => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// 小数を JSON の値にする。NaN と無限大は `None`（starlette の `JSONResponse` は `allow_nan=False` なので、Python は
/// `ValueError` で 500 にする。呼ぶ側が同じ失敗にする）。
pub fn finite_float(value: f64) -> Option<Value> {
    Number::from_f64(value).map(Value::Number)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// 既定の書き方は ASCII 以外を小文字の \u に、詰めた書き方はそのまま残すこと（0x7F は既定だけ逃がす）。
    #[test]
    fn json_is_dumped_like_python() {
        let value = json!({"a": [1, -2, 1.0, true, null], "テ😀": "x\"\\\n\u{7f}\u{1}"});
        assert_eq!(
            dumps(&value, DEFAULT),
            r#"{"a": [1, -2, 1.0, true, null], "\u30c6\ud83d\ude00": "x\"\\\n\u007f\u0001"}"#
        );
        assert_eq!(
            dumps(&value, COMPACT),
            "{\"a\":[1,-2,1.0,true,null],\"テ😀\":\"x\\\"\\\\\\n\u{7f}\\u0001\"}"
        );
        assert_eq!(dumps(&json!({}), DEFAULT), "{}");
        assert_eq!(dumps(&json!([]), COMPACT), "[]");
    }

    /// 小数は Python の repr（`1e-05`・`10.0`・`0.30000000000000004`）、整数は桁のまま、鍵は入れた順に書くこと。
    #[test]
    fn numbers_and_key_order_follow_python() {
        let value =
            json!({"z": 1e-05, "a": 10.0, "m": 0.30000000000000004, "big": u64::MAX, "neg": -7});
        assert_eq!(
            dumps(&value, COMPACT),
            r#"{"z":1e-05,"a":10.0,"m":0.30000000000000004,"big":18446744073709551615,"neg":-7}"#
        );
        assert_eq!(finite_float(21345.6789), Some(json!(21345.6789)));
        assert_eq!(finite_float(f64::NAN), None);
        assert_eq!(finite_float(f64::INFINITY), None);
    }
}
