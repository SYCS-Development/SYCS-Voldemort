//! Python の `webapp/forecast_series.py` の写し（欠けに強い日次リターンと、予測区間の材料）。
//!
//! 履歴の行は Python と同じく JSON の辞書で受け取る（`load_history` の `{"date": "…", "price_per_gram": …}`）。日付は
//! `date.fromisoformat`、値段は `float()` の読み方で読み、読めない行は飛ばす（[`parse_price_history`]）。
//! 環境変数で変えられる係数（区間の幅の補正）は [`ForecastConfig`] で受け取る。

use std::collections::HashMap;

use chrono::{Datelike, Days, NaiveDate, Weekday};
use serde_json::Value;

use super::models::ForecastConfig;
use super::pymath::{
    fmean, median, pstdev, py_log, py_max, py_min, py_sqrt, sorted, stable_sorted,
};
use super::utils::{as_dict, py_float};
use crate::errors::Crash;

/// MAD（中央絶対偏差）から標準偏差へ換算する係数（`MAD_TO_SIGMA`）。
pub const MAD_TO_SIGMA: f64 = 1.4826;
/// 区間の幅の補正を逓減し始める本数（`INTERVAL_MULTIPLIER_SMALL_N`）。
pub const INTERVAL_MULTIPLIER_SMALL_N: i64 = 43;
/// 逓減し終える本数（`INTERVAL_MULTIPLIER_LARGE_N`）。
pub const INTERVAL_MULTIPLIER_LARGE_N: i64 = 150;
/// 実測の被覆率による自己補正の強さ（`INTERVAL_COVERAGE_ADJUST_GAIN`）。
pub const INTERVAL_COVERAGE_ADJUST_GAIN: f64 = 0.5;
/// 自己補正の係数の範囲（`INTERVAL_COVERAGE_ADJUST_BOUNDS`）。
pub const INTERVAL_COVERAGE_ADJUST_BOUNDS: (f64, f64) = (0.85, 1.20);
/// 経験分位点を使うのに要る、7 日リターンの本数（`MIN_QUANTILE_SAMPLES`）。
pub const MIN_QUANTILE_SAMPLES: usize = 20;
/// 経験分位点が潰れているとみなす幅（`DEGENERATE_INTERVAL_EPSILON`）。
pub const DEGENERATE_INTERVAL_EPSILON: f64 = 1e-6;
/// 区間の片側の幅の下限（`MIN_INTERVAL_HALF_WIDTH`）。
pub const MIN_INTERVAL_HALF_WIDTH: f64 = 0.005;
/// 頑健な σ に要る、欠けをまたがないリターンの本数（`MIN_SIGMA_SAMPLES`）。
pub const MIN_SIGMA_SAMPLES: usize = 10;

/// 価格の点（日付, 1 グラムあたりの値段）。Python の `tuple[date, float]`。
pub type PricePoint = (NaiveDate, f64);
/// 1 日あたりの対数リターンと、経過日数。Python の `tuple[float, int]`。
pub type DailyReturn = (f64, i64);

/// 予測区間の求め方（Python の文字のまま。答えの `interval_method`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntervalMethod {
    /// 経験分位点（`"empirical"`）。
    Empirical,
    /// 正規近似（`"normal_approx"`）。
    NormalApprox,
}

impl IntervalMethod {
    /// Python の文字（`"empirical"`・`"normal_approx"`）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Empirical => "empirical",
            Self::NormalApprox => "normal_approx",
        }
    }
}

/// `horizon_interval` の答え（Python の 5 つ組: 下限, 上限, 求め方, 本数, 補正係数）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Interval {
    /// horizon 日先の対数リターンの下限。
    pub lower: f64,
    /// 上限。
    pub upper: f64,
    /// 求め方。
    pub method: IntervalMethod,
    /// 使った 7 日リターンの本数。
    pub samples: usize,
    /// 掛けた補正係数。
    pub multiplier: f64,
}

