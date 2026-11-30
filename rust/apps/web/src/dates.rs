//! 日付。pydantic 2 の `date` の読み方（問い合わせの文字 → 日付。lax）と、Python の `date` の範囲・書き方。計画の 3.。
//!
//! `/api/prices/history` の `start`・`end`（`Query(default=None)` の `date | None`）は、pydantic-core の
//! `DateValidator` が読む。pydantic-core は Rust で書かれていて、文字の読み方は speedate（同じく Rust）に任せている。
//! ここはその写し（記憶から書き、基準 `prices_history` の date の例で確かめた。食い違ったのは 2 つで、`+` の付いた数を
//! UNIX 時刻として読むことと、年 0 が 500 ではなく 422 になること。どちらも基準に合わせて直した）:
//!
//! 1. 日付として読む（speedate の `Date::parse_bytes`）: ちょうど `YYYY-MM-DD` の 10 バイト（月と日の範囲を確かめ、
//!    うるう年も見る）。読めなければ、符号（`-` か `+`）つきの 10 進の整数を UNIX 時刻として読み、ちょうど 0 時なら
//!    その日付（絶対値が 2×10^10 を超える数はミリ秒として読む）
//! 2. 読めなければ（lax なので）日時として読み直す（`DateTime::parse_bytes`。`YYYY-MM-DD`＋区切り〔`T`・`t`・空白・
//!    `_`〕＋`HH:MM[:SS[.ffffff]]`＋時差、か、整数・小数の UNIX 時刻）。読めて、時刻がちょうど 0 時ならその日付
//!    （時差は見ない）。0 時でなければ `date_from_datetime_inexact`
//! 3. どちらでも読めなければ、日時として読んだときの誤り（`date_from_datetime_parsing`。文は speedate の誤りの説明）
//!
//! 前後の空白は落とさない（pydantic は文字のまま speedate に渡す）。年は 4 桁（0000〜9999）。年 0 は Python の
//! `date` にできないので、呼ぶ側が断る（[`crate::params::date_value`]。pydantic は `date_parsing` の 422 にする）。
//!
//! Python の `date - timedelta(days=n)` は 0001-01-01 より前になると `OverflowError`。chrono はもっと前の日付も
//! 持てるので、[`minus_days`] が同じ範囲で断る。

use chrono::{Datelike, NaiveDate, TimeDelta};

use crate::errors::Crash;

/// 絶対値がこれを超える UNIX 時刻はミリ秒として読む（speedate の `MS_WATERSHED`）。
const MS_WATERSHED: i64 = 20_000_000_000;
/// 0000-01-01T00:00:00Z の UNIX 時刻（speedate が読める下限）。
const UNIX_0000: i64 = -62_167_219_200;
/// 9999-12-31T23:59:59Z の UNIX 時刻（speedate が読める上限）。
const UNIX_9999: i64 = 253_402_300_799;
/// 1970-01-01 の `num_days_from_ce`（chrono の数え方。0001-01-01 が 1）。
const UNIX_EPOCH_FROM_CE: i64 = 719_163;
/// 1 日の秒数。
const DAY_SECONDS: i64 = 86_400;

