//! 1 つのセルを JSON にする。Python の `webapp_admin/api/sql.py` の `_cell`・`_clip` と、そこで使う Python の値の
//! 書き方（`Decimal` の `str()`・`datetime` の `isoformat()`・`timedelta` の `str()`・`UUID` の `str()`）。
//!
//! Postgres から読んだ値は、asyncpg が作る Python の値と同じものを [`PyValue`] で持つ（読み方は [`super::types`]）。
//! `_cell` は値の種類ごとに:
//!
//! | 値 | JSON |
//! |---|---|
//! | `None`・真偽・整数 | そのまま（2^53 を超える整数は、出口の [`crate::jsonsafe`] が文字にする） |
//! | 文字 | 4000 文字を超えたら切って `…` を足す（[`clip`]） |
//! | 小数 | 有限ならそのまま、`NaN`・`Infinity`・`-Infinity` は文字（psql と同じ綴り） |
//! | `Decimal`・日時・`timedelta`・`UUID` | Python の文字の形（[`PyValue::Text`]。切らない） |
//! | バイト列 | `\x` ＋ 先頭 2000 バイトの 16 進（超えたら `…`） |
//! | 並び・タプル | 1 つずつ同じに |
//! | 辞書 | 鍵は `str()`、値は同じに |
//! | ほか | `str()` を切ったもの（[`PyValue::Object`]。`ipaddress` など） |

use serde_json::{Map, Number, Value};

/// 1 セルの表示の上限（文字。`MAX_CELL_CHARS`）。
pub const MAX_CELL_CHARS: usize = 4_000;

/// asyncpg が返す Python の値（`_cell` が見分ける種類ごと）。
#[derive(Clone, Debug, PartialEq)]
pub enum PyValue {
    /// `None`。
    None,
    /// `bool`。
    Bool(bool),
    /// `int`。
    Int(i128),
    /// `float`。
    Float(f64),
    /// `str`（切る）。
    Str(String),
    /// `Decimal`・`datetime`・`date`・`time`・`timedelta`・`UUID` を、Python の `str()`・`isoformat()` にしたもの
    /// （切らない）。
    Text(String),
    /// `bytes`。
    Bytes(Vec<u8>),
    /// `list`・`tuple`。
    List(Vec<PyValue>),
    /// `dict`（鍵は `str()` したもの。入れた順）。
    Dict(Vec<(String, PyValue)>),
    /// ほかの Python の値の `str()`（切る）。
    Object(String),
}

/// `_clip`。4000 文字を超えたら、先頭の 4000 文字に `…` を足す。
pub fn clip(text: &str) -> String {
    if text.chars().count() <= MAX_CELL_CHARS {
        return text.to_string();
    }
    let mut out: String = text.chars().take(MAX_CELL_CHARS).collect();
    out.push('…');
    out
}

/// 整数を JSON に（64 ビットに収まらないものは 10 進の文字。2^53 を超えるので、どのみち文字になる）。
fn int_json(value: i128) -> Value {
    if let Ok(small) = i64::try_from(value) {
        return Value::from(small);
    }
    if let Ok(big) = u64::try_from(value) {
        return Value::from(big);
    }
    Value::String(value.to_string())
}

/// 小数を JSON に（`NaN`・`Infinity`・`-Infinity` は文字）。
fn float_json(value: f64) -> Value {
    if value.is_nan() {
        return Value::String("NaN".to_string());
    }
    if value.is_infinite() {
        let text = if value > 0.0 { "Infinity" } else { "-Infinity" };
        return Value::String(text.to_string());
    }
    Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// `bytes.hex()`（小文字）。
pub fn hex(bytes: &[u8]) -> String {
    crate::secret::hex_lower(bytes)
}

/// `_cell(value)`。
pub fn cell(value: &PyValue) -> Value {
    match value {
        PyValue::None => Value::Null,
        PyValue::Bool(flag) => Value::Bool(*flag),
        PyValue::Int(number) => int_json(*number),
        PyValue::Float(number) => float_json(*number),
        PyValue::Str(text) | PyValue::Object(text) => Value::String(clip(text)),
        PyValue::Text(text) => Value::String(text.clone()),
        PyValue::Bytes(raw) => {
            let head = &raw[..raw.len().min(MAX_CELL_CHARS / 2)];
            let more = if raw.len() * 2 > MAX_CELL_CHARS {
                "…"
            } else {
                ""
            };
            Value::String(format!("\\x{}{more}", hex(head)))
        }
        PyValue::List(items) => Value::Array(items.iter().map(cell).collect()),
        PyValue::Dict(pairs) => {
            let mut map = Map::new();
            for (key, item) in pairs {
                map.insert(key.clone(), cell(item));
            }
            Value::Object(map)
        }
    }
}

/// Python の `Decimal` の中身（符号・係数の数字・指数）。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Decimal {
    /// 有限の数。
    Finite {
        /// 負か。
        negative: bool,
        /// 係数（前の 0 を落とした 10 進の数字。0 なら `"0"`）。
        digits: String,
        /// 指数。
        exponent: i64,
    },
    /// `NaN`・`Infinity`・`-Infinity` など（`str()` そのもの）。
    Special(String),
}