/// `interval_width_multiplier(sample_count, measured_coverage=…, nominal_prob=…)`（区間の幅に掛ける補正係数）。
///
/// 本数 43 以下は `FORECAST_INTERVAL_WIDTH_MULTIPLIER`、150 以上は `…_MIN`、間は線形。実測の被覆率が有限なら
/// `1 − 0.5 × (被覆率 − 名目)` を 0.85〜1.20 に丸めて掛ける。
pub fn interval_width_multiplier(
    sample_count: i64,
    measured_coverage: Option<f64>,
    nominal_prob: f64,
    config: &ForecastConfig,
) -> f64 {
    let (small, large) = (INTERVAL_MULTIPLIER_SMALL_N, INTERVAL_MULTIPLIER_LARGE_N);
    let (high, low) = (
        config.interval_width_multiplier,
        config.interval_width_multiplier_min,
    );
    let base = if sample_count <= small {
        high
    } else if sample_count >= large {
        low
    } else {
        // Python の int / int（小さい整数どうしは f64 の割り算と同じ）。
        let ratio = (sample_count - small) as f64 / (large - small) as f64;
        high + (low - high) * ratio
    };
    let Some(coverage) = measured_coverage.filter(|c| c.is_finite()) else {
        return base;
    };
    let factor = 1.0 - INTERVAL_COVERAGE_ADJUST_GAIN * (coverage - nominal_prob);
    let (lower_bound, upper_bound) = INTERVAL_COVERAGE_ADJUST_BOUNDS;
    let factor = py_min(py_max(factor, lower_bound), upper_bound);
    base * factor
}

/// `date.fromisoformat(text)`（Python 3.13。`Modules/_datetimemodule.c` の `parse_isoformat_date`）。読めなければ `None`。
///
/// 長さ（UTF-8 のバイト数）が 7・8・10 のものだけを読む: `YYYY-MM-DD`・`YYYYMMDD`・`YYYY-Www-D`・`YYYYWwwD`・
/// `YYYY-Www`・`YYYYWww`。Python は最後まで読んだかを確かめないので、`20260601xx`（10 バイト）も 2026-06-01 になる。
/// 年は 1〜9999、月日はその月にある日だけ。
pub fn python_date_fromisoformat(text: &str) -> Option<NaiveDate> {
    let bytes = text.as_bytes();
    if !matches!(bytes.len(), 7 | 8 | 10) {
        return None;
    }
    // C の文字列の終わり（NUL）の先は読まない。
    let at = |i: usize| bytes.get(i).copied().unwrap_or(0);
    let digits = |start: usize, count: usize| -> Option<u32> {
        (start..start + count).try_fold(0u32, |value, i| {
            let byte = at(i);
            byte.is_ascii_digit()
                .then(|| value * 10 + u32::from(byte - b'0'))
        })
    };
    let year = digits(0, 4)?;
    let separator = at(4) == b'-';
    let mut p = if separator { 5 } else { 4 };
    if at(p) == b'W' {
        p += 1;
        let week = digits(p, 2)?;
        p += 2;
        let day = if p < bytes.len() {
            if separator {
                if at(p) != b'-' {
                    return None;
                }
                p += 1;
            }
            digits(p, 1)?
        } else {
            1
        };
        return iso_week_date(year, week, day);
    }
    let month = digits(p, 2)?;
    p += 2;
    if separator {
        if at(p) != b'-' {
            return None;
        }
        p += 1;
    }
    let day = digits(p, 2)?;
    if !(1..=9999).contains(&year) {
        return None;
    }
    NaiveDate::from_ymd_opt(i32::try_from(year).ok()?, month, day)
}

/// ISO の週の日付（`iso_to_ymd`）。年は 1〜9999、週は 1〜52（53 は、その年が 53 週あるときだけ）、曜日は 1〜7。
/// 出た日付の年も 1〜9999 でなければ読めない（`new_date` の確かめ）。
fn iso_week_date(year: u32, week: u32, day: u32) -> Option<NaiveDate> {
    if !(1..=9999).contains(&year) || !(1..=7).contains(&day) {
        return None;
    }
    let weekday = Weekday::try_from(u8::try_from(day - 1).ok()?).ok()?;
    let date = NaiveDate::from_isoywd_opt(i32::try_from(year).ok()?, week, weekday)?;
    (1..=9999).contains(&date.year()).then_some(date)
}

