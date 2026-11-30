//! Python の float の振る舞い（CPython 3.13 のソースを読んで写した。本番の Python は python:3.13-slim）。
//!
//! 予測の計算（[`super::series`]・[`super::models`]）は、Python と**ビットまで同じ**数を出す。四則・比べる・
//! `math.sqrt`（IEEE の正しく丸めた平方根）はそのまま f64 で書けば同じになる（Rust は掛けて足すを勝手に 1 つの命令に
//! まとめない）。Python が特別な手順を踏むものだけを、ここに写した:
//!
//! | Python | 写し | CPython 3.13 のソース |
//! |---|---|---|
//! | `min(a, b)`・`max(a, b)` | [`py_min`]・[`py_max`] | `Python/bltinmodule.c` の `min_max`（後ろが「より小さい／大きい」ときだけ替える。NaN と ±0 も同じ方を返す） |
//! | `round(x, n)` | [`py_round`] | `Objects/floatobject.c` の `double_round`（正確な 10 進へ、半分は偶数へ丸めて読み戻す） |
//! | `f"{x:+.3f}"`・`f"{x:.0%}"` | [`format_fixed`]・[`format_percent`] | `Python/formatter_unicode.c` の `format_float_internal`（`%` は 100 倍して `f`） |
//! | `str(int(x))` | [`int_text`] | 0 の方へ切り捨てた整数を、桁を全部書く |
//! | `sum(floats)` | [`py_sum`] | `Python/bltinmodule.c` の `builtin_sum_impl`（3.12 からの Neumaier の補正つき） |
//! | `math.fsum` | [`fsum`] | `Modules/mathmodule.c` の `math_fsum`（Shewchuk の部分和。最後に偶数への丸めの直し） |
//! | `statistics.fmean`・`median`・`pstdev` | [`fmean`]・[`median`]・[`pstdev`] | `Lib/statistics.py`（pstdev は分数で正確に分散を出し、平方根を正しく丸める） |
//! | `math.log`・`math.exp`・`math.sqrt` | [`py_log`]・[`py_exp`]・[`py_sqrt`] | `Modules/mathmodule.c` の `m_log`・`math_1`（どの入力で例外になるか） |
//! | `x ** y`（float） | [`py_pow`] | `Objects/floatobject.c` の `float_pow`（特別な場合を先に決め、残りを libm の `pow` へ） |
//! | `sorted(floats)` | [`sorted`] | 安定な並べ替え（`<` だけで比べる。NaN が無ければ Python の timsort と同じ並び） |
//!
//! `log`・`exp`・`pow` の答えそのものは、Python も Rust も glibc の関数（libm）が出す。Linux の Rust の `f64::ln`・`exp`・
//! `powf` は glibc の `log`・`exp`・`pow` を呼ぶ（見立て。基準の `libm` の節で、基準を作った Python と同じビットか確かめる）。
//! `x ** 2.0` は LLVM が `x * x` に置き換えてしまう（`pow` の答えと最後の桁がずれうる）ので、指数を
//! [`std::hint::black_box`] に通して、Python と同じ `pow` を呼ばせる。

use std::hint::black_box;

use super::exact::BigUint;
use crate::errors::Crash;

/// `min(a, b)`（後ろの `b` が `a` より小さいときだけ `b`。等しい・比べられない〔NaN〕ときは前の `a`）。
pub fn py_min(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}

/// `max(a, b)`（後ろの `b` が `a` より大きいときだけ `b`）。
pub fn py_max(a: f64, b: f64) -> f64 {
    if b > a { b } else { a }
}

/// `round(x, ndigits)`（float を、小数点以下 `ndigits` 桁へ）。
///
/// Python は 2 進の値を正確な 10 進にしてから `ndigits` 桁へ丸め（ちょうど半分は偶数へ。2.675 は 2.67499… なので 2.67）、
/// その 10 進を読み戻す（`_Py_dg_dtoa` の mode 3 → `_Py_dg_strtod`）。Rust の `{:.n}` も正確な 10 進から丸め（半分は
/// 偶数へ）、`str::parse` は 10 進から最も近い f64 を返すので、同じ手順になる。NaN と無限大はそのまま返す。
pub fn py_round(x: f64, ndigits: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let text = format!("{x:.ndigits$}");
    text.parse().unwrap_or(x)
}