/// speedate の読めなかった理由（`ParseError`。pydantic の文には [`ParseError::documentation`] が入る）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// 短すぎる。
    TooShort,
    /// 終わりのあとに余計な文字がある。
    ExtraCharacters,
    /// 日付と時刻の区切りが違う。
    InvalidCharDateTimeSep,
    /// 日付の区切りが `-` でない。
    InvalidCharDateSep,
    /// 年が数字でない。
    InvalidCharYear,
    /// 月が数字でない。
    InvalidCharMonth,
    /// 日が数字でない。
    InvalidCharDay,
    /// 時刻の区切りが `:` でない。
    InvalidCharTimeSep,
    /// 時が数字でない。
    InvalidCharHour,
    /// 分が数字でない。
    InvalidCharMinute,
    /// 秒が数字でない。
    InvalidCharSecond,
    /// 時差の符号が違う。
    InvalidCharTzSign,
    /// 時差の時が数字でない。
    InvalidCharTzHour,
    /// 時差の分が数字でない。
    InvalidCharTzMinute,
    /// 月が 1〜12 の外。
    OutOfRangeMonth,
    /// 日がその月の外。
    OutOfRangeDay,
    /// 時が 0〜23 の外。
    OutOfRangeHour,
    /// 分が 0〜59 の外。
    OutOfRangeMinute,
    /// 秒が 0〜59 の外。
    OutOfRangeSecond,
    /// 時差の分が 0〜59 の外。
    OutOfRangeTzMinute,
    /// 秒の小数点のあとに数字が無い。
    SecondFractionMissing,
    /// UNIX 時刻がちょうど 0 時でない（日付として読むときだけ。日時として読み直すので文には出ない）。
    DateNotExact,
    /// UNIX 時刻が 0000 年より前。
    DateTooSmall,
    /// UNIX 時刻が 9999 年より後。
    DateTooLarge,
    /// 秒の繰り上がりが溢れた。
    TimeTooLarge,
}

impl ParseError {
    /// speedate の誤りの説明（`get_documentation()`。pydantic の文の `{error}` に入る）。
    pub fn documentation(self) -> &'static str {
        match self {
            Self::TooShort => "input is too short",
            Self::ExtraCharacters => "unexpected extra characters at the end of the input",
            Self::InvalidCharDateTimeSep => {
                "invalid datetime separator, expected `T`, `t`, `_` or space"
            }
            Self::InvalidCharDateSep => "invalid date separator, expected `-`",
            Self::InvalidCharYear => "invalid character in year",
            Self::InvalidCharMonth => "invalid character in month",
            Self::InvalidCharDay => "invalid character in day",
            Self::InvalidCharTimeSep => "invalid time separator, expected `:`",
            Self::InvalidCharHour => "invalid character in hour",
            Self::InvalidCharMinute => "invalid character in minute",
            Self::InvalidCharSecond => "invalid character in second",
            Self::InvalidCharTzSign => "invalid timezone sign",
            Self::InvalidCharTzHour => "invalid timezone hour",
            Self::InvalidCharTzMinute => "invalid timezone minute",
            Self::OutOfRangeMonth => "month value is outside expected range of 1-12",
            Self::OutOfRangeDay => "day value is outside expected range",
            Self::OutOfRangeHour => "hour value is outside expected range of 0-23",
            Self::OutOfRangeMinute => "minute value is outside expected range of 0-59",
            Self::OutOfRangeSecond => "second value is outside expected range of 0-59",
            Self::OutOfRangeTzMinute => "timezone minute value is outside expected range of 0-59",
            Self::SecondFractionMissing => "seconds fraction value is missing",
            Self::DateNotExact => "timestamp is not an exact date",
            Self::DateTooSmall => "dates before 0000 are not supported as unix timestamps",
            Self::DateTooLarge => "dates after 9999 are not supported as unix timestamps",
            Self::TimeTooLarge => "numeric times may not exceed 86,399 seconds",
        }
    }
}

/// 日付として読めなかった理由（pydantic の誤りの種類）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateError {
    /// `date_from_datetime_parsing`（日時としても読めない。理由は日時として読んだときのもの）。
    Parsing(ParseError),
    /// `date_from_datetime_inexact`（日時としては読めたが、0 時ちょうどでない）。
    Inexact,
}

/// 日時として読んだもの（日付と、時刻が 0 時ちょうどか）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DateTimeParts {
    date: NaiveDate,
    midnight: bool,
}

/// `at` の 1 バイトを数字として読む（speedate の `get_digit!`。無いか数字でなければ `error`）。
fn digit(bytes: &[u8], at: usize, error: ParseError) -> Result<u8, ParseError> {
    match bytes.get(at) {
        Some(byte) if byte.is_ascii_digit() => Ok(byte - b'0'),
        _ => Err(error),
    }
}