/// `parse_price_history(history_items)`（履歴を（日付, 値段）の日付の昇順にする）。
///
/// 日付が文字でない・値段が無い（`None`）行は飛ばし、日付が読めない・値段が `float()` で読めない行も飛ばす
/// （`TypeError`・`ValueError` を握りつぶす）。値段は 0 より大きいものだけ（NaN は落ち、無限大は残る）。並べ替えは日付だけで
/// 比べる安定な並べ替え（同じ日付は元の順）。辞書でない行は `AttributeError`（Python の `item.get` と同じ）。
pub fn parse_price_history(history_items: &[Value]) -> Result<Vec<PricePoint>, Crash> {
    let mut series = Vec::new();
    for item in history_items {
        let map = as_dict(item)?;
        let Some(Value::String(raw_date)) = map.get("date") else {
            continue;
        };
        let raw_price = match map.get("price_per_gram") {
            None | Some(Value::Null) => continue,
            Some(value) => value,
        };
        let Some(parsed_date) = python_date_fromisoformat(raw_date) else {
            continue;
        };
        let Some(price) = py_float(raw_price) else {
            continue;
        };
        if price > 0.0 {
            series.push((parsed_date, price));
        }
    }
    Ok(stable_sorted(&series, &|a: &PricePoint, b: &PricePoint| {
        a.0 < b.0
    }))
}

/// `build_return_series(series)`（（1 日あたりの対数リターン, 経過日数）の並び）。
///
/// 欠けをまたぐ組は経過日数で割る。経過が 1 日未満（同じ日付）の組は飛ばす。`math.log` が例外になる比（0 に潰れたもの）は
/// そのまま例外にする。
pub fn build_return_series(series: &[PricePoint]) -> Result<Vec<DailyReturn>, Crash> {
    let mut returns = Vec::new();
    for pair in series.windows(2) {
        let ((prev_date, prev_price), (curr_date, curr_price)) = (pair[0], pair[1]);
        let elapsed = (curr_date - prev_date).num_days();
        if elapsed < 1 || prev_price <= 0.0 || curr_price <= 0.0 {
            continue;
        }
        let log_return = py_log(curr_price / prev_price)?;
        returns.push((log_return / elapsed as f64, elapsed));
    }
    Ok(returns)
}

/// `contiguous_returns(returns)`（経過 1 日のリターンだけ）。
pub fn contiguous_returns(returns: &[DailyReturn]) -> Vec<f64> {
    returns
        .iter()
        .filter(|(_, elapsed)| *elapsed == 1)
        .map(|(value, _)| *value)
        .collect()
}

/// `robust_daily_sigma(returns)`（外れ値に強い日次の σ）。
///
/// 経過 1 日のリターンが 10 本未満なら全部のリターンを使い、2 本未満なら 0。MAD×1.4826（MAD が 0 なら `pstdev`）。
pub fn robust_daily_sigma(returns: &[DailyReturn]) -> Result<f64, Crash> {
    let mut clean = contiguous_returns(returns);
    if clean.len() < MIN_SIGMA_SAMPLES {
        clean = returns.iter().map(|(value, _)| *value).collect();
    }
    if clean.len() < 2 {
        return Ok(0.0);
    }
    let center = median(&clean)?;
    let deviations: Vec<f64> = clean.iter().map(|value| (value - center).abs()).collect();
    let mad = median(&deviations)?;
    if mad > 0.0 {
        return Ok(MAD_TO_SIGMA * mad);
    }
    pstdev(&clean)
}

/// `int(math.floor(x))` を、並びの位置として使う（Python の整数は大きさに限りが無いが、並びの位置は `Py_ssize_t` まで）。
fn floor_index(x: f64) -> Result<i64, Crash> {
    if x.is_nan() {
        return Err(Crash::new(
            "ValueError",
            "cannot convert float NaN to integer",
        ));
    }
    if x.is_infinite() {
        return Err(Crash::new(
            "OverflowError",
            "cannot convert float infinity to integer",
        ));
    }
    let floored = x.floor();
    // 2^63 以上は Python の並びの位置にできない（見立ての文。予測の計算では起きない）。`i64::MAX as f64` は 2^63。
    if floored >= i64::MAX as f64 || floored < i64::MIN as f64 {
        return Err(Crash::new(
            "IndexError",
            "cannot fit 'int' into an index-sized integer",
        ));
    }
    Ok(floored as i64)
}

/// `values[index]`（Python の並びの位置。負なら後ろから数える。外なら `IndexError`）。
pub fn python_index(values: &[f64], index: i64) -> Result<f64, Crash> {
    let length = values.len() as i64;
    let resolved = if index < 0 { index + length } else { index };
    usize::try_from(resolved)
        .ok()
        .and_then(|i| values.get(i).copied())
        .ok_or_else(|| Crash::new("IndexError", "list index out of range"))
}