/// `f"{x:.{precision}f}"`（`plus` なら `f"{x:+.{precision}f}"`）。
///
/// 丸めは `round` と同じ（正確な 10 進から、半分は偶数へ）。負の 0 と、0 に丸まる負の数は `-0.000`。NaN は符号を見ずに
/// `nan`（`+` があれば `+nan`）、無限大は `inf`・`-inf`（`+` があれば `+inf`）。Rust の書き方（`NaN`）とは違うので、ここで書く。
pub fn format_fixed(x: f64, precision: usize, plus: bool) -> String {
    if x.is_nan() {
        return if plus { "+nan" } else { "nan" }.to_string();
    }
    if x.is_infinite() {
        let text = if x < 0.0 {
            "-inf"
        } else if plus {
            "+inf"
        } else {
            "inf"
        };
        return text.to_string();
    }
    if plus {
        format!("{x:+.precision$}")
    } else {
        format!("{x:.precision$}")
    }
}

/// `f"{x:.{precision}%}"`（100 倍してから `f` で書き、`%` を付ける。100 倍は float の掛け算）。
pub fn format_percent(x: f64, precision: usize) -> String {
    let scaled = x * 100.0;
    let text = format_fixed(scaled, precision, false);
    format!("{text}%")
}

/// `str(int(x))`（有限の小数を 0 の方へ切り捨てた整数。大きい値も桁を全部書く。`-0.5` などは `0`）。
///
/// Rust の `{:.0}` は、整数になった小数の 10 進を正確に全部書く（`1e300` は 301 桁）。整数の 0 に符号は無いので、0 は
/// `0` と書く。
pub fn int_text(x: f64) -> String {
    let whole = x.trunc();
    if whole == 0.0 {
        "0".to_string()
    } else {
        format!("{whole:.0}")
    }
}

/// `sum(values)`（float の並び。始まりは整数の 0）。
///
/// Python 3.12 から、float の和は Neumaier の補正つき（`builtin_sum_impl`）。整数の 0 に最初の値を足したところで float の
/// 道に入り（`0 + x`。`-0.0` は `0.0` になる）、残りを補正しながら足して、最後に補正が 0 でなく有限なら足す。
/// 空なら 0（Python は整数の 0。呼ぶ側は空で呼ばない）。
pub fn py_sum(values: &[f64]) -> f64 {
    let Some((&first, rest)) = values.split_first() else {
        return 0.0;
    };
    // 整数の 0 + first（0.0 + first と同じ。-0.0 だけ 0.0 になり、ほかはそのまま）。
    let mut total = if first == 0.0 { 0.0 } else { first };
    let mut compensation = 0.0;
    for &x in rest {
        let t = total + x;
        if total.abs() >= x.abs() {
            compensation += (total - t) + x;
        } else {
            compensation += (x - t) + total;
        }
        total = t;
    }
    if compensation != 0.0 && compensation.is_finite() {
        total += compensation;
    }
    total
}

