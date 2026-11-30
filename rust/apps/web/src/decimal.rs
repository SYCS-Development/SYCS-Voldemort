//! Python の `decimal.Decimal` のうち、値段の計算が使うもの（計画 4.4）。
//!
//! - 読み方: `Decimal(文字)`（符号・数字・小数点・指数。DB の numeric の文字と、`str(float)`〔repr〕の両方）
//! - 掛け算: 正確に掛けてから、既定の文脈（**有効数字 28 桁・偶数への丸め**）へ丸める。`a * b * c` は左から順に掛け、
//!   掛けるたびに丸める（Python と同じ。正確に掛けて最後に丸めると、`99999999999.9999 × 1.000000000000001` の整数部が
//!   食い違う。基準 `prices_calculate` の `decimal_context_rounds_at_28_digits`）
//! - `int(d)`（0 の方へ切り捨て）、`f"{d:.4f}"`（偶数への丸め）、`str(d)`（Python の `__str__`）、`float(d)`
//!
//! 値段は numeric(18,4)（18 桁）、グラムは float の repr（17 桁まで）、純度は 4 桁なので、掛けたものは 35 桁まで。
//! 仮数は `u128`（38 桁まで）に入る。入らない大きさは [`DecimalError::Overflow`]（呼ぶ側が 500 にする）。

use std::fmt;

/// 既定の文脈の有効数字（Python の `getcontext().prec`）。
pub const PRECISION: u32 = 28;
/// 読める指数の大きさ（Python の既定の文脈の `Emax`。これより大きい指数は Python なら丸めの途中で溢れる）。
const MAX_EXPONENT: i64 = 999_999;

/// 10 進の数（符号・仮数・指数。値は `(-1)^符号 × 仮数 × 10^指数`）。仮数の末尾の 0 も持つ（`7123.0000` は
/// 仮数 71230000・指数 -4。Python も `str()` で `7123.0000` と書く）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decimal {
    negative: bool,
    coefficient: u128,
    exponent: i32,
}

/// 読めない・大きすぎる。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecimalError {
    /// `Decimal(文字)` が読めない（Python の `decimal.InvalidOperation`）。
    Invalid(String),
    /// 仮数か指数が、この写しの扱える大きさを超えた（Python は扱える。実際の値段とグラムでは起きない）。
    Overflow,
}

impl fmt::Display for DecimalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(text) => write!(f, "[<class 'decimal.ConversionSyntax'>]（{text:?}）"),
            Self::Overflow => f.write_str("Decimal の写しが扱える大きさを超えました"),
        }
    }
}

impl std::error::Error for DecimalError {}

/// 桁の数（0 は 1 桁）。
fn digit_count(value: u128) -> u32 {
    value.checked_ilog10().map_or(1, |digits| digits + 1)
}

/// 下の `drop` 桁を落とし、偶数への丸めをする（`ROUND_HALF_EVEN`）。
fn round_half_even(value: u128, drop: u32) -> u128 {
    let Some(divisor) = 10u128.checked_pow(drop) else {
        // 10^39 以上で割る（どの u128 もその半分より小さいので 0 に丸まる）。
        return 0;
    };
    let quotient = value / divisor;
    let remainder = value % divisor;
    let half = divisor / 2;
    if remainder > half || (remainder == half && !quotient.is_multiple_of(2)) {
        quotient + 1
    } else {
        quotient
    }
}