/// `_percentile(sorted_values, prob)`（線形補間つきの分位点）。空なら 0、1 つならそれ。
pub fn percentile(sorted_values: &[f64], prob: f64) -> Result<f64, Crash> {
    if sorted_values.is_empty() {
        return Ok(0.0);
    }
    if sorted_values.len() == 1 {
        return Ok(sorted_values[0]);
    }
    let last = sorted_values.len() as i64 - 1;
    let position = prob * last as f64;
    let lower_index = floor_index(position)?;
    let upper_index = lower_index.saturating_add(1).min(last);
    let weight = position - lower_index as f64;
    let low = python_index(sorted_values, lower_index)?;
    let high = python_index(sorted_values, upper_index)?;
    Ok(low * (1.0 - weight) + high * weight)
}

/// `base_date.fromordinal(base_date.toordinal() + days)`（年が 9999 を超えたら `ValueError`）。
fn shift_date(base: NaiveDate, days: i64) -> Result<NaiveDate, Crash> {
    let out_of_range = || Crash::new("OverflowError", "date value out of range");
    let shifted = u64::try_from(days)
        .ok()
        .and_then(|days| base.checked_add_days(Days::new(days)))
        .ok_or_else(out_of_range)?;
    if shifted.year() > 9999 {
        return Err(Crash::new(
            "ValueError",
            format!("year {} is out of range", shifted.year()),
        ));
    }
    Ok(shifted)
}

/// `horizon_log_returns(series, horizon_days)`（ちょうど horizon 日離れた組の対数リターン。重なりあり）。
///
/// 同じ日付が 2 つあれば、後ろの値段を使う（Python の辞書と同じ）。horizon が 1 未満なら空。
pub fn horizon_log_returns(series: &[PricePoint], horizon_days: i64) -> Result<Vec<f64>, Crash> {
    if horizon_days < 1 {
        return Ok(Vec::new());
    }
    let by_date: HashMap<NaiveDate, f64> = series.iter().copied().collect();
    let mut values = Vec::new();
    for &(base_date, base_price) in series {
        let target = shift_date(base_date, horizon_days)?;
        // Python の `if target_price and base_price > 0`（float の真偽は 0 でないこと。NaN は真）。
        if let Some(&target_price) = by_date.get(&target)
            && target_price != 0.0
            && base_price > 0.0
        {
            values.push(py_log(target_price / base_price)?);
        }
    }
    Ok(values)
}

/// `horizon_interval(series, returns, horizon_days=…, interval_prob=…, measured_coverage=…)`（horizon 日先の対数リターンの区間）。
///
/// 7 日リターンが 20 本以上あれば、平均を引いてから線形補間の分位点（下は `tail`、上は `1 − tail`）に補正係数を掛ける。
/// 幅が潰れていれば（1e-6 以下）、または本数が足りなければ、正規近似 `z × σ × √horizon × 補正係数`（片側 0.005 以上）。
pub fn horizon_interval(
    series: &[PricePoint],
    returns: &[DailyReturn],
    horizon_days: i64,
    interval_prob: f64,
    measured_coverage: Option<f64>,
    config: &ForecastConfig,
) -> Result<Interval, Crash> {
    let tail = py_max(0.0, py_min(0.5, (1.0 - interval_prob) / 2.0));
    let raw_samples = horizon_log_returns(series, horizon_days)?;
    let multiplier = interval_width_multiplier(
        raw_samples.len() as i64,
        measured_coverage,
        interval_prob,
        config,
    );
    if raw_samples.len() >= MIN_QUANTILE_SAMPLES {
        let mean = fmean(&raw_samples)?;
        let centered: Vec<f64> = raw_samples.iter().map(|value| value - mean).collect();
        let samples = sorted(&centered);
        let lower = percentile(&samples, tail)? * multiplier;
        let upper = percentile(&samples, 1.0 - tail)? * multiplier;
        if (upper - lower) > DEGENERATE_INTERVAL_EPSILON {
            return Ok(Interval {
                lower,
                upper,
                method: IntervalMethod::Empirical,
                samples: samples.len(),
                multiplier,
            });
        }
    }
    let sigma = robust_daily_sigma(returns)?;
    let z = normal_quantile(1.0 - tail);
    let half_width = z * sigma * py_sqrt(horizon_days as f64)? * multiplier;
    let half_width = py_max(half_width, MIN_INTERVAL_HALF_WIDTH);
    Ok(Interval {
        lower: -half_width,
        upper: half_width,
        method: IntervalMethod::NormalApprox,
        samples: raw_samples.len(),
        multiplier,
    })
}