/// `math.fsum(values)`（正確な和を正しく丸める。`Modules/mathmodule.c` の `math_fsum` をそのまま写した）。
///
/// 途中で有限の値どうしの和が溢れたら `OverflowError`、`inf` と `-inf` が両方あれば `ValueError`、NaN か無限大があれば
/// それらの和を返す。
pub fn fsum(values: &[f64]) -> Result<f64, Crash> {
    // 重ならない部分和（大きさの昇順）。
    let mut partials: Vec<f64> = Vec::new();
    let mut special_sum = 0.0;
    let mut inf_sum = 0.0;
    for &item in values {
        let mut x = item;
        let xsave = x;
        let previous = std::mem::take(&mut partials);
        for partial in previous {
            let mut y = partial;
            if x.abs() < y.abs() {
                std::mem::swap(&mut x, &mut y);
            }
            let hi = x + y;
            let yr = hi - x;
            let lo = y - yr;
            if lo != 0.0 {
                partials.push(lo);
            }
            x = hi;
        }
        if x != 0.0 {
            if !x.is_finite() {
                // 有限の値の和が溢れたか、NaN・無限大が来た。
                if xsave.is_finite() {
                    return Err(Crash::new("OverflowError", "intermediate overflow in fsum"));
                }
                if xsave.is_infinite() {
                    inf_sum += xsave;
                }
                special_sum += xsave;
                partials.clear();
            } else {
                partials.push(x);
            }
        }
    }
    if special_sum != 0.0 {
        if inf_sum.is_nan() {
            return Err(Crash::new("ValueError", "-inf + inf in fsum"));
        }
        return Ok(special_sum);
    }
    let mut hi = 0.0;
    let mut lo = 0.0;
    let mut n = partials.len();
    if n > 0 {
        n -= 1;
        hi = partials[n];
        // 上から足していき、正確でなくなったところで止める。
        while n > 0 {
            let x = hi;
            n -= 1;
            let y = partials[n];
            hi = x + y;
            let yr = hi - x;
            lo = y - yr;
            if lo != 0.0 {
                break;
            }
        }
        // 残りの部分和が丸めの向きを変えるときの直し（sum([1e-16, 1, 1e16]) を 2 へ切り上げる類い）。
        if n > 0 && ((lo < 0.0 && partials[n - 1] < 0.0) || (lo > 0.0 && partials[n - 1] > 0.0)) {
            let y = lo * 2.0;
            let x = hi + y;
            let yr = x - hi;
            if y == yr {
                hi = x;
            }
        }
    }
    Ok(hi)
}

/// `statistics.fmean(values)`（`fsum(values) / len(values)`。空なら `StatisticsError`）。
pub fn fmean(values: &[f64]) -> Result<f64, Crash> {
    let total = fsum(values)?;
    if values.is_empty() {
        return Err(Crash::new(
            "StatisticsError",
            "fmean requires at least one data point",
        ));
    }
    Ok(total / values.len() as f64)
}

/// 安定な並べ替え（`before(a, b)` が真のときだけ `a` を `b` より前へ出す。等しいものは元の順のまま）。
///
/// Python の `list.sort` も「より小さい」だけで比べる安定な並べ替えなので、比べ方に矛盾が無ければ（NaN が無ければ）並びは
/// 同じになる。Rust の `sort_by` は比べ方が全順序でないと途中で止まりうる（NaN）ので、使わずに自分で並べる（マージソート）。
pub fn stable_sorted<T: Clone>(items: &[T], before: &impl Fn(&T, &T) -> bool) -> Vec<T> {
    if items.len() <= 1 {
        return items.to_vec();
    }
    let middle = items.len() / 2;
    let left = stable_sorted(&items[..middle], before);
    let right = stable_sorted(&items[middle..], before);
    let mut merged = Vec::with_capacity(items.len());
    let (mut i, mut j) = (0, 0);
    while i < left.len() && j < right.len() {
        if before(&right[j], &left[i]) {
            merged.push(right[j].clone());
            j += 1;
        } else {
            merged.push(left[i].clone());
            i += 1;
        }
    }
    merged.extend_from_slice(&left[i..]);
    merged.extend_from_slice(&right[j..]);
    merged
}

/// `sorted(values)`（float の昇順。`-0.0` と `0.0` は等しいので元の順のまま）。
pub fn sorted(values: &[f64]) -> Vec<f64> {
    stable_sorted(values, &|a: &f64, b: &f64| a < b)
}

/// `statistics.median(values)`（並べた真ん中。偶数個なら真ん中の 2 つを足して 2 で割る）。
pub fn median(values: &[f64]) -> Result<f64, Crash> {
    let data = sorted(values);
    let n = data.len();
    if n == 0 {
        return Err(Crash::new("StatisticsError", "no median for empty data"));
    }
    if !n.is_multiple_of(2) {
        return Ok(data[n / 2]);
    }
    let i = n / 2;
    let total = data[i - 1] + data[i];
    Ok(total / 2.0)
}

/// `statistics._float_sqrt_of_frac` の桁の幅（`2 * sys.float_info.mant_dig + 3`）。
const SQRT_BIT_WIDTH: i64 = 2 * 53 + 3;