/// `Decimal(text)` の読み方（`[+-]` 数字 `[.数字]` `[e[+-]数字]`、または `NaN`・`Infinity`・`Inf`）。読めなければ `None`。
fn parse_decimal(text: &str) -> Option<Decimal> {
    let text = text.trim();
    let (negative, body) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let sign = if negative { "-" } else { "" };
    let lower = body.to_ascii_lowercase();
    if lower == "inf" || lower == "infinity" {
        return Some(Decimal::Special(format!("{sign}Infinity")));
    }
    if lower == "nan" {
        return Some(Decimal::Special(format!("{sign}NaN")));
    }
    let (mantissa, exponent) = match lower.find('e') {
        Some(at) => (&lower[..at], lower[at + 1..].parse::<i64>().ok()?),
        None => (lower.as_str(), 0),
    };
    let (whole, fraction) = match mantissa.find('.') {
        Some(at) => (&mantissa[..at], &mantissa[at + 1..]),
        None => (mantissa, ""),
    };
    let all_digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    if (whole.is_empty() && fraction.is_empty()) || !all_digits(whole) || !all_digits(fraction) {
        return None;
    }
    let joined = format!("{whole}{fraction}");
    let trimmed = joined.trim_start_matches('0');
    let digits = if trimmed.is_empty() { "0" } else { trimmed };
    let fraction_len = i64::try_from(fraction.len()).ok()?;
    Some(Decimal::Finite {
        negative,
        digits: digits.to_string(),
        exponent: exponent - fraction_len,
    })
}

/// `str(Decimal)`（`Decimal.__str__`。`to_sci_string`）。
fn decimal_text(value: &Decimal) -> String {
    let (negative, digits, exponent) = match value {
        Decimal::Special(text) => return text.clone(),
        Decimal::Finite {
            negative,
            digits,
            exponent,
        } => (*negative, digits.as_str(), *exponent),
    };
    let sign = if negative { "-" } else { "" };
    let count = i64::try_from(digits.len()).unwrap_or(i64::MAX);
    let left_digits = exponent + count;
    let dot_place = if exponent <= 0 && left_digits > -6 {
        left_digits
    } else {
        1
    };
    let (int_part, frac_part) = if dot_place <= 0 {
        let zeros = "0".repeat(usize::try_from(-dot_place).unwrap_or(0));
        ("0".to_string(), format!(".{zeros}{digits}"))
    } else if dot_place >= count {
        let zeros = "0".repeat(usize::try_from(dot_place - count).unwrap_or(0));
        (format!("{digits}{zeros}"), String::new())
    } else {
        let at = usize::try_from(dot_place).unwrap_or(0);
        (digits[..at].to_string(), format!(".{}", &digits[at..]))
    };
    let exp = if left_digits == dot_place {
        String::new()
    } else {
        format!("E{:+}", left_digits - dot_place)
    };
    format!("{sign}{int_part}{frac_part}{exp}")
}

/// `str(Decimal(text))`。読めなければ `None`（Python の `InvalidOperation`）。
pub fn python_decimal_str(text: &str) -> Option<String> {
    parse_decimal(text).map(|value| decimal_text(&value))
}

/// 時差（秒。UTC から東が正）を `isoformat()` の形にする（`+09:00`。秒があれば `+00:00:30`）。
pub fn utc_offset_text(seconds: i64) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let total = seconds.unsigned_abs();
    let (hours, rest) = (total / 3600, total % 3600);
    let (minutes, secs) = (rest / 60, rest % 60);
    if secs == 0 {
        format!("{sign}{hours:02}:{minutes:02}")
    } else {
        format!("{sign}{hours:02}:{minutes:02}:{secs:02}")
    }
}

/// `date.isoformat()`。
pub fn date_text(year: i32, month: u32, day: u32) -> String {
    format!("{year:04}-{month:02}-{day:02}")
}

/// `time.isoformat()`（マイクロ秒が 0 なら書かない。`offset` は時差の秒）。
pub fn time_text(hour: u32, minute: u32, second: u32, micro: u32, offset: Option<i64>) -> String {
    let mut text = format!("{hour:02}:{minute:02}:{second:02}");
    if micro != 0 {
        text.push_str(&format!(".{micro:06}"));
    }
    if let Some(offset) = offset {
        text.push_str(&utc_offset_text(offset));
    }
    text
}