/// Acklam の有理近似の係数（Python の文字のまま写す。f64 への読み方は Rust も Python も正しく丸める）。
#[allow(clippy::excessive_precision)]
const ACKLAM_A: [f64; 6] = [
    -3.969683028665376e01,
    2.209460984245205e02,
    -2.759285104469687e02,
    1.383577518672690e02,
    -3.066479806614716e01,
    2.506628277459239e00,
];
#[allow(clippy::excessive_precision)]
const ACKLAM_B: [f64; 5] = [
    -5.447609879822406e01,
    1.615858368580409e02,
    -1.556989798598866e02,
    6.680131188771972e01,
    -1.328068155288572e01,
];
#[allow(clippy::excessive_precision)]
const ACKLAM_C: [f64; 6] = [
    -7.784894002430293e-03,
    -3.223964580411365e-01,
    -2.400758277161838e00,
    -2.549732539343734e00,
    4.374664141464968e00,
    2.938163982698783e00,
];
#[allow(clippy::excessive_precision)]
const ACKLAM_D: [f64; 4] = [
    7.784695709041462e-03,
    3.224671290700398e-01,
    2.445134137142996e00,
    3.754408661907416e00,
];

/// 裾の有理式（`_normal_quantile` の `prob < plow` と `prob > phigh` の枝。Python と同じ順に掛けて足す）。
fn acklam_tail(q: f64) -> f64 {
    let (c, d) = (ACKLAM_C, ACKLAM_D);
    let numerator = ((((c[0] * q + c[1]) * q + c[2]) * q + c[3]) * q + c[4]) * q + c[5];
    let denominator = (((d[0] * q + d[1]) * q + d[2]) * q + d[3]) * q + 1.0;
    numerator / denominator
}

/// `_normal_quantile(prob)`（標準正規分布の分位点。Acklam の有理近似）。
///
/// prob を 1e-6〜1−1e-6 に丸めてから、裾（0.02425 未満と 1−0.02425 超）と真ん中で式を分ける。裾の `math.log`・`math.sqrt`
/// の引数は正の有限の値なので例外にならず、libm の `log` と正しく丸めた平方根がそのまま答えになる。
pub fn normal_quantile(prob: f64) -> f64 {
    let prob = py_min(py_max(prob, 1e-6), 1.0 - 1e-6);
    let (plow, phigh) = (0.02425, 1.0 - 0.02425);
    if prob < plow {
        let q = (-2.0 * prob.ln()).sqrt();
        return acklam_tail(q);
    }
    if prob > phigh {
        let q = (-2.0 * (1.0 - prob).ln()).sqrt();
        return -acklam_tail(q);
    }
    let (a, b) = (ACKLAM_A, ACKLAM_B);
    let q = prob - 0.5;
    let r = q * q;
    let numerator = (((((a[0] * r + a[1]) * r + a[2]) * r + a[3]) * r + a[4]) * r + a[5]) * q;
    let denominator = ((((b[0] * r + b[1]) * r + b[2]) * r + b[3]) * r + b[4]) * r + 1.0;
    numerator / denominator
}