/// `statistics.pstdev(values)`（母集団の標準偏差。float の並び）。
///
/// Python（`Lib/statistics.py` の `_ss`・`pstdev`・`_float_sqrt_of_frac`）は、各値を分数にして Σx と Σx² を正確に足し、
/// 分散 `(n·Σx² − (Σx)²) / n²` を分数のまま出してから、その平方根を正しく丸める。ここでも同じ値を整数で出す
/// （全部の値を共通の 2 の冪 `2^S` 倍して整数にする）。空なら `StatisticsError`、NaN か無限大があれば `ValueError`。
pub fn pstdev(values: &[f64]) -> Result<f64, Crash> {
    if values.is_empty() {
        return Err(Crash::new(
            "StatisticsError",
            "pstdev requires at least one data point",
        ));
    }
    if values.iter().any(|x| !x.is_finite()) {
        return Err(Crash::new("ValueError", "inf or nan encountered in data"));
    }
    let parts: Vec<(bool, u64, i64)> = values.iter().filter_map(|&x| dyadic(x)).collect();
    let scale = parts.iter().map(|&(_, _, e)| -e).max().unwrap_or(0).max(0);
    let mut positive = BigUint::zero();
    let mut negative = BigUint::zero();
    let mut squares = BigUint::zero();
    for &(is_negative, mantissa, exponent) in &parts {
        let shift = u64::try_from(exponent + scale).unwrap_or(0);
        let value = BigUint::from_u128(u128::from(mantissa)).shifted_left(shift);
        squares = squares.plus(&value.times(&value));
        if is_negative {
            negative = negative.plus(&value);
        } else {
            positive = positive.plus(&value);
        }
    }
    let total = positive
        .minus(&negative)
        .or_else(|| negative.minus(&positive))
        .unwrap_or_default();
    let count = values.len() as u128;
    // n·Σx² ≥ (Σx)²（コーシー・シュワルツ）なので引き算は負にならない。
    let numerator = squares
        .times(&BigUint::from_u128(count))
        .minus(&total.times(&total))
        .unwrap_or_default();
    let doubled_scale = u64::try_from(scale).unwrap_or(0) * 2;
    let denominator = BigUint::from_u128(count * count).shifted_left(doubled_scale);
    Ok(float_sqrt_of_frac(&numerator, &denominator))
}

/// 0 でない有限の小数を（負か, 奇数の仮数, 指数）にする（`x = ±仮数 × 2^指数`。`float.as_integer_ratio()` と同じ値）。
fn dyadic(x: f64) -> Option<(bool, u64, i64)> {
    if x == 0.0 || !x.is_finite() {
        return None;
    }
    let bits = x.to_bits();
    let biased = ((bits >> 52) & 0x7ff) as i64;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, exponent) = if biased == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1u64 << 52), biased - 1075)
    };
    let zeros = mantissa.trailing_zeros();
    Some((x < 0.0, mantissa >> zeros, exponent + i64::from(zeros)))
}

/// `statistics._float_sqrt_of_frac(n, m)`（`n / m` の平方根を正しく丸めた float）。
///
/// Python は約分した分数（`Fraction` の分子と分母）を渡すが、答えは約分してもしなくても同じ: 平方根を整数で 55 ビット
/// 以上取って最後のビットを「割り切れなかった印」にし（round-to-odd）、それを 53 ビットへ丸めるので、どの表し方の分数でも
/// 「正しく丸めた平方根」1 つになる（https://bugs.python.org/msg407078）。ここは約分せずに同じ手順を踏む。
fn float_sqrt_of_frac(n: &BigUint, m: &BigUint) -> f64 {
    let width = n.bit_length() as i64 - m.bit_length() as i64 - SQRT_BIT_WIDTH;
    let q = width.div_euclid(2);
    let root = if q >= 0 {
        integer_sqrt_of_frac_rto(n, &m.shifted_left(q.unsigned_abs() * 2))
    } else {
        integer_sqrt_of_frac_rto(&n.shifted_left(q.unsigned_abs() * 2), m)
    };
    scale_to_f64(root, q)
}