impl Decimal {
    /// `Decimal(text)`。前後の空白（Python の `str.strip()`）を落とし、`[+-]` 数字 `[.数字]` `[e[+-]数字]` を読む。
    /// `NaN`・`Infinity`・`_`・全角の数字は読まない（値段とグラムには出てこない）。
    pub fn parse(text: &str) -> Result<Self, DecimalError> {
        let invalid = || DecimalError::Invalid(text.to_string());
        let trimmed = sycs_web::proxy::python_strip(text);
        let (negative, unsigned) = match trimmed.as_bytes().first() {
            Some(b'-') => (true, &trimmed[1..]),
            Some(b'+') => (false, &trimmed[1..]),
            _ => (false, trimmed),
        };
        let (mantissa, exponent_text) = match unsigned.find(['e', 'E']) {
            Some(at) => (&unsigned[..at], Some(&unsigned[at + 1..])),
            None => (unsigned, None),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let all_digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
        if (whole.is_empty() && fraction.is_empty()) || !all_digits(whole) || !all_digits(fraction)
        {
            return Err(invalid());
        }
        let mut exponent: i64 = match exponent_text {
            None => 0,
            Some(raw) => {
                let digits = raw.strip_prefix(['+', '-']).unwrap_or(raw);
                if digits.is_empty() || !all_digits(digits) || digits.len() > 7 {
                    return Err(invalid());
                }
                raw.parse::<i64>().map_err(|_| invalid())?
            }
        };
        exponent -= i64::try_from(fraction.len()).map_err(|_| DecimalError::Overflow)?;
        if exponent.abs() > MAX_EXPONENT * 2 {
            return Err(DecimalError::Overflow);
        }
        let digits = format!("{whole}{fraction}");
        let significant = digits.trim_start_matches('0');
        let coefficient = if significant.is_empty() {
            0
        } else {
            significant
                .parse::<u128>()
                .map_err(|_| DecimalError::Overflow)?
        };
        Ok(Self {
            negative,
            coefficient,
            exponent: i32::try_from(exponent).map_err(|_| DecimalError::Overflow)?,
        })
    }

    /// `self * other`（正確に掛けてから、有効数字 28 桁へ偶数への丸め）。
    pub fn multiply(self, other: Self) -> Result<Self, DecimalError> {
        let coefficient = self
            .coefficient
            .checked_mul(other.coefficient)
            .ok_or(DecimalError::Overflow)?;
        let exponent = self
            .exponent
            .checked_add(other.exponent)
            .ok_or(DecimalError::Overflow)?;
        let exact = Self {
            negative: self.negative != other.negative,
            coefficient,
            exponent,
        };
        Ok(exact.round_to_context())
    }

    /// 既定の文脈へ丸める（Python の `_fix`。28 桁を超える分を偶数への丸めで落とし、繰り上がって 29 桁になったら
    /// 1 桁落として指数を 1 つ上げる）。
    fn round_to_context(self) -> Self {
        let digits = digit_count(self.coefficient);
        if digits <= PRECISION {
            return self;
        }
        let drop = digits - PRECISION;
        let mut coefficient = round_half_even(self.coefficient, drop);
        let mut exponent = self.exponent.saturating_add_unsigned(drop);
        if digit_count(coefficient) > PRECISION {
            coefficient /= 10;
            exponent = exponent.saturating_add(1);
        }
        Self {
            coefficient,
            exponent,
            ..self
        }
    }

    /// `int(self)`（0 の方へ切り捨て）。
    pub fn trunc_int(self) -> Result<i128, DecimalError> {
        if self.coefficient == 0 {
            return Ok(0);
        }
        let magnitude = if self.exponent >= 0 {
            let scale = 10u128
                .checked_pow(self.exponent.unsigned_abs())
                .ok_or(DecimalError::Overflow)?;
            self.coefficient
                .checked_mul(scale)
                .ok_or(DecimalError::Overflow)?
        } else {
            match 10u128.checked_pow(self.exponent.unsigned_abs()) {
                Some(divisor) => self.coefficient / divisor,
                None => 0,
            }
        };
        let value = i128::try_from(magnitude).map_err(|_| DecimalError::Overflow)?;
        Ok(if self.negative { -value } else { value })
    }

    /// `f"{self:.{places}f}"`（小数点以下を `places` 桁にする。偶数への丸め。指数の形にはしない）。
    pub fn format_fixed(self, places: u32) -> Result<String, DecimalError> {
        let target = -i32::try_from(places).map_err(|_| DecimalError::Overflow)?;
        let coefficient = if self.exponent >= target {
            let shift = self.exponent.abs_diff(target);
            let scale = 10u128.checked_pow(shift).ok_or(DecimalError::Overflow)?;
            self.coefficient
                .checked_mul(scale)
                .ok_or(DecimalError::Overflow)?
        } else {
            round_half_even(self.coefficient, target.abs_diff(self.exponent))
        };
        let places = usize::try_from(places).map_err(|_| DecimalError::Overflow)?;
        let mut digits = coefficient.to_string();
        if digits.len() <= places {
            digits = format!("{}{digits}", "0".repeat(places + 1 - digits.len()));
        }
        let (whole, fraction) = digits.split_at(digits.len() - places);
        let sign = if self.negative { "-" } else { "" };
        Ok(if places == 0 {
            format!("{sign}{whole}")
        } else {
            format!("{sign}{whole}.{fraction}")
        })
    }

    /// `float(self)`（Python は `str()` にしてから読む。Rust の `str::parse` も、10 進の文字から最も近い `f64`）。
    pub fn to_f64(self) -> f64 {
        self.to_string().parse().unwrap_or(f64::NAN)
    }
}

/// `str(self)`（Python の `Decimal.__str__`。指数が 0 以下で、小数点の位置が -6 より右なら普通の形、ほかは
/// `1.23E+5` の形）。
impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = self.coefficient.to_string();
        let count = i64::try_from(digits.len()).unwrap_or(i64::MAX);
        let exponent = i64::from(self.exponent);
        let left = exponent + count;
        let dot = if exponent <= 0 && left > -6 { left } else { 1 };
        let at = |n: i64| usize::try_from(n).unwrap_or(0);
        let (whole, fraction) = if dot <= 0 {
            (
                "0".to_string(),
                format!(".{}{digits}", "0".repeat(at(-dot))),
            )
        } else if dot >= count {
            (
                format!("{digits}{}", "0".repeat(at(dot - count))),
                String::new(),
            )
        } else {
            (
                digits[..at(dot)].to_string(),
                format!(".{}", &digits[at(dot)..]),
            )
        };
        let sign = if self.negative { "-" } else { "" };
        if left == dot {
            write!(f, "{sign}{whole}{fraction}")
        } else {
            write!(f, "{sign}{whole}{fraction}E{:+}", left - dot)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(text: &str) -> Decimal {
        Decimal::parse(text).unwrap()
    }

    /// 読んだものを Python の `str()` と同じに書くこと（末尾の 0 を残す・小さい数と大きい指数は E の形）。
    #[test]
    fn decimals_are_read_and_written_like_python() {
        for (text, want) in [
            ("21345.6789", "21345.6789"),
            ("-123.4500", "-123.4500"),
            ("7123.0000", "7123.0000"),
            ("0.0000", "0.0000"),
            ("10.0", "10.0"),
            ("1e-05", "0.00001"),
            ("1e-07", "1E-7"),
            ("1.5e+20", "1.5E+20"),
            ("100", "100"),
            ("1E+2", "1E+2"),
            ("1.", "1"),
            (".5", "0.5"),
            (" 3 ", "3"),
            ("+0.30000000000000004", "0.30000000000000004"),
            ("000123.40", "123.40"),
        ] {
            assert_eq!(d(text).to_string(), want, "{text}");
        }
        for bad in [
            "", ".", "abc", "1e", "1_000", "nan", "Infinity", "--1", "1.2.3", "0x10",
        ] {
            assert!(Decimal::parse(bad).is_err(), "{bad}");
        }
    }

    /// 掛け算は 28 桁へ偶数への丸め、int は 0 の方へ切り捨て（基準の例と同じ数）。
    #[test]
    fn products_are_rounded_to_28_digits() {
        let price = d("99999999999.9999");
        let grams = d("1.000000000000001");
        let product = price.multiply(grams).unwrap();
        // 正確な値は 99999999999.9999999999999999999（30 桁）。28 桁へ丸めると繰り上がる。
        assert_eq!(product.to_string(), "100000000000.0000000000000000");
        assert_eq!(product.trunc_int().unwrap(), 100_000_000_000);
        assert_eq!(
            product.multiply(d("0.9167")).unwrap().trunc_int().unwrap(),
            91_670_000_000
        );
        let gold = d("21345.6789").multiply(d("10.0")).unwrap();
        assert_eq!(gold.trunc_int().unwrap(), 213_456);
        assert_eq!(
            gold.multiply(d("0.75")).unwrap().trunc_int().unwrap(),
            160_092
        );
        assert_eq!(
            d("33.3333")
                .multiply(d("3.0"))
                .unwrap()
                .trunc_int()
                .unwrap(),
            99
        );
        assert_eq!(d("-2.5").trunc_int().unwrap(), -2);
        assert_eq!(d("1E+3").trunc_int().unwrap(), 1000);
        assert_eq!(d("0.0000").trunc_int().unwrap(), 0);
        // ちょうど半分は偶数へ（28 桁目が偶数なら切り捨て、奇数なら切り上げ）。29 桁の数を 1 と掛ける。
        let zeros = "0".repeat(26);
        let even = d(&format!("1{zeros}2.5")).multiply(d("1")).unwrap();
        assert_eq!(even.to_string(), format!("1{zeros}2"));
        let odd = d(&format!("1{zeros}3.5")).multiply(d("1")).unwrap();
        assert_eq!(odd.to_string(), format!("1{zeros}4"));
    }

    /// `.4f` は偶数への丸め（キャッシュの鍵。10.00005 は 10.0000、10.00015 は 10.0002）。
    #[test]
    fn fixed_formatting_rounds_half_to_even() {
        for (text, want) in [
            ("10.0", "10.0000"),
            ("10.00004", "10.0000"),
            ("10.00005", "10.0000"),
            ("10.00015", "10.0002"),
            ("10.000051", "10.0001"),
            ("1e-05", "0.0000"),
            ("0.0001", "0.0001"),
            ("100000.0", "100000.0000"),
            ("12.345678901234567", "12.3457"),
        ] {
            assert_eq!(d(text).format_fixed(4).unwrap(), want, "{text}");
        }
        assert_eq!(d("2.5").format_fixed(0).unwrap(), "2");
        assert_eq!(d("3.5").format_fixed(0).unwrap(), "4");
    }

    /// `float(d)` は 10 進の文字から最も近い f64（Python の `float(str(d))`）。
    #[test]
    fn floats_are_the_nearest_double() {
        assert_eq!(d("21345.6789").to_f64(), 21345.6789);
        assert_eq!(d("7123.0000").to_f64(), 7123.0);
        assert_eq!(d("1E+2").to_f64(), 100.0);
    }
}