/// `count_gaps(series)`（2 日以上あいている箇所の数）。
pub fn count_gaps(series: &[PricePoint]) -> usize {
    series
        .windows(2)
        .filter(|pair| (pair[1].0 - pair[0].0).num_days() > 1)
        .count()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    /// `date.fromisoformat` の読み方（3.11 からの形と、最後まで読まないところ）。
    #[test]
    fn dates_are_read_like_python_313() {
        for (text, want) in [
            ("2026-06-01", Some("2026-06-01")),
            ("20260601", Some("2026-06-01")),
            ("20260601xx", Some("2026-06-01")),
            ("2026-W23-3", Some("2026-06-03")),
            ("2026W233", Some("2026-06-03")),
            ("2026-W23", Some("2026-06-01")),
            ("2026W23", Some("2026-06-01")),
            ("2025-W53-1", None),
            ("2026-W53-1", Some("2026-12-28")),
            ("2020-W53-1", Some("2020-12-28")),
            ("2026-02-30", None),
            ("2026-13-01", None),
            ("0000-01-01", None),
            ("2026-06-1", None),
            ("2026/06/01", None),
            ("2026-0601-", None),
            ("", None),
            ("not-a-date", None),
            ("9999-W52-6", None),
        ] {
            assert_eq!(python_date_fromisoformat(text), want.map(day), "{text:?}");
        }
    }

    /// 履歴の読み方: 読めない行を飛ばし、日付で並べる（同じ日付は元の順）。辞書でない行は AttributeError。
    #[test]
    fn history_rows_are_filtered_and_sorted() {
        let items = [
            json!({"date": "2026-06-03", "price_per_gram": 105.0}),
            json!({"date": "2026-06-01", "price_per_gram": 100.0}),
            json!({"date": "not-a-date", "price_per_gram": 100.0}),
            json!({"date": "2026-06-02", "price_per_gram": -5.0}),
            json!({"date": "2026-06-04", "price_per_gram": null}),
            json!({"price_per_gram": 100.0}),
            json!({"date": "2026-06-01", "price_per_gram": "101.5"}),
        ];
        let series = parse_price_history(&items).unwrap();
        assert_eq!(
            series,
            [
                (day("2026-06-01"), 100.0),
                (day("2026-06-01"), 101.5),
                (day("2026-06-03"), 105.0)
            ]
        );
        let crash = parse_price_history(&[json!([1, 2])]).unwrap_err();
        assert_eq!(crash.kind, "AttributeError");
        assert_eq!(crash.message, "'list' object has no attribute 'get'");
    }

    /// 経過日数で割ること、同じ日付を飛ばすこと、欠けを数えること。
    #[test]
    fn returns_and_gaps() {
        let series = [
            (day("2026-06-01"), 100.0),
            (day("2026-06-01"), 105.0),
            (day("2026-06-02"), 110.0),
            (day("2026-06-05"), 110.0),
        ];
        let returns = build_return_series(&series).unwrap();
        assert_eq!(returns.len(), 2);
        assert_eq!(returns[0].1, 1);
        assert_eq!(returns[1], (0.0, 3));
        assert_eq!(count_gaps(&series), 1);
        assert_eq!(contiguous_returns(&returns).len(), 1);
    }

    /// 分位点: 空は 0、1 つはそれ、線形補間、負の位置は後ろから、外は IndexError、NaN は ValueError。
    #[test]
    fn percentiles_follow_python_indexing() {
        assert_eq!(percentile(&[], 0.1).unwrap(), 0.0);
        assert_eq!(percentile(&[1.5], 0.9).unwrap(), 1.5);
        assert_eq!(percentile(&[1.0, 2.0, 3.0], 0.5).unwrap(), 2.0);
        assert_eq!(percentile(&[1.0, 2.0, 3.0], 1.0).unwrap(), 3.0);
        assert_eq!(percentile(&[1.0, 2.0, 3.0], -0.5).unwrap(), 3.0);
        assert_eq!(
            percentile(&[1.0, 2.0, 3.0], 1.5).unwrap_err().kind,
            "IndexError"
        );
        assert_eq!(
            percentile(&[1.0, 2.0], f64::NAN).unwrap_err().kind,
            "ValueError"
        );
        assert_eq!(
            percentile(&[1.0, 2.0], f64::INFINITY).unwrap_err().kind,
            "OverflowError"
        );
    }

    /// 正規分位点は真ん中で 0、対称で、裾の枝も通る。
    #[test]
    fn normal_quantile_is_symmetric() {
        assert_eq!(normal_quantile(0.5), 0.0);
        assert!((normal_quantile(0.975) - 1.959964).abs() < 1e-4);
        // 0.1 − 0.5 と 0.9 − 0.5 は最後のビットまで同じ大きさとは限らない（Python のテストも近さで比べている）。
        assert!((normal_quantile(0.1) + normal_quantile(0.9)).abs() < 1e-12);
        assert!(normal_quantile(0.01) < -2.3);
        assert!(normal_quantile(0.99) > 2.3);
        assert_eq!(normal_quantile(0.0), normal_quantile(1e-6));
        assert!(normal_quantile(f64::NAN).is_nan());
    }

    /// 補正係数: 本数で逓減し、被覆率で 0.85〜1.20 倍。NaN の被覆率は無視する。
    #[test]
    fn width_multiplier_follows_the_curve() {
        let config = ForecastConfig::default();
        assert_eq!(interval_width_multiplier(10, None, 0.8, &config), 1.35);
        assert_eq!(interval_width_multiplier(500, None, 0.8, &config), 1.10);
        assert_eq!(
            interval_width_multiplier(10, Some(f64::NAN), 0.8, &config),
            1.35
        );
        assert_eq!(
            interval_width_multiplier(10, Some(0.0), 0.8, &config),
            1.35 * 1.20
        );
        assert_eq!(
            interval_width_multiplier(10, Some(1.5), 0.8, &config),
            1.35 * 0.85
        );
    }
}