/// `statistics._integer_sqrt_of_frac_rto(n, m)`（`isqrt(n // m)` に、割り切れなかったら最後のビットを立てる）。
///
/// 呼ぶ側が桁をそろえているので、`n // m` は 112 ビットに収まる。
fn integer_sqrt_of_frac_rto(n: &BigUint, m: &BigUint) -> u128 {
    let quotient = n.div_floor(m).to_u128().unwrap_or(u128::MAX);
    let root = quotient.isqrt();
    let square = BigUint::from_u128(root * root).times(m);
    root | u128::from(square != *n)
}

/// `mantissa × 2^exponent` を正しく丸めた f64（Python の整数どうしの `/`。半分は偶数へ。小さすぎれば非正規化数か 0）。
fn scale_to_f64(mantissa: u128, exponent: i64) -> f64 {
    if mantissa == 0 {
        return 0.0;
    }
    let length = i64::from(128 - mantissa.leading_zeros());
    // 先頭のビットの指数。
    let top = length - 1 + exponent;
    if top > 1023 {
        // Python なら OverflowError（標準偏差では起きない）。
        return f64::INFINITY;
    }
    // その大きさで表せる間隔の指数（正規化数なら 53 ビット、非正規化数なら 2^-1074 の刻み）。
    let grid = (top - 52).max(-1074);
    let drop = grid - exponent;
    let kept = if drop <= 0 {
        mantissa << drop.unsigned_abs()
    } else if drop > 127 {
        // 半分の刻み（2^(drop-1) ≥ 2^127）に届かない（標準偏差の仮数は 57 ビットまで）。
        0
    } else {
        let quotient = mantissa >> drop;
        let remainder = mantissa & ((1u128 << drop) - 1);
        let half = 1u128 << (drop - 1);
        if remainder > half || (remainder == half && !quotient.is_multiple_of(2)) {
            quotient + 1
        } else {
            quotient
        }
    };
    // kept は 2^53 以下なので f64 にそのまま入り、2 の冪を掛けても丸めは起きない。
    kept as f64 * pow2(grid)
}

/// `2^exponent`（`-1074 ≤ exponent ≤ 1023`）。
fn pow2(exponent: i64) -> f64 {
    if exponent >= -1022 {
        f64::from_bits(((exponent + 1023) as u64) << 52)
    } else {
        f64::from_bits(1u64 << (exponent + 1074))
    }
}

/// `math` の「定義域の外」（`ValueError: math domain error`）。
fn domain_error() -> Crash {
    Crash::new("ValueError", "math domain error")
}

/// `math.log(x)`（x は float）。
///
/// 正の有限の値は libm の `log`。0 と負の数と `-inf` は `ValueError`（`m_log` が NaN か `-inf` を返し、`math_1` が有限の
/// 入力から出たそれを例外にする）。NaN は NaN、`inf` は `inf`。
pub fn py_log(x: f64) -> Result<f64, Crash> {
    if x.is_finite() {
        if x > 0.0 {
            return Ok(x.ln());
        }
        return Err(domain_error());
    }
    if x.is_nan() || x > 0.0 {
        return Ok(x);
    }
    Err(domain_error())
}

/// `math.exp(x)`（溢れたら `OverflowError: math range error`。小さすぎて 0 になるのは例外にしない）。
pub fn py_exp(x: f64) -> Result<f64, Crash> {
    let r = x.exp();
    if r.is_infinite() && x.is_finite() {
        return Err(Crash::new("OverflowError", "math range error"));
    }
    Ok(r)
}

/// `math.sqrt(x)`（負の数は `ValueError`。`-0.0` は `-0.0`、NaN は NaN）。
pub fn py_sqrt(x: f64) -> Result<f64, Crash> {
    let r = x.sqrt();
    if r.is_nan() && !x.is_nan() {
        return Err(domain_error());
    }
    Ok(r)
}

/// `fmod(fabs(x), 2.0) == 1.0`（`float_pow` の `DOUBLE_IS_ODD_INTEGER`。Rust の `%` は C の `fmod`）。
fn is_odd_integer(x: f64) -> bool {
    x.abs() % 2.0 == 1.0
}