/// 2 桁の数（`at` と `at + 1`）。
fn two_digits(bytes: &[u8], at: usize, error: ParseError) -> Result<u8, ParseError> {
    Ok(digit(bytes, at, error)? * 10 + digit(bytes, at + 1, error)?)
}

/// 先頭の 10 バイトを `YYYY-MM-DD` として読む（speedate の `Date::parse_bytes_partial`）。
fn date_partial(bytes: &[u8]) -> Result<NaiveDate, ParseError> {
    if bytes.len() < 10 {
        return Err(ParseError::TooShort);
    }
    let mut year: u16 = 0;
    for at in 0..4 {
        year = year * 10 + u16::from(digit(bytes, at, ParseError::InvalidCharYear)?);
    }
    if bytes[4] != b'-' {
        return Err(ParseError::InvalidCharDateSep);
    }
    let month = two_digits(bytes, 5, ParseError::InvalidCharMonth)?;
    if bytes[7] != b'-' {
        return Err(ParseError::InvalidCharDateSep);
    }
    let day = two_digits(bytes, 8, ParseError::InvalidCharDay)?;
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let max_days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return Err(ParseError::OutOfRangeMonth),
    };
    if !(1..=max_days).contains(&day) {
        return Err(ParseError::OutOfRangeDay);
    }
    NaiveDate::from_ymd_opt(i32::from(year), u32::from(month), u32::from(day))
        .ok_or(ParseError::OutOfRangeDay)
}

/// 符号（`-` か `+`）つきの 10 進の整数（speedate の `int_parse_bytes`。空白・`_` は読まない。溢れたら読まない）。
/// `+` も読むことは、基準の `end=+86400`（1970-01-02 として受ける）で分かった。
fn int_parse_bytes(bytes: &[u8]) -> Option<i64> {
    let (negative, first, rest) = match bytes {
        [b'-', first, rest @ ..] => (true, *first, rest),
        [b'+', first, rest @ ..] | [first, rest @ ..] => (false, *first, rest),
        [] => return None,
    };
    if !first.is_ascii_digit() {
        return None;
    }
    let mut value = i64::from(first - b'0');
    for byte in rest {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(i64::from(byte - b'0'))?;
    }
    Some(if negative { -value } else { value })
}

/// speedate の `float_parse_bytes` の答え。
#[derive(Clone, Copy, Debug, PartialEq)]
enum IntFloat {
    Int(i64),
    Float(f64),
    Err,
}

/// 整数か、小数点つきの数（speedate の `float_parse_bytes`。符号は `-` か `+`。指数は読まない。小数の部分は 1 桁ずつ
/// 足す）。
fn float_parse_bytes(bytes: &[u8]) -> IntFloat {
    let (negative, first, rest) = match bytes {
        [b'-', first, rest @ ..] => (true, *first, rest),
        [b'+', first, rest @ ..] | [first, rest @ ..] => (false, *first, rest),
        [] => return IntFloat::Err,
    };
    if !first.is_ascii_digit() {
        return IntFloat::Err;
    }
    let mut whole = i64::from(first - b'0');
    let mut dot = None;
    for (index, byte) in rest.iter().enumerate() {
        match byte {
            b'0'..=b'9' => {
                let next = whole
                    .checked_mul(10)
                    .and_then(|value| value.checked_add(i64::from(byte - b'0')));
                let Some(next) = next else {
                    return IntFloat::Err;
                };
                whole = next;
            }
            b'.' => {
                dot = Some(index);
                break;
            }
            _ => return IntFloat::Err,
        }
    }
    let Some(dot) = dot else {
        return IntFloat::Int(if negative { -whole } else { whole });
    };
    let mut value = whole as f64;
    let mut divisor = 10.0_f64;
    for byte in &rest[dot + 1..] {
        if !byte.is_ascii_digit() {
            return IntFloat::Err;
        }
        value += f64::from(byte - b'0') / divisor;
        divisor *= 10.0;
    }
    IntFloat::Float(if negative { -value } else { value })
}