/// `timedelta` の範囲（`timedelta.max.days`）。
pub const MAX_TIMEDELTA_DAYS: i128 = 999_999_999;

/// `str(timedelta(microseconds=total))`。日の数が範囲の外なら `None`（Python の `OverflowError`）。
pub fn timedelta_text(total_micros: i128) -> Option<String> {
    let per_day: i128 = 86_400 * 1_000_000;
    let days = total_micros.div_euclid(per_day);
    if days.abs() > MAX_TIMEDELTA_DAYS {
        return None;
    }
    let rest = total_micros.rem_euclid(per_day);
    let (seconds, micros) = (rest / 1_000_000, rest % 1_000_000);
    let (hours, minutes, secs) = (seconds / 3600, (seconds % 3600) / 60, seconds % 60);
    let mut text = format!("{hours}:{minutes:02}:{secs:02}");
    if days != 0 {
        let plural = if days.abs() != 1 { "s" } else { "" };
        text = format!("{days} day{plural}, {text}");
    }
    if micros != 0 {
        text.push_str(&format!(".{micros:06}"));
    }
    Some(text)
}

/// `str(UUID)`。
pub fn uuid_text(bytes: &[u8; 16]) -> String {
    let h = hex(bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Python のテスト（2026-11-30 に消した tests/test_admin_sql.py の CellConversionTests）と同じ答え。
    #[test]
    fn cells_follow_python() {
        assert_eq!(cell(&PyValue::None), Value::Null);
        assert_eq!(cell(&PyValue::Int(42)), Value::from(42));
        assert_eq!(cell(&PyValue::Float(f64::NAN)), Value::from("NaN"));
        assert_eq!(
            cell(&PyValue::Float(f64::INFINITY)),
            Value::from("Infinity")
        );
        assert_eq!(
            cell(&PyValue::Float(f64::NEG_INFINITY)),
            Value::from("-Infinity")
        );
        assert_eq!(
            cell(&PyValue::Bytes(vec![0, 1, 255])),
            Value::from("\\x0001ff")
        );
        let big = cell(&PyValue::Bytes(vec![0; MAX_CELL_CHARS]));
        assert!(big.as_str().unwrap().ends_with('…'));
        let long = cell(&PyValue::Str("x".repeat(MAX_CELL_CHARS + 1000)));
        assert_eq!(long.as_str().unwrap().chars().count(), MAX_CELL_CHARS + 1);
        assert_eq!(
            cell(&PyValue::Str("short".to_string())),
            Value::from("short")
        );
        assert_eq!(
            cell(&PyValue::Int(1 << 100)),
            Value::from((1_i128 << 100).to_string())
        );
    }

    /// `str(Decimal(...))` が Python と同じ（指数の形になる境目）。
    #[test]
    fn decimals_are_written_like_python() {
        for (text, want) in [
            ("1.50", "1.50"),
            ("0.150e+1", "1.50"),
            ("0.1e+5", "1E+4"),
            ("0.1200e+4", "1200"),
            ("0.001e-4", "1E-7"),
            ("0.0012", "0.0012"),
            ("0e-2", "0.00"),
            ("0e-7", "0E-7"),
            ("0e-0", "0"),
            ("-0.15e+1", "-1.5"),
            ("NaN", "NaN"),
            ("-Infinity", "-Infinity"),
        ] {
            assert_eq!(python_decimal_str(text).as_deref(), Some(want), "{text}");
        }
        assert_eq!(python_decimal_str("abc"), None);
    }

    /// `str(timedelta)` と時差の書き方が Python と同じ。
    #[test]
    fn timedeltas_and_offsets_follow_python() {
        let second = 1_000_000_i128;
        assert_eq!(
            timedelta_text(86_400 * second + 5 * second).as_deref(),
            Some("1 day, 0:00:05")
        );
        assert_eq!(timedelta_text(-second).as_deref(), Some("-1 day, 23:59:59"));
        assert_eq!(
            timedelta_text(2 * 86_400 * second + 1).as_deref(),
            Some("2 days, 0:00:00.000001")
        );
        assert_eq!(timedelta_text(0).as_deref(), Some("0:00:00"));
        assert_eq!(timedelta_text(1_000_000_000 * 86_400 * second), None);
        assert_eq!(utc_offset_text(9 * 3600), "+09:00");
        assert_eq!(utc_offset_text(-(5 * 3600 + 1800)), "-05:30");
        assert_eq!(utc_offset_text(0), "+00:00");
    }
}