/// `base ** exponent`（float どうし。`Objects/floatobject.c` の `float_pow`）。
///
/// 指数 0・NaN・無限大・底 0・負の底などを先に決め、残り（有限で正の底、0 でない指数）だけを libm の `pow` に渡す。
/// 溢れたら `OverflowError`（`errno` の ERANGE を `PyErr_SetFromErrno` が例外にした文）。0 に負の指数は
/// `ZeroDivisionError`。負の底に整数でない指数は、Python は複素数を返す（ここは例外にする。予測の計算では起きない）。
pub fn py_pow(base: f64, exponent: f64) -> Result<f64, Crash> {
    let iw = exponent;
    let mut iv = base;
    if iw == 0.0 {
        return Ok(1.0);
    }
    if iv.is_nan() {
        return Ok(iv);
    }
    if iw.is_nan() {
        return Ok(if iv == 1.0 { 1.0 } else { iw });
    }
    if iw.is_infinite() {
        let magnitude = iv.abs();
        if magnitude == 1.0 {
            return Ok(1.0);
        }
        if (iw > 0.0) == (magnitude > 1.0) {
            return Ok(iw.abs());
        }
        return Ok(0.0);
    }
    if iv.is_infinite() {
        let odd = is_odd_integer(iw);
        if iw > 0.0 {
            return Ok(if odd { iv } else { iv.abs() });
        }
        return Ok(if odd { 0.0_f64.copysign(iv) } else { 0.0 });
    }
    if iv == 0.0 {
        if iw < 0.0 {
            return Err(Crash::new(
                "ZeroDivisionError",
                "0.0 cannot be raised to a negative power",
            ));
        }
        return Ok(if is_odd_integer(iw) { iv } else { 0.0 });
    }
    let mut negate = false;
    if iv < 0.0 {
        if iw != iw.floor() {
            return Err(Crash::new(
                "TypeError",
                "負の数の整数でない冪は複素数になる（Rust の写しは扱わない）",
            ));
        }
        iv = -iv;
        negate = is_odd_integer(iw);
    }
    if iv == 1.0 {
        return Ok(if negate { -1.0 } else { 1.0 });
    }
    // black_box: 指数が定数（2.0 など）でも LLVM に掛け算へ置き換えさせず、Python と同じ libm の pow を呼ぶ。
    let result = iv.powf(black_box(iw));
    if result.is_infinite() {
        return Err(Crash::new(
            "OverflowError",
            "(34, 'Numerical result out of range')",
        ));
    }
    Ok(if negate { -result } else { result })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(x: f64) -> u64 {
        x.to_bits()
    }

    /// min・max は、等しいとき・比べられないときに前の値を返す（Python の builtin と同じ）。
    #[test]
    fn min_and_max_keep_the_first_on_ties() {
        assert_eq!(bits(py_min(0.0, -0.0)), bits(0.0));
        assert_eq!(bits(py_min(-0.0, 0.0)), bits(-0.0));
        assert_eq!(bits(py_max(0.0, -0.0)), bits(0.0));
        assert!(py_min(f64::NAN, 1.0).is_nan());
        assert_eq!(py_min(1.0, f64::NAN), 1.0);
        assert_eq!(py_max(1.0, f64::NAN), 1.0);
        assert_eq!(py_min(2.0, 1.0), 1.0);
        assert_eq!(py_max(1.0, 2.0), 2.0);
    }

    /// round は正確な 10 進から丸める（2.675 は 2.67、0.125 は偶数へ 0.12、0.375 は 0.38）。負の 0 も残す。
    #[test]
    fn round_uses_the_exact_decimal_and_half_even() {
        assert_eq!(py_round(2.675, 2), 2.67);
        assert_eq!(py_round(0.125, 2), 0.12);
        assert_eq!(py_round(0.375, 2), 0.38);
        assert_eq!(py_round(2.5, 0), 2.0);
        assert_eq!(py_round(3.5, 0), 4.0);
        assert_eq!(bits(py_round(-0.001, 2)), bits(-0.0));
        assert_eq!(py_round(1e300, 2), 1e300);
        assert!(py_round(f64::NAN, 2).is_nan());
        assert_eq!(py_round(f64::INFINITY, 2), f64::INFINITY);
    }

    /// f-string の書き方（符号・負の 0・NaN・無限大・%）。
    #[test]
    fn fixed_formatting_follows_python() {
        assert_eq!(format_fixed(0.0625, 3, false), "0.062");
        assert_eq!(format_fixed(-0.0, 3, true), "-0.000");
        assert_eq!(format_fixed(-0.0004, 3, true), "-0.000");
        assert_eq!(format_fixed(0.0, 2, true), "+0.00");
        assert_eq!(format_fixed(f64::NAN, 2, true), "+nan");
        assert_eq!(format_fixed(f64::NAN, 2, false), "nan");
        assert_eq!(format_fixed(f64::INFINITY, 2, true), "+inf");
        assert_eq!(format_fixed(f64::NEG_INFINITY, 2, true), "-inf");
        assert_eq!(format_percent(0.8, 0), "80%");
        assert_eq!(format_percent(0.125, 0), "12%");
        assert_eq!(format_percent(f64::NAN, 0), "nan%");
        assert_eq!(int_text(12.7), "12");
        assert_eq!(int_text(-3.9), "-3");
        assert_eq!(int_text(-0.5), "0");
        assert_eq!(int_text(1e20), "100000000000000000000");
    }

    /// sum は補正つき（[1e100, 1.0, -1e100] が 1.0）、-0.0 だけの和は 0.0、無限大は補正で NaN にしない。
    #[test]
    fn sum_is_compensated_like_python() {
        assert_eq!(py_sum(&[1e100, 1.0, -1e100]), 1.0);
        assert_eq!(py_sum(&[0.1; 10]), 1.0);
        assert_eq!(bits(py_sum(&[-0.0])), bits(0.0));
        assert_eq!(bits(py_sum(&[-0.0, -0.0])), bits(0.0));
        assert_eq!(py_sum(&[f64::INFINITY, 1.0]), f64::INFINITY);
        assert!(py_sum(&[f64::INFINITY, f64::NEG_INFINITY]).is_nan());
        assert_eq!(py_sum(&[]), 0.0);
    }

    /// fsum は正確な和を正しく丸める（[1e-16, 1, 1e16] は偶数への直しで 10000000000000002）。
    #[test]
    fn fsum_is_exact() {
        assert_eq!(fsum(&[1e-16, 1.0, 1e16]).unwrap(), 10_000_000_000_000_002.0);
        assert_eq!(fsum(&[0.1; 10]).unwrap(), 1.0);
        assert_eq!(
            fsum(&[1e308, 1e308, -1e308]).unwrap_err().kind,
            "OverflowError"
        );
        assert_eq!(
            fsum(&[f64::INFINITY, f64::NEG_INFINITY]).unwrap_err().kind,
            "ValueError"
        );
        assert_eq!(fsum(&[f64::INFINITY, 1.0]).unwrap(), f64::INFINITY);
        assert!(fsum(&[f64::NAN, 1.0]).unwrap().is_nan());
        assert_eq!(fsum(&[]).unwrap(), 0.0);
        assert_eq!(fmean(&[]).unwrap_err().kind, "StatisticsError");
        assert_eq!(fmean(&[3.5, 4.0, 5.25]).unwrap(), 4.25);
    }

    /// median は並べた真ん中、偶数個は 2 つの平均。並べ替えは安定。
    #[test]
    fn median_and_sorting() {
        assert_eq!(median(&[3.0, 1.0, 2.0]).unwrap(), 2.0);
        assert_eq!(median(&[4.0, 1.0, 3.0, 2.0]).unwrap(), 2.5);
        assert_eq!(median(&[]).unwrap_err().kind, "StatisticsError");
        let order = sorted(&[0.0, -0.0, -1.0]);
        assert_eq!(bits(order[1]), bits(0.0));
        assert_eq!(bits(order[2]), bits(-0.0));
        let pairs = stable_sorted(&[(1, 'a'), (0, 'b'), (1, 'c'), (0, 'd')], &|x: &(
            i32,
            char,
        ),
                                                                               y: &(
            i32,
            char,
        )| {
            x.0 < y.0
        });
        assert_eq!(pairs, [(0, 'b'), (0, 'd'), (1, 'a'), (1, 'c')]);
    }

    /// pstdev は正確な分散の平方根を正しく丸める（Python の docstring の例 0.986893273527251）。
    #[test]
    fn pstdev_is_exact() {
        assert_eq!(
            pstdev(&[1.5, 2.5, 2.5, 2.75, 3.25, 4.75]).unwrap(),
            0.986893273527251
        );
        assert_eq!(pstdev(&[0.0; 10]).unwrap(), 0.0);
        assert_eq!(pstdev(&[7.0]).unwrap(), 0.0);
        assert_eq!(pstdev(&[1.0, 3.0]).unwrap(), 1.0);
        assert_eq!(pstdev(&[]).unwrap_err().kind, "StatisticsError");
        let bad = pstdev(&[1.0, f64::INFINITY]).unwrap_err();
        assert_eq!(
            (bad.kind.as_str(), bad.message.as_str()),
            ("ValueError", "inf or nan encountered in data")
        );
        // 素直に f64 で足すと桁が落ちる並び（1e8 の近くの小さな散らばり）でも、正確な値（√(2/3)×1e-8 の近く）になる。
        let close = pstdev(&[1e8 + 1e-8, 1e8, 1e8 - 1e-8]).unwrap();
        assert!(close > 0.0);
        // 非正規化数（最小の 5e-324 と 0）。分散は 2^-2150、平方根は 2^-1075 で、ちょうど半分の刻み → 偶数の 0 へ。
        assert_eq!(pstdev(&[5e-324, 0.0]).unwrap(), 0.0);
        assert_eq!(pstdev(&[1e-320, -1e-320]).unwrap(), 1e-320);
    }

    /// log・exp・sqrt・pow がどの入力で例外になるか（Python の math と float_pow のとおり）。
    #[test]
    fn math_errors_follow_python() {
        assert_eq!(py_log(0.0).unwrap_err().message, "math domain error");
        assert_eq!(py_log(-1.0).unwrap_err().kind, "ValueError");
        assert_eq!(py_log(f64::NEG_INFINITY).unwrap_err().kind, "ValueError");
        assert_eq!(py_log(f64::INFINITY).unwrap(), f64::INFINITY);
        assert!(py_log(f64::NAN).unwrap().is_nan());
        assert_eq!(py_exp(1000.0).unwrap_err().message, "math range error");
        assert_eq!(py_exp(-1000.0).unwrap(), 0.0);
        assert_eq!(py_exp(f64::INFINITY).unwrap(), f64::INFINITY);
        assert_eq!(py_sqrt(-1.0).unwrap_err().kind, "ValueError");
        assert_eq!(bits(py_sqrt(-0.0).unwrap()), bits(-0.0));
        assert_eq!(py_pow(2.0, 0.0).unwrap(), 1.0);
        assert_eq!(py_pow(f64::NAN, 0.0).unwrap(), 1.0);
        assert_eq!(py_pow(1.0, f64::NAN).unwrap(), 1.0);
        assert_eq!(bits(py_pow(-0.0, 2.0).unwrap()), bits(0.0));
        assert_eq!(bits(py_pow(-0.0, 3.0).unwrap()), bits(-0.0));
        assert_eq!(py_pow(0.0, -1.0).unwrap_err().kind, "ZeroDivisionError");
        assert_eq!(py_pow(-3.0, 2.0).unwrap(), 9.0);
        assert_eq!(py_pow(-2.0, 3.0).unwrap(), -8.0);
        assert_eq!(py_pow(-1.0, 1e300).unwrap(), 1.0);
        assert_eq!(py_pow(f64::NEG_INFINITY, 3.0).unwrap(), f64::NEG_INFINITY);
        assert_eq!(py_pow(0.5, f64::INFINITY).unwrap(), 0.0);
        assert_eq!(py_pow(2.0, f64::NEG_INFINITY).unwrap(), 0.0);
        assert_eq!(py_pow(0.5, f64::NEG_INFINITY).unwrap(), f64::INFINITY);
        assert_eq!(
            py_pow(1e200, 2.0).unwrap_err().message,
            "(34, 'Numerical result out of range')"
        );
        assert_eq!(py_pow(1e-200, 2.0).unwrap(), 0.0);
        assert_eq!(py_pow(-8.0, 1.0 / 3.0).unwrap_err().kind, "TypeError");
    }
}