/// 秒とマイクロ秒に分ける（speedate の `timestamp_watershed`。絶対値が 2×10^10 を超えればミリ秒として読む）。
fn timestamp_watershed(timestamp: i64) -> Result<(i64, u32), ParseError> {
    let magnitude = timestamp.checked_abs().ok_or(ParseError::DateTooSmall)?;
    if magnitude <= MS_WATERSHED {
        return Ok((timestamp, 0));
    }
    let mut seconds = timestamp / 1_000;
    let mut micros = (timestamp % 1_000) * 1_000;
    if micros < 0 {
        seconds -= 1;
        micros += 1_000_000;
    }
    Ok((seconds, u32::try_from(micros).unwrap_or(0)))
}

/// UNIX 時刻（秒）の日付（speedate の `Date::from_timestamp_calc`。0000〜9999 年の外は断る）。
fn date_from_seconds(seconds: i64) -> Result<NaiveDate, ParseError> {
    if seconds < UNIX_0000 {
        return Err(ParseError::DateTooSmall);
    }
    if seconds > UNIX_9999 {
        return Err(ParseError::DateTooLarge);
    }
    let days = seconds.div_euclid(DAY_SECONDS) + UNIX_EPOCH_FROM_CE;
    i32::try_from(days)
        .ok()
        .and_then(NaiveDate::from_num_days_from_ce_opt)
        .ok_or(ParseError::DateTooLarge)
}

/// UNIX 時刻を日付として読む（speedate の `Date::from_timestamp(…, require_exact=true)`）。
fn date_from_timestamp(timestamp: i64) -> Result<NaiveDate, ParseError> {
    let (seconds, _) = timestamp_watershed(timestamp)?;
    let date = date_from_seconds(seconds)?;
    if seconds.rem_euclid(DAY_SECONDS) != 0 {
        return Err(ParseError::DateNotExact);
    }
    Ok(date)
}

/// 日付として読む（speedate の `Date::parse_bytes`）。
fn parse_date_bytes(bytes: &[u8]) -> Result<NaiveDate, ParseError> {
    let strict = date_partial(bytes).and_then(|date| {
        if bytes.len() > 10 {
            Err(ParseError::ExtraCharacters)
        } else {
            Ok(date)
        }
    });
    match strict {
        Ok(date) => Ok(date),
        Err(error) => match int_parse_bytes(bytes) {
            Some(timestamp) => date_from_timestamp(timestamp),
            None => Err(error),
        },
    }
}

/// UNIX 時刻を日時として読む（speedate の `DateTime::from_timestamp_with_config`。時差は見ない）。
fn datetime_from_timestamp(timestamp: i64, micros: u32) -> Result<DateTimeParts, ParseError> {
    let (mut seconds, extra) = timestamp_watershed(timestamp)?;
    let mut micros = micros.checked_add(extra).ok_or(ParseError::TimeTooLarge)?;
    if micros >= 1_000_000 {
        seconds = seconds.checked_add(1).ok_or(ParseError::TimeTooLarge)?;
        micros -= 1_000_000;
    }
    let date = date_from_seconds(seconds)?;
    let midnight = seconds.rem_euclid(DAY_SECONDS) == 0 && micros == 0;
    Ok(DateTimeParts { date, midnight })
}

/// `offset` から時刻と時差を読み、0 時ちょうどかを返す（speedate の `Time::parse_bytes_offset`）。
fn time_is_midnight(bytes: &[u8], offset: usize) -> Result<bool, ParseError> {
    if bytes.len().saturating_sub(offset) < 5 {
        return Err(ParseError::TooShort);
    }
    let hour = two_digits(bytes, offset, ParseError::InvalidCharHour)?;
    if bytes[offset + 2] != b':' {
        return Err(ParseError::InvalidCharTimeSep);
    }
    let minute = two_digits(bytes, offset + 3, ParseError::InvalidCharMinute)?;
    if hour > 23 {
        return Err(ParseError::OutOfRangeHour);
    }
    if minute > 59 {
        return Err(ParseError::OutOfRangeMinute);
    }
    let mut position = offset + 5;
    let mut second = 0;
    let mut micros: u32 = 0;
    if bytes.get(position) == Some(&b':') {
        second = two_digits(bytes, position + 1, ParseError::InvalidCharSecond)?;
        if second > 59 {
            return Err(ParseError::OutOfRangeSecond);
        }
        position += 3;
        if matches!(bytes.get(position), Some(b'.' | b',')) {
            position += 1;
            let mut count = 0;
            while let Some(byte) = bytes.get(position + count).filter(|b| b.is_ascii_digit()) {
                // 7 桁目からは捨てる（pydantic は日時から日付を作るとき、細かすぎる小数を切り捨てる設定で読む）。
                if count < 6 {
                    micros = micros * 10 + u32::from(byte - b'0');
                }
                count += 1;
            }
            if count == 0 {
                return Err(ParseError::SecondFractionMissing);
            }
            position += count;
        }
    }
    position = timezone_end(bytes, position)?;
    if bytes.len() > position {
        return Err(ParseError::ExtraCharacters);
    }
    Ok(hour == 0 && minute == 0 && second == 0 && micros == 0)
}

/// 時差（`Z`・`z`・`±HH:MM`・`±HHMM`・`±HH`。`−`〔U+2212〕も負の符号）を読み、そのあとの位置を返す。
fn timezone_end(bytes: &[u8], position: usize) -> Result<usize, ParseError> {
    let Some(&sign) = bytes.get(position) else {
        return Ok(position);
    };
    let mut at = position;
    match sign {
        b'Z' | b'z' => return Ok(position + 1),
        b'+' | b'-' => {}
        0xE2 => {
            if bytes.get(at..at + 3) != Some(&[0xE2, 0x88, 0x92][..]) {
                return Err(ParseError::InvalidCharTzSign);
            }
            at += 2;
        }
        _ => return Err(ParseError::InvalidCharTzSign),
    }
    two_digits(bytes, at + 1, ParseError::InvalidCharTzHour)?;
    let minute_at = match bytes.get(at + 3) {
        Some(b':') => at + 4,
        Some(byte) if byte.is_ascii_digit() => at + 3,
        _ => return Ok(at + 3),
    };
    let minute = two_digits(bytes, minute_at, ParseError::InvalidCharTzMinute)?;
    if minute > 59 {
        return Err(ParseError::OutOfRangeTzMinute);
    }
    Ok(minute_at + 2)
}

/// `YYYY-MM-DD`＋区切り＋時刻として読む（speedate の `DateTime::parse_bytes_rfc3339_with_config`）。
fn datetime_rfc3339(bytes: &[u8]) -> Result<DateTimeParts, ParseError> {
    let date = date_partial(bytes)?;
    if !matches!(bytes.get(10), Some(b'T' | b't' | b' ' | b'_')) {
        return Err(ParseError::InvalidCharDateTimeSep);
    }
    let midnight = time_is_midnight(bytes, 11)?;
    Ok(DateTimeParts { date, midnight })
}

/// 日時として読む（speedate の `DateTime::parse_bytes_with_config`。読めなければ整数・小数の UNIX 時刻）。
fn parse_datetime_bytes(bytes: &[u8]) -> Result<DateTimeParts, ParseError> {
    match datetime_rfc3339(bytes) {
        Ok(parts) => Ok(parts),
        Err(error) => match float_parse_bytes(bytes) {
            IntFloat::Int(timestamp) => datetime_from_timestamp(timestamp, 0),
            IntFloat::Float(timestamp) => {
                let micros = (timestamp.fract() * 1_000_000_f64).round() as u32;
                datetime_from_timestamp(timestamp.floor() as i64, micros)
            }
            IntFloat::Err => Err(error),
        },
    }
}

/// pydantic の lax な `date` の読み方（モジュールの説明）。年 0 の日付もそのまま返す。
pub fn parse_date(text: &str) -> Result<NaiveDate, DateError> {
    let bytes = text.as_bytes();
    if let Ok(date) = parse_date_bytes(bytes) {
        return Ok(date);
    }
    match parse_datetime_bytes(bytes) {
        Ok(parts) if parts.midnight => Ok(parts.date),
        Ok(_) => Err(DateError::Inexact),
        Err(error) => Err(DateError::Parsing(error)),
    }
}

/// Python の `date` が持てる日付か（1〜9999 年）。
pub fn in_python_range(date: NaiveDate) -> bool {
    (1..=9999).contains(&date.year())
}

/// Python の `date - timedelta(days=days)`（0001-01-01 より前、9999-12-31 より後なら `OverflowError`）。
pub fn minus_days(date: NaiveDate, days: i64) -> Result<NaiveDate, Crash> {
    TimeDelta::try_days(days)
        .and_then(|delta| date.checked_sub_signed(delta))
        .filter(|result| in_python_range(*result))
        .ok_or_else(|| Crash::new("OverflowError", "date value out of range"))
}

/// Python の `date.isoformat()`（年は 4 桁まで 0 で埋める）。
pub fn iso(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    fn refused(text: &str) -> ParseError {
        match parse_date(text) {
            Err(DateError::Parsing(error)) => error,
            other => panic!("{text:?} は読めない誤りになるはず: {other:?}"),
        }
    }

    /// `YYYY-MM-DD` と、0 時ちょうどの日時（区切り 4 通り・秒・小数・時差）を読むこと。
    #[test]
    fn dates_and_midnights_are_read() {
        for (text, want) in [
            ("2026-11-28", "2026-11-28"),
            ("2024-02-29", "2024-02-29"),
            ("2000-02-29", "2000-02-29"),
            ("0001-01-01", "0001-01-01"),
            ("9999-12-31", "9999-12-31"),
            ("2026-11-01T00:00", "2026-11-01"),
            ("2026-11-01t00:00:00", "2026-11-01"),
            ("2026-11-01 00:00:00.000", "2026-11-01"),
            ("2026-11-01_00:00:00,0000001", "2026-11-01"),
            ("2026-11-01T00:00:00Z", "2026-11-01"),
            ("2026-11-01T00:00:00+09:00", "2026-11-01"),
            ("2026-11-01T00:00-0930", "2026-11-01"),
            ("2026-11-01T00:00+09", "2026-11-01"),
        ] {
            assert_eq!(parse_date(text), Ok(day(want)), "{text:?}");
        }
    }

    /// UNIX 時刻（整数はそのまま、0 時ちょうどだけ。小数は日時として読み直す。大きい数はミリ秒）。
    #[test]
    fn unix_timestamps_are_read_like_speedate() {
        for (text, want) in [
            ("0", "1970-01-01"),
            ("-0", "1970-01-01"),
            ("86400", "1970-01-02"),
            ("+86400", "1970-01-02"),
            ("+0", "1970-01-01"),
            ("+86400.0", "1970-01-02"),
            ("-86400", "1969-12-31"),
            ("1764547200", "2025-12-01"),
            ("86400.0", "1970-01-02"),
            ("86400.", "1970-01-02"),
            ("1764547200000", "2025-12-01"),
        ] {
            assert_eq!(parse_date(text), Ok(day(want)), "{text:?}");
        }
        for text in [
            "20261101",
            "86400.5",
            "1",
            "2026-11-01T09:30:00",
            "2026-11-01T00:00:01",
            "2026-11-01T00:00:00.5",
        ] {
            assert_eq!(parse_date(text), Err(DateError::Inexact), "{text:?}");
        }
        // 符号だけ・符号が 2 つ・符号のあとが数字でないものは、数として読まない。
        for text in ["+", "-", "++1", "+-1", "+ 1", "+a"] {
            assert_eq!(refused(text), ParseError::TooShort, "{text:?}");
        }
        assert_eq!(parse_date("+86400.5"), Err(DateError::Inexact));
        assert_eq!(refused("1e5"), ParseError::TooShort);
        assert_eq!(refused("99999999999999999"), ParseError::DateTooLarge);
    }

    /// 読めない形は、日時として読んだときの理由になること。
    #[test]
    fn refusals_come_from_the_datetime_reading() {
        for (text, want) in [
            ("", ParseError::TooShort),
            ("abc", ParseError::TooShort),
            ("2026-11-1", ParseError::TooShort),
            ("abcdefghij", ParseError::InvalidCharYear),
            (" 2026-11-01", ParseError::InvalidCharYear),
            ("2026/11/01", ParseError::InvalidCharDateSep),
            ("2026-1a-01", ParseError::InvalidCharMonth),
            ("2026-11-0a", ParseError::InvalidCharDay),
            ("2026-13-01", ParseError::OutOfRangeMonth),
            ("2026-00-01", ParseError::OutOfRangeMonth),
            ("2026-02-29", ParseError::OutOfRangeDay),
            ("2100-02-29", ParseError::OutOfRangeDay),
            ("2026-11-31", ParseError::OutOfRangeDay),
            ("2026-11-00", ParseError::OutOfRangeDay),
            ("2026-11-01x", ParseError::InvalidCharDateTimeSep),
            ("2026-11-01T", ParseError::TooShort),
            ("2026-11-01 ", ParseError::TooShort),
            ("2026-11-01T25:00", ParseError::OutOfRangeHour),
            ("2026-11-01T00:60", ParseError::OutOfRangeMinute),
            ("2026-11-01T00-00", ParseError::InvalidCharTimeSep),
            ("2026-11-01T0a:00", ParseError::InvalidCharHour),
            ("2026-11-01T00:0a", ParseError::InvalidCharMinute),
            ("2026-11-01T00:00:6", ParseError::InvalidCharSecond),
            ("2026-11-01T00:00:60", ParseError::OutOfRangeSecond),
            ("2026-11-01T00:00:00.", ParseError::SecondFractionMissing),
            ("2026-11-01T00:00:00x", ParseError::InvalidCharTzSign),
            ("2026-11-01T00:00:00+0x", ParseError::InvalidCharTzHour),
            ("2026-11-01T00:00:00+09:6", ParseError::InvalidCharTzMinute),
            ("2026-11-01T00:00:00+09:60", ParseError::OutOfRangeTzMinute),
            ("2026-11-01T00:00:00Zx", ParseError::ExtraCharacters),
            ("2026-11-01T00:00:00+09:00x", ParseError::ExtraCharacters),
        ] {
            assert_eq!(refused(text), want, "{text:?}");
        }
    }

    /// 年 0 は読める（Python の date にできないかは呼ぶ側が決める）。Python の範囲と引き算の溢れ。
    #[test]
    fn python_date_range_is_kept() {
        let zero = parse_date("0000-01-01").unwrap();
        assert!(!in_python_range(zero));
        assert!(in_python_range(day("0001-01-01")));
        assert_eq!(
            minus_days(day("2026-11-28"), 364).unwrap(),
            day("2025-11-29")
        );
        assert_eq!(
            minus_days(day("2026-11-28"), 3649).unwrap(),
            day("2016-12-01")
        );
        assert_eq!(
            minus_days(day("2026-11-28"), -1).unwrap(),
            day("2026-11-29")
        );
        assert_eq!(minus_days(day("0001-01-02"), 1).unwrap(), day("0001-01-01"));
        let overflow = minus_days(day("0001-01-01"), 1).unwrap_err();
        assert_eq!(overflow.kind, "OverflowError");
        assert_eq!(overflow.message, "date value out of range");
        assert_eq!(iso(day("0010-01-04")), "0010-01-04");
        assert_eq!(iso(day("2026-11-28")), "2026-11-28");
    }
}
