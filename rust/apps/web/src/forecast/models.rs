//! Python の `webapp/forecast_models.py` の写し（7 日先の価格レンジ。`forecast_for_metal` と部品）。
//!
//! Python と同じ 3 つに分けてある: 数字を出す（`fit`）、根拠を日本語にする（`driver_breakdown`）、返す形にする
//! （`payload`）。返すものは [`MetalForecast`]（Python の `_payload` が返す辞書。鍵の並びは [`MetalForecast::to_py`]）。
//!
//! Python が例外を投げるところ（`math` の定義域の外・0 で割る・空の並びの `[-1]`・`None` を `.2f` で書く）は、同じ型の
//! 名前と同じ文の [`Crash`] を返す。本番の材料（DB の値段・為替・ニュース・LLM）からは起きないが、どこで何が起きるかを
//! Python と同じにしておく。

use chrono::{Datelike, Days, NaiveDate};
use indexmap::IndexMap;
use serde_json::{Map, Value};
use sycs_core::env::Env;

use super::pymath::{
    format_fixed, format_percent, int_text, pstdev, py_exp, py_min, py_pow, py_round, py_sqrt,
    py_sum, stable_sorted,
};
use super::series::{
    DailyReturn, Interval, IntervalMethod, PricePoint, build_return_series, count_gaps,
    horizon_interval, parse_price_history, robust_daily_sigma,
};
use super::utils::{as_dict, clamp, safe_float};
use super::value::PyValue;
use crate::errors::Crash;

/// モデルの名前（`MODEL_VARIANT`）。
pub const MODEL_VARIANT: &str = "interval_rw_v1";
/// 推定した為替 β を丸める範囲（`FX_BETA_BOUNDS`）。
pub const FX_BETA_BOUNDS: (f64, f64) = (-0.5, 1.5);
/// 直近の誤差が小さいときに信頼度へ足す上限（`FORECAST_ACCURACY_MAX_BONUS`）。
pub const FORECAST_ACCURACY_MAX_BONUS: f64 = 0.05;
/// 直近の誤差が大きいときに信頼度から引く上限（`FORECAST_ACCURACY_MAX_PENALTY`）。
pub const FORECAST_ACCURACY_MAX_PENALTY: f64 = 0.30;
/// ニュースの感情 1 あたりの、1 日の傾き（`_fit` の `news_score * 0.0025`）。
pub const NEWS_WEIGHT: f64 = 0.0025;

/// 日付の文字 → 日次リターン（Python の `dict[str, float]`。入れた順を保ち、同じ鍵は後の値で上書きする）。
pub type ReturnsByDate = IndexMap<String, f64>;

/// 環境変数で変えられる係数（Python の `forecast_series`・`forecast_models` のモジュールの定数）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ForecastConfig {
    /// `FORECAST_INTERVAL_WIDTH_MULTIPLIER`（既定 1.35、下限 0.5）。
    pub interval_width_multiplier: f64,
    /// `FORECAST_INTERVAL_WIDTH_MULTIPLIER_MIN`（既定 1.10、下限 0.5）。
    pub interval_width_multiplier_min: f64,
    /// `FORECAST_LLM_WEIGHT`（既定 0.008、下限 0）。
    pub llm_weight: f64,
    /// `FORECAST_TILT_MAX_PCT_PER_DAY` を 100 で割ったもの（既定 0.15 / 100、下限 0）。
    pub tilt_max_per_day: f64,
    /// `FORECAST_INTERVAL_PROB`（既定 0.8、0.5〜0.99）。
    pub interval_prob: f64,
    /// `FORECAST_FX_BETA_MIN_SAMPLES`（既定 40、下限 20）。
    pub fx_beta_min_samples: i64,
    /// `FORECAST_ACCURACY_GOOD_MAE_PCT`（既定 1.5、下限 0.1）。
    pub accuracy_good_mae_pct: f64,
    /// `FORECAST_ACCURACY_BAD_MAE_PCT`（既定 6.0、下限は GOOD + 0.1）。
    pub accuracy_bad_mae_pct: f64,
    /// `FORECAST_CONFIDENCE_CAP_WITHOUT_ACCURACY`（既定 0.75、0.3〜0.95）。
    pub confidence_cap_without_accuracy: f64,
    /// `FORECAST_WIDTH_REFERENCE_PCT`（既定 12.0、下限 1.0）。
    pub width_reference_pct: f64,
}

impl Default for ForecastConfig {
    /// 環境変数が無いときの値（Python が import のときに作る値と同じ。0.15 / 100 も同じ割り算）。
    fn default() -> Self {
        Self {
            interval_width_multiplier: 1.35,
            interval_width_multiplier_min: 1.10,
            llm_weight: 0.008,
            tilt_max_per_day: 0.15 / 100.0,
            interval_prob: 0.8,
            fx_beta_min_samples: 40,
            accuracy_good_mae_pct: 1.5,
            accuracy_bad_mae_pct: 6.0,
            confidence_cap_without_accuracy: 0.75,
            width_reference_pct: 12.0,
        }
    }
}

impl ForecastConfig {
    /// 環境変数から読む（名前・既定・範囲は Python の `env_float`・`env_int` の呼び方と同じ）。
    pub fn from_env(env: &Env) -> Self {
        let good = env.float("FORECAST_ACCURACY_GOOD_MAE_PCT", 1.5, Some(0.1), None);
        Self {
            interval_width_multiplier: env.float(
                "FORECAST_INTERVAL_WIDTH_MULTIPLIER",
                1.35,
                Some(0.5),
                None,
            ),
            interval_width_multiplier_min: env.float(
                "FORECAST_INTERVAL_WIDTH_MULTIPLIER_MIN",
                1.10,
                Some(0.5),
                None,
            ),
            llm_weight: env.float("FORECAST_LLM_WEIGHT", 0.008, Some(0.0), None),
            tilt_max_per_day: env.float("FORECAST_TILT_MAX_PCT_PER_DAY", 0.15, Some(0.0), None)
                / 100.0,
            interval_prob: env.float("FORECAST_INTERVAL_PROB", 0.8, Some(0.5), Some(0.99)),
            fx_beta_min_samples: env.int("FORECAST_FX_BETA_MIN_SAMPLES", 40, Some(20), None),
            accuracy_good_mae_pct: good,
            accuracy_bad_mae_pct: env.float(
                "FORECAST_ACCURACY_BAD_MAE_PCT",
                6.0,
                Some(good + 0.1),
                None,
            ),
            confidence_cap_without_accuracy: env.float(
                "FORECAST_CONFIDENCE_CAP_WITHOUT_ACCURACY",
                0.75,
                Some(0.3),
                Some(0.95),
            ),
            width_reference_pct: env.float("FORECAST_WIDTH_REFERENCE_PCT", 12.0, Some(1.0), None),
        }
    }
}

/// 金属ごとの為替 β の既定（`FX_BETA_BY_METAL.get(metal_key, 0.35)`）。
pub fn fx_beta_fallback(metal_key: &str) -> f64 {
    match metal_key {
        "gold" => 0.30,
        "silver" => 0.45,
        "platinum" => 0.40,
        _ => 0.35,
    }
}

/// `extract_prices(history_items)`（`safe_float` で読めて 0 より大きい値段だけを順に）。
pub fn extract_prices(history_items: &[Value]) -> Result<Vec<f64>, Crash> {
    let mut prices = Vec::new();
    for item in history_items {
        let map = as_dict(item)?;
        if let Some(value) = safe_float(map.get("price_per_gram"))
            && value > 0.0
        {
            prices.push(value);
        }
    }
    Ok(prices)
}

/// `extract_price_series(history_items)`（（日付の文字, 値段）。日付は文字であることだけを見る。並べ替えない）。
pub fn extract_price_series(history_items: &[Value]) -> Result<Vec<(String, f64)>, Crash> {
    let mut series = Vec::new();
    for item in history_items {
        let map = as_dict(item)?;
        let value = safe_float(map.get("price_per_gram"));
        if let Some(value) = value
            && value > 0.0
            && let Some(Value::String(date)) = map.get("date")
        {
            series.push((date.clone(), value));
        }
    }
    Ok(series)
}

/// `daily_returns_by_date(series)`（隣どうしの単純リターンを、後ろの日付の鍵で。前の値段が 0 以下の組は飛ばす）。
pub fn daily_returns_by_date(series: &[(String, f64)]) -> ReturnsByDate {
    let mut returns = ReturnsByDate::new();
    for pair in series.windows(2) {
        let previous = pair[0].1;
        let (current_date, current) = &pair[1];
        if previous > 0.0 {
            returns.insert(current_date.clone(), (current - previous) / previous);
        }
    }
    returns
}

/// `estimate_fx_beta(metal_returns, fx_returns, fallback=…)`（金属リターン ~ 為替リターン の OLS の傾きと本数）。
///
/// 共通の日付（文字の昇順）が `FORECAST_FX_BETA_MIN_SAMPLES` 未満、為替の分散が 1e-12 以下、傾きが有限でない、のどれかなら
/// `(fallback, 0)`。和は Python の `sum`（補正つき）、`(x − 平均) ** 2` は Python の `**`（libm の `pow`）。
pub fn estimate_fx_beta(
    metal_returns: &ReturnsByDate,
    fx_returns: &ReturnsByDate,
    fallback: f64,
    config: &ForecastConfig,
) -> Result<(f64, usize), Crash> {
    let mut common: Vec<&String> = metal_returns
        .keys()
        .filter(|date| fx_returns.contains_key(*date))
        .collect();
    common.sort();
    if (common.len() as i64) < config.fx_beta_min_samples {
        return Ok((fallback, 0));
    }
    let xs: Vec<f64> = common.iter().map(|date| fx_returns[*date]).collect();
    let ys: Vec<f64> = common.iter().map(|date| metal_returns[*date]).collect();
    let n = xs.len() as f64;
    let mean_x = py_sum(&xs) / n;
    let mean_y = py_sum(&ys) / n;
    let squares = xs
        .iter()
        .map(|x| py_pow(x - mean_x, 2.0))
        .collect::<Result<Vec<f64>, Crash>>()?;
    let variance = py_sum(&squares);
    if variance <= 1e-12 {
        return Ok((fallback, 0));
    }
    let products: Vec<f64> = xs
        .iter()
        .zip(&ys)
        .map(|(x, y)| (x - mean_x) * (y - mean_y))
        .collect();
    let covariance = py_sum(&products);
    let beta = covariance / variance;
    if !beta.is_finite() {
        return Ok((fallback, 0));
    }
    Ok((clamp(beta, FX_BETA_BOUNDS.0, FX_BETA_BOUNDS.1), xs.len()))
}

/// `accuracy_confidence_adjustment(mae_pct)`（直近の平均絶対誤差 % から、信頼度の補正）。
///
/// 無い・有限でない・負なら 0。GOOD 以下で +0.05、BAD 以上で −0.30、間は線形。
pub fn accuracy_confidence_adjustment(mae_pct: Option<f64>, config: &ForecastConfig) -> f64 {
    let Some(mae) = mae_pct.filter(|mae| mae.is_finite() && *mae >= 0.0) else {
        return 0.0;
    };
    let (good, bad) = (config.accuracy_good_mae_pct, config.accuracy_bad_mae_pct);
    if mae <= good {
        return FORECAST_ACCURACY_MAX_BONUS;
    }
    if mae >= bad {
        return -FORECAST_ACCURACY_MAX_PENALTY;
    }
    let span = bad - good;
    let ratio = (mae - good) / span;
    FORECAST_ACCURACY_MAX_BONUS
        - ratio * (FORECAST_ACCURACY_MAX_BONUS + FORECAST_ACCURACY_MAX_PENALTY)
}

/// `coverage_confidence_adjustment(coverage, nominal=…)`（被覆率と名目のずれ×0.5 を、0〜0.15 に丸めて引く）。
///
/// ずれが 0 なら `-0.0`（Python の `-clamp(…)`。根拠の文では `-0.00` と書かれる）。
pub fn coverage_confidence_adjustment(coverage: Option<f64>, nominal: f64) -> f64 {
    let Some(coverage) = coverage.filter(|c| c.is_finite()) else {
        return 0.0;
    };
    let gap = (coverage - nominal).abs();
    -clamp(gap * 0.5, 0.0, 0.15)
}

/// `prices[-min(window, len(prices)):]`（Python のスライス。`window` が 0 なら全部、負なら頭から落とす）。
fn python_tail(prices: &[f64], window: i64) -> &[f64] {
    let length = prices.len() as i64;
    let start = 0i64.saturating_sub(window.min(length));
    let resolved = if start < 0 {
        (start + length).max(0)
    } else {
        start.min(length)
    };
    &prices[usize::try_from(resolved).unwrap_or(0)..]
}

/// 空の並びの `[0]`・`[-1]`（Python の `IndexError`）。
fn index_error() -> Crash {
    Crash::new("IndexError", "list index out of range")
}

/// `daily_trend(prices, window=…)`（直近 window 件の幾何平均の日次成長率。±3%/日に丸める）。
pub fn daily_trend(prices: &[f64], window: i64) -> Result<f64, Crash> {
    if prices.len() < 2 {
        return Ok(0.0);
    }
    let sampled = python_tail(prices, window);
    let (Some(&first), Some(&last)) = (sampled.first(), sampled.last()) else {
        return Err(index_error());
    };
    if first <= 0.0 {
        return Ok(0.0);
    }
    if sampled.len() == 2 {
        return Ok(clamp((last - first) / first, -0.03, 0.03));
    }
    let ratio = last / first;
    if sampled.len() == 1 {
        // 1.0 / (len(sampled) - 1) の 0 割り。
        return Err(Crash::new("ZeroDivisionError", "float division by zero"));
    }
    let steps = (sampled.len() - 1) as f64;
    let geometric_daily = py_pow(ratio, 1.0 / steps)? - 1.0;
    Ok(clamp(geometric_daily, -0.03, 0.03))
}

/// `daily_volatility(prices, window=…)`（直近 window 件の日次リターンの `pstdev`。足りなければ 0.004）。
pub fn daily_volatility(prices: &[f64], window: i64) -> Result<f64, Crash> {
    if prices.len() < 3 {
        return Ok(0.004);
    }
    let sampled = python_tail(prices, window);
    let returns: Vec<f64> = sampled
        .windows(2)
        .filter(|pair| pair[0] > 0.0)
        .map(|pair| (pair[1] - pair[0]) / pair[0])
        .collect();
    if returns.is_empty() {
        return Ok(0.004);
    }
    pstdev(&returns)
}

/// 中心を傾ける 3 つの材料の組（寄与なら 1 日あたりの割合、重みなら 0〜1）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PerSignal {
    /// 為替。
    pub fx: f64,
    /// ニュース。
    pub news: f64,
    /// AI の判定。
    pub llm: f64,
}

impl PerSignal {
    /// 3 つとも同じ値。
    pub const fn all(value: f64) -> Self {
        Self {
            fx: value,
            news: value,
            llm: value,
        }
    }

    /// 合計。
    pub fn sum(self) -> f64 {
        self.fx + self.news + self.llm
    }

    /// 材料ごとに重みを掛ける（重みが 0 なら、符号の付かない 0）。
    fn weighted(self, weights: Self) -> Self {
        let scale = |value: f64, weight: f64| if weight == 0.0 { 0.0 } else { value * weight };
        Self {
            fx: scale(self.fx, weights.fx),
            news: scale(self.news, weights.news),
            llm: scale(self.llm, weights.llm),
        }
    }
}

/// `forecast_for_metal` の入力（Python のキーワード引数のまま。W3-6 が材料から組む）。
#[derive(Clone, Copy, Debug)]
pub struct MetalInputs<'a> {
    /// 金属の鍵（`gold`・`silver`・`platinum`。β の既定を決める）。
    pub metal_key: &'a str,
    /// 値段の履歴（`load_history` の辞書の並び。`date` と `price_per_gram` を読む）。
    pub history_items: &'a [Value],
    /// 何日先まで出すか（本番は 7）。
    pub horizon_days: i64,
    /// 今日（Python は JST の `datetime`。使うのは日付だけ）。
    pub today: NaiveDate,
    /// 為替の日の係数（`fx_signal["daily_factor"]`）。
    pub fx_daily_factor: f64,
    /// ニュースの感情（-1〜1）。
    pub news_score: f64,
    /// 記事の数。
    pub article_count: i64,
    /// 為替が取れたか。
    pub fx_available: bool,
    /// AI の判定のスコア（-1〜1）。
    pub llm_score: f64,
    /// AI の判定の確信度（0〜1）。
    pub llm_confidence: f64,
    /// AI の判定の理由（空なら根拠に出さない）。
    pub llm_rationale: &'a str,
    /// AI の判定が使えたか（Python も受け取るだけで使っていない）。
    pub llm_available: bool,
    /// 為替の日次リターン（日付の文字 → リターン。Python の `None` は空）。
    pub fx_returns_by_date: &'a ReturnsByDate,
    /// 直近の平均絶対誤差 %（答え合わせが無ければ `None`）。
    pub recent_mae_pct: Option<f64>,
    /// 直近の区間の被覆率（無ければ `None`）。
    pub recent_coverage: Option<f64>,
    /// 傾きの実績（`improvement_pct`・`samples`・`baseline_mae_pct`・`model_mae_pct` の辞書。答えにもそのまま返す）。
    pub tilt_effect: Option<&'a Map<String, Value>>,
    /// 実績から決めた材料の重み（[`super::learning`]。`None` ならそのまま使い、根拠にも重みを書かない。Python と同じ）。
    pub weights: Option<PerSignal>,
}

/// 予測の 1 日（`_daily_path` の辞書）。
#[derive(Clone, Debug, PartialEq)]
pub struct DailyPoint {
    /// 日付（`YYYY-MM-DD`）。
    pub date: String,
    /// 中心（round 2）。
    pub price_per_gram: f64,
    /// 前の日の中心との差（round 2。丸める前の中心どうしの差を丸める）。
    pub delta_from_previous: f64,
    /// 下限（round 2）。
    pub lower_price_per_gram: f64,
    /// 上限（round 2）。
    pub upper_price_per_gram: f64,
}

impl DailyPoint {
    /// Python の辞書（鍵の並びは `_daily_path` のとおり）。
    pub fn to_py(&self) -> PyValue {
        PyValue::dict([
            ("date", PyValue::Str(self.date.clone())),
            ("price_per_gram", PyValue::Float(self.price_per_gram)),
            (
                "delta_from_previous",
                PyValue::Float(self.delta_from_previous),
            ),
            (
                "lower_price_per_gram",
                PyValue::Float(self.lower_price_per_gram),
            ),
            (
                "upper_price_per_gram",
                PyValue::Float(self.upper_price_per_gram),
            ),
        ])
    }
}

/// 根拠の内訳の 1 行（`driver_breakdown` の辞書）。
#[derive(Clone, Debug, PartialEq)]
pub struct DriverRow {
    /// 見出し。
    pub label: String,
    /// 1 日あたりの %（signal と傾きの上限だけ。round 3）。
    pub value_pct_per_day: Option<f64>,
    /// `primary`・`signal`・`reference`。
    pub role: &'static str,
    /// 説明の文。
    pub detail: String,
}

impl DriverRow {
    fn new(
        label: &str,
        value_pct_per_day: Option<f64>,
        role: &'static str,
        detail: String,
    ) -> Self {
        Self {
            label: label.to_string(),
            value_pct_per_day,
            role,
            detail,
        }
    }

    /// Python の辞書（鍵の並びは label・value_pct_per_day・role・detail）。
    pub fn to_py(&self) -> PyValue {
        PyValue::dict([
            ("label", PyValue::Str(self.label.clone())),
            (
                "value_pct_per_day",
                PyValue::optional_float(self.value_pct_per_day),
            ),
            ("role", PyValue::Str(self.role.to_string())),
            ("detail", PyValue::Str(self.detail.clone())),
        ])
    }
}

/// 1 金属ぶんの予測（Python の `_payload` が返す辞書）。
#[derive(Clone, Debug, PartialEq)]
pub struct MetalForecast {
    /// 今の値段（round 2）。
    pub start_price_per_gram: f64,
    /// 最終日の中心。
    pub projected_price_per_gram: f64,
    /// 最終日の下限。
    pub projected_lower_per_gram: f64,
    /// 最終日の上限。
    pub projected_upper_per_gram: f64,
    /// 最終日の中心の変化率 %（round 3）。
    pub projected_change_pct_7d: f64,
    /// 最終日の下限の変化率 %（round 3）。
    pub projected_lower_change_pct: f64,
    /// 最終日の上限の変化率 %（round 3）。
    pub projected_upper_change_pct: f64,
    /// 区間の名目の確率（`FORECAST_INTERVAL_PROB`）。
    pub interval_prob: f64,
    /// 区間の求め方。
    pub interval_method: IntervalMethod,
    /// 使った 7 日リターンの本数。
    pub interval_samples: usize,
    /// 区間の幅の補正係数（round 4）。
    pub interval_width_multiplier: f64,
    /// 傾きの実績（入力のまま。空の辞書と `None` は `None`）。
    pub tilt_effect: Option<Map<String, Value>>,
    /// 信頼度（round 3）。
    pub confidence: f64,
    /// 中心の傾き %/日（round 4）。
    pub implied_daily_return_pct: f64,
    /// モデルの名前。
    pub model_variant: &'static str,
    /// 為替 β（round 4）。
    pub fx_beta: f64,
    /// β の推定に使った本数（既定なら 0）。
    pub fx_beta_samples: usize,
    /// 日次の σ %（round 4）。
    pub daily_sigma_pct: f64,
    /// 履歴の欠けの数。
    pub history_gaps: usize,
    /// 日ごとの予測。
    pub daily: Vec<DailyPoint>,
    /// 根拠の 1 行ずつの文。
    pub drivers: Vec<String>,
    /// 根拠の内訳。
    pub driver_breakdown: Vec<DriverRow>,
    /// 材料ごとの寄与（1 日あたりの割合。重みを掛ける前。答えには出さず、[`super::learning`] が残す）。
    pub signals: PerSignal,
}

impl MetalForecast {
    /// Python の辞書（`_payload` の鍵の並び。W3-6 はこのあとに `summary` を足す）。
    pub fn to_py(&self) -> PyValue {
        PyValue::dict([
            (
                "start_price_per_gram",
                PyValue::Float(self.start_price_per_gram),
            ),
            (
                "projected_price_per_gram",
                PyValue::Float(self.projected_price_per_gram),
            ),
            (
                "projected_lower_per_gram",
                PyValue::Float(self.projected_lower_per_gram),
            ),
            (
                "projected_upper_per_gram",
                PyValue::Float(self.projected_upper_per_gram),
            ),
            (
                "projected_change_pct_7d",
                PyValue::Float(self.projected_change_pct_7d),
            ),
            (
                "projected_lower_change_pct",
                PyValue::Float(self.projected_lower_change_pct),
            ),
            (
                "projected_upper_change_pct",
                PyValue::Float(self.projected_upper_change_pct),
            ),
            ("interval_prob", PyValue::Float(self.interval_prob)),
            (
                "interval_method",
                PyValue::Str(self.interval_method.as_str().to_string()),
            ),
            ("interval_samples", PyValue::count(self.interval_samples)),
            (
                "interval_width_multiplier",
                PyValue::Float(self.interval_width_multiplier),
            ),
            (
                "tilt_effect",
                self.tilt_effect
                    .clone()
                    .map_or(PyValue::None, |map| PyValue::Json(Value::Object(map))),
            ),
            ("confidence", PyValue::Float(self.confidence)),
            (
                "implied_daily_return_pct",
                PyValue::Float(self.implied_daily_return_pct),
            ),
            (
                "model_variant",
                PyValue::Str(self.model_variant.to_string()),
            ),
            ("fx_beta", PyValue::Float(self.fx_beta)),
            ("fx_beta_samples", PyValue::count(self.fx_beta_samples)),
            ("daily_sigma_pct", PyValue::Float(self.daily_sigma_pct)),
            ("history_gaps", PyValue::count(self.history_gaps)),
            (
                "daily",
                PyValue::List(self.daily.iter().map(DailyPoint::to_py).collect()),
            ),
            (
                "drivers",
                PyValue::List(self.drivers.iter().cloned().map(PyValue::Str).collect()),
            ),
            (
                "driver_breakdown",
                PyValue::List(self.driver_breakdown.iter().map(DriverRow::to_py).collect()),
            ),
        ])
    }
}

/// 予測期間の最終日の値と、今の値段からの変化率（`_Projection`）。
#[derive(Clone, Copy, Debug)]
struct Projection {
    center: f64,
    lower: f64,
    upper: f64,
    change_pct: f64,
    lower_change_pct: f64,
    upper_change_pct: f64,
}

/// 1 金属ぶんの「当てはめた数字」一式（`_Fit`）。
#[derive(Clone, Debug)]
struct Fit {
    history_points: usize,
    start_price: f64,
    sigma: f64,
    gaps: usize,
    fx_beta: f64,
    beta_samples: usize,
    /// 材料ごとの寄与（重みを掛ける前）。
    signals: PerSignal,
    /// 重みを掛けたあとの寄与。
    components: PerSignal,
    raw_tilt: f64,
    tilt: f64,
    interval: Interval,
    daily: Vec<DailyPoint>,
    projection: Projection,
}

/// `_fx_beta(metal_key, dated_series, fx_returns_by_date)`（日付を文字にしてから単純リターンを作り、β を推定する）。
fn fx_beta(
    metal_key: &str,
    dated_series: &[PricePoint],
    fx_returns_by_date: &ReturnsByDate,
    config: &ForecastConfig,
) -> Result<(f64, usize), Crash> {
    let fallback = fx_beta_fallback(metal_key);
    let str_series: Vec<(String, f64)> = dated_series
        .iter()
        .map(|(date, price)| (iso_date(*date), *price))
        .collect();
    let metal_returns = daily_returns_by_date(&str_series);
    estimate_fx_beta(&metal_returns, fx_returns_by_date, fallback, config)
}

/// `date.isoformat()`（`YYYY-MM-DD`。年は 4 桁に 0 を詰める）。
fn iso_date(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

/// `(today + timedelta(days=offset)).date().isoformat()`（年が 9999 を超えたら `OverflowError`）。
fn date_after(today: NaiveDate, offset: i64) -> Result<String, Crash> {
    let overflow = || Crash::new("OverflowError", "date value out of range");
    let date = u64::try_from(offset)
        .ok()
        .and_then(|days| today.checked_add_days(Days::new(days)))
        .ok_or_else(overflow)?;
    if date.year() > 9999 {
        return Err(overflow());
    }
    Ok(iso_date(date))
}

/// `_daily_path(...)`（中心は傾きで指数的に、区間は √t で広がる）。
fn daily_path(
    start_price: f64,
    tilt: f64,
    interval: &Interval,
    horizon_days: i64,
    today: NaiveDate,
) -> Result<Vec<DailyPoint>, Crash> {
    let mut daily = Vec::new();
    let mut previous_center = start_price;
    for offset in 1..=horizon_days {
        // Python の int / int（小さい整数どうしは f64 の割り算と同じ）。
        let scale = py_sqrt(offset as f64 / horizon_days as f64)?;
        let center = start_price * py_exp(tilt * offset as f64)?;
        let lower = center * py_exp(interval.lower * scale)?;
        let upper = center * py_exp(interval.upper * scale)?;
        daily.push(DailyPoint {
            date: date_after(today, offset)?,
            price_per_gram: py_round(center, 2),
            delta_from_previous: py_round(center - previous_center, 2),
            lower_price_per_gram: py_round(lower, 2),
            upper_price_per_gram: py_round(upper, 2),
        });
        previous_center = center;
    }
    Ok(daily)
}

/// `_projection(daily, start_price)`（最終日の丸めた値と、今の値段からの変化率。日が無ければ `IndexError`）。
fn projection(daily: &[DailyPoint], start_price: f64) -> Result<Projection, Crash> {
    let last = daily.last().ok_or_else(index_error)?;
    let (center, lower, upper) = (
        last.price_per_gram,
        last.lower_price_per_gram,
        last.upper_price_per_gram,
    );
    let usable = start_price > 0.0;
    let percent = |bound: f64| {
        if usable {
            (bound - start_price) / start_price * 100.0
        } else {
            0.0
        }
    };
    Ok(Projection {
        center,
        lower,
        upper,
        change_pct: if usable {
            (center - start_price) / start_price
        } else {
            0.0
        },
        lower_change_pct: percent(lower),
        upper_change_pct: percent(upper),
    })
}

/// `_fit(...)`（Python と同じ順に数字を出す。どこかで例外になれば、Python と同じところで止まる）。
fn fit(
    input: &MetalInputs<'_>,
    dated_series: &[PricePoint],
    returns: &[DailyReturn],
    config: &ForecastConfig,
) -> Result<Fit, Crash> {
    let start_price = dated_series.last().map_or(0.0, |point| point.1);
    let (fx_beta, beta_samples) = fx_beta(
        input.metal_key,
        dated_series,
        input.fx_returns_by_date,
        config,
    )?;
    let signals = PerSignal {
        fx: input.fx_daily_factor * fx_beta,
        news: input.news_score * NEWS_WEIGHT,
        llm: input.llm_score * input.llm_confidence * config.llm_weight,
    };
    let components = input
        .weights
        .map_or(signals, |weights| signals.weighted(weights));
    let raw_tilt = components.sum();
    let tilt = clamp(raw_tilt, -config.tilt_max_per_day, config.tilt_max_per_day);
    let interval = horizon_interval(
        dated_series,
        returns,
        input.horizon_days,
        config.interval_prob,
        input.recent_coverage,
        config,
    )?;
    let daily = daily_path(
        start_price,
        tilt,
        &interval,
        input.horizon_days,
        input.today,
    )?;
    let sigma = robust_daily_sigma(returns)?;
    let gaps = count_gaps(dated_series);
    let projection = projection(&daily, start_price)?;
    Ok(Fit {
        history_points: dated_series.len(),
        start_price,
        sigma,
        gaps,
        fx_beta,
        beta_samples,
        signals,
        components,
        raw_tilt,
        tilt,
        interval,
        daily,
        projection,
    })
}

/// 信頼度の補正（`accuracy_confidence_adjustment` と `coverage_confidence_adjustment` の答え）。
#[derive(Clone, Copy, Debug)]
struct Adjustments {
    accuracy: f64,
    coverage: f64,
}

/// `_confidence_score(...)`（区間の狭さを軸に、材料の揃い具合で足し引きし、0.1〜0.95 に丸める）。
fn confidence_score(
    fit: &Fit,
    input: &MetalInputs<'_>,
    adjustments: Adjustments,
    config: &ForecastConfig,
) -> f64 {
    let half_width_pct = (fit.projection.upper_change_pct - fit.projection.lower_change_pct) / 2.0;
    let width_score = clamp(1.0 - half_width_pct / config.width_reference_pct, 0.0, 1.0);
    let mut confidence = 0.25 + 0.45 * width_score;
    if fit.history_points >= 60 {
        confidence += 0.10;
    } else if fit.history_points >= 30 {
        confidence += 0.05;
    }
    if fit.interval.method == IntervalMethod::Empirical {
        confidence += 0.08;
    }
    if input.fx_available {
        confidence += 0.04;
    }
    if input.article_count >= 8 {
        confidence += 0.04;
    }
    if fit.gaps > 0 {
        confidence -= py_min(0.10, 0.02 * fit.gaps as f64);
    }
    confidence += adjustments.accuracy + adjustments.coverage;
    let has_track_record = input.recent_mae_pct.is_some() || input.recent_coverage.is_some();
    if !has_track_record {
        confidence = py_min(confidence, config.confidence_cap_without_accuracy);
    }
    clamp(confidence, 0.1, 0.95)
}

/// 根拠の見出しと決まった文（Python の文字のまま。基準 `forecast_pure`・`forecast_e2e` の答えに出るので、そこで確かめている）。
mod text {
    pub const CENTER_LABEL: &str = "現在価格(レンジの中心)";
    pub const CENTER_DETAIL: &str = "7日先の価格は現在価格を中心に置くのが実測で最も誤差が小さいため、中心は現在価格に固定し、幅で不確実性を示しています";
    pub const RANGE_LABEL_HEAD: &str = "予測レンジ(";
    pub const FX_LABEL: &str = "USD/JPY感応";
    pub const NEWS_LABEL: &str = "ニュース感応";
    pub const LLM_LABEL: &str = "AI判定感応";
    pub const TILT_CAP_LABEL: &str = "傾きの上限";
    pub const GAPS_LABEL: &str = "データ欠損";
    pub const COVERAGE_LABEL: &str = "直近の的中(区間内に収まった割合)";
    pub const MAE_LABEL: &str = "直近14日の平均誤差";
    pub const NO_RECORD_LABEL: &str = "答え合わせ実績";
    pub const TILT_EFFECT_LABEL: &str = "シグナルの実績(何もしない場合との比較)";
    pub const RATIONALE_LABEL: &str = "AI判定所見";
}

/// `_primary_rows(fit)`（予測値そのものを決めた要因）。
fn primary_rows(fit: &Fit, config: &ForecastConfig) -> Vec<DriverRow> {
    let lower = format_fixed(fit.projection.lower_change_pct, 2, true);
    let upper = format_fixed(fit.projection.upper_change_pct, 2, true);
    let basis = if fit.interval.method == IntervalMethod::Empirical {
        format!("(過去の7日変動{}件の分布から算出", fit.interval.samples)
    } else {
        let sigma = format_fixed(fit.sigma * 100.0, 2, false);
        format!("(データ不足のため日次ボラ{sigma}%\u{d7}\u{221a}7で近似")
    };
    let multiplier = format_fixed(fit.interval.multiplier, 2, false);
    let probability = format_percent(config.interval_prob, 0);
    vec![
        DriverRow::new(
            text::CENTER_LABEL,
            None,
            "primary",
            text::CENTER_DETAIL.to_string(),
        ),
        DriverRow::new(
            &format!("{}{probability})", text::RANGE_LABEL_HEAD),
            None,
            "primary",
            format!("{lower}% \u{301c} {upper}%{basis} / 幅補正\u{d7}{multiplier})"),
        ),
    ]
}

/// `_signal_rows(...)`（中心の傾きへ寄与した 3 つ。1 日あたり % の絶対値の大きい順。同じなら元の順）。
fn signal_rows(fit: &Fit, input: &MetalInputs<'_>) -> Vec<DriverRow> {
    let beta = format_fixed(fit.fx_beta, 3, false);
    let fx_detail = if fit.beta_samples > 0 {
        format!(
            "\u{3b2}={beta}(直近{}日の実データから推定)",
            fit.beta_samples
        )
    } else {
        format!("\u{3b2}={beta}(既定値。推定に必要なデータが不足)")
    };
    let news = format_fixed(input.news_score, 3, true);
    let llm = format_fixed(input.llm_score, 3, true);
    let confidence = format_fixed(input.llm_confidence, 3, false);
    let weight = |pick: fn(PerSignal) -> f64| {
        input.weights.map_or_else(String::new, |weights| {
            format!(" / 実績の重み {}", format_percent(pick(weights), 0))
        })
    };
    let rows = vec![
        DriverRow::new(
            text::FX_LABEL,
            Some(py_round(fit.components.fx * 100.0, 3)),
            "signal",
            format!("{fx_detail}{}", weight(|w| w.fx)),
        ),
        DriverRow::new(
            text::NEWS_LABEL,
            Some(py_round(fit.components.news * 100.0, 3)),
            "signal",
            format!(
                "見出しスコア {news} / {}件{}",
                input.article_count,
                weight(|w| w.news)
            ),
        ),
        DriverRow::new(
            text::LLM_LABEL,
            Some(py_round(fit.components.llm * 100.0, 3)),
            "signal",
            format!("スコア {llm} / 確信度 {confidence}{}", weight(|w| w.llm)),
        ),
    ];
    // rows.sort(key=lambda row: abs(row["value_pct_per_day"]), reverse=True)（安定。同じ大きさは元の順）。
    let magnitude = |row: &DriverRow| row.value_pct_per_day.unwrap_or(0.0).abs();
    let descending = |a: &DriverRow, b: &DriverRow| magnitude(a) > magnitude(b);
    stable_sorted(&rows, &descending)
}

/// `f"{safe_float(…):.2f}"`（値が無ければ Python は `None` を `.2f` で書こうとして `TypeError`）。
fn format_required(value: Option<f64>, precision: usize) -> Result<String, Crash> {
    value
        .map(|number| format_fixed(number, precision, false))
        .ok_or_else(|| {
            Crash::new(
                "TypeError",
                "unsupported format string passed to NoneType.__format__",
            )
        })
}

/// 傾きの実績の行（`_reference_rows` の `if tilt_effect:` の中）。
fn tilt_effect_row(effect: &Map<String, Value>) -> Result<Option<DriverRow>, Crash> {
    let improvement = safe_float(effect.get("improvement_pct"));
    // int(safe_float(…) or 0)（無い・0 は 0。ほかは 0 の方へ切り捨て）。
    let samples = match safe_float(effect.get("samples")) {
        Some(value) if value != 0.0 => value.trunc(),
        _ => 0.0,
    };
    let Some(improvement) = improvement else {
        return Ok(None);
    };
    if samples == 0.0 {
        return Ok(None);
    }
    let verdict = if improvement > 0.0 {
        "改善"
    } else if improvement < 0.0 {
        "悪化"
    } else {
        "変化なし"
    };
    let samples = int_text(samples);
    let baseline = format_required(safe_float(effect.get("baseline_mae_pct")), 2)?;
    let model = format_required(safe_float(effect.get("model_mae_pct")), 2)?;
    let change = format_fixed(improvement, 1, true);
    Ok(Some(DriverRow::new(
        text::TILT_EFFECT_LABEL,
        None,
        "reference",
        format!("直近{samples}件で誤差 {baseline}% \u{2192} {model}%({change}% {verdict})"),
    )))
}

/// `_reference_rows(...)`（参考値。当てはまる条件のぶんだけ増える）。
fn reference_rows(
    fit: &Fit,
    input: &MetalInputs<'_>,
    adjustments: Adjustments,
    config: &ForecastConfig,
) -> Result<Vec<DriverRow>, Crash> {
    let mut rows = Vec::new();
    if fit.raw_tilt.abs() > config.tilt_max_per_day {
        let total = format_fixed(fit.raw_tilt * 100.0, 3, true);
        let cap = format_fixed(config.tilt_max_per_day * 100.0, 2, false);
        rows.push(DriverRow::new(
            text::TILT_CAP_LABEL,
            Some(py_round(fit.tilt * 100.0, 3)),
            "reference",
            format!("シグナル合計 {total}%/日 は上限\u{b1}{cap}%/日 に丸めています"),
        ));
    }
    if fit.gaps > 0 {
        rows.push(DriverRow::new(
            text::GAPS_LABEL,
            None,
            "reference",
            format!(
                "履歴に{}箇所の欠損あり。該当区間は1日あたりへ正規化して扱っています",
                fit.gaps
            ),
        ));
    }
    let probability = format_percent(config.interval_prob, 0);
    if let Some(coverage) = input.recent_coverage {
        let measured = format_percent(coverage, 0);
        let adjustment = format_fixed(adjustments.coverage, 2, true);
        rows.push(DriverRow::new(
            text::COVERAGE_LABEL,
            None,
            "reference",
            format!("{measured}(名目 {probability} / 信頼度を {adjustment} 補正)"),
        ));
    }
    if let Some(mae) = input.recent_mae_pct {
        let error = format_fixed(mae, 2, false);
        let adjustment = format_fixed(adjustments.accuracy, 2, true);
        rows.push(DriverRow::new(
            text::MAE_LABEL,
            None,
            "reference",
            format!("{error}%(信頼度を {adjustment} 補正)"),
        ));
    }
    if input.recent_mae_pct.is_none() && input.recent_coverage.is_none() {
        let cap = format_percent(config.confidence_cap_without_accuracy, 0);
        rows.push(DriverRow::new(
            text::NO_RECORD_LABEL,
            None,
            "reference",
            format!("まだ無し(信頼度の上限を {cap} に制限)"),
        ));
    }
    if let Some(effect) = input.tilt_effect.filter(|map| !map.is_empty())
        && let Some(row) = tilt_effect_row(effect)?
    {
        rows.push(row);
    }
    if !input.llm_rationale.is_empty() {
        rows.push(DriverRow::new(
            text::RATIONALE_LABEL,
            None,
            "reference",
            input.llm_rationale.to_string(),
        ));
    }
    Ok(rows)
}

/// `_drivers(breakdown)`（内訳を、そのまま画面へ出せる 1 行の文にする）。
fn drivers(breakdown: &[DriverRow]) -> Vec<String> {
    breakdown
        .iter()
        .map(|row| {
            let prefix = row
                .value_pct_per_day
                .map(|value| format!("{}%/日 ", format_fixed(value, 3, true)))
                .unwrap_or_default();
            format!("{}: {prefix}({})", row.label, row.detail)
        })
        .collect()
}

/// `forecast_for_metal(...)`（1 金属ぶんの予測レンジ。履歴が足りなければ `None`）。
///
/// 値段の点が 2 つ未満、または隣どうしのリターンが 1 つも作れない（全部同じ日付）なら `Ok(None)`。Python が例外を投げる
/// 入力では、同じ型と文の [`Crash`]。
pub fn forecast_for_metal(
    input: &MetalInputs<'_>,
    config: &ForecastConfig,
) -> Result<Option<MetalForecast>, Crash> {
    let dated_series = parse_price_history(input.history_items)?;
    if dated_series.len() < 2 {
        return Ok(None);
    }
    let returns = build_return_series(&dated_series)?;
    if returns.is_empty() {
        return Ok(None);
    }
    let fit = fit(input, &dated_series, &returns, config)?;
    let adjustments = Adjustments {
        accuracy: accuracy_confidence_adjustment(input.recent_mae_pct, config),
        coverage: coverage_confidence_adjustment(input.recent_coverage, config.interval_prob),
    };
    let confidence = confidence_score(&fit, input, adjustments, config);
    let mut breakdown = primary_rows(&fit, config);
    breakdown.extend(signal_rows(&fit, input));
    breakdown.extend(reference_rows(&fit, input, adjustments, config)?);
    Ok(Some(MetalForecast {
        start_price_per_gram: py_round(fit.start_price, 2),
        projected_price_per_gram: fit.projection.center,
        projected_lower_per_gram: fit.projection.lower,
        projected_upper_per_gram: fit.projection.upper,
        projected_change_pct_7d: py_round(fit.projection.change_pct * 100.0, 3),
        projected_lower_change_pct: py_round(fit.projection.lower_change_pct, 3),
        projected_upper_change_pct: py_round(fit.projection.upper_change_pct, 3),
        interval_prob: config.interval_prob,
        interval_method: fit.interval.method,
        interval_samples: fit.interval.samples,
        interval_width_multiplier: py_round(fit.interval.multiplier, 4),
        tilt_effect: input.tilt_effect.filter(|map| !map.is_empty()).cloned(),
        confidence: py_round(confidence, 3),
        implied_daily_return_pct: py_round(fit.tilt * 100.0, 4),
        model_variant: MODEL_VARIANT,
        fx_beta: py_round(fit.fx_beta, 4),
        fx_beta_samples: fit.beta_samples,
        daily_sigma_pct: py_round(fit.sigma * 100.0, 4),
        history_gaps: fit.gaps,
        drivers: drivers(&breakdown),
        daily: fit.daily,
        driver_breakdown: breakdown,
        signals: fit.signals,
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn history(prices: &[f64]) -> Vec<Value> {
        let start = NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        prices
            .iter()
            .enumerate()
            .map(|(i, price)| {
                let date = start + Days::new(i as u64);
                json!({"date": iso_date(date), "price_per_gram": price})
            })
            .collect()
    }

    fn inputs<'a>(items: &'a [Value], fx: &'a ReturnsByDate) -> MetalInputs<'a> {
        MetalInputs {
            metal_key: "gold",
            history_items: items,
            horizon_days: 7,
            today: NaiveDate::from_ymd_opt(2026, 8, 31).unwrap(),
            fx_daily_factor: 0.0005,
            news_score: 0.1,
            article_count: 5,
            fx_available: true,
            llm_score: 0.2,
            llm_confidence: 0.5,
            llm_rationale: "材料に大きな偏りは無い",
            llm_available: true,
            fx_returns_by_date: fx,
            recent_mae_pct: None,
            recent_coverage: None,
            tilt_effect: None,
            weights: None,
        }
    }

    /// 重みは材料ごとに掛かり、根拠に書かれること。残す寄与は、掛ける前のままであること。
    #[test]
    fn weights_scale_each_signal() {
        let (items, fx) = (history(&[100.0, 101.0, 100.5]), ReturnsByDate::new());
        let config = ForecastConfig::default();
        let mut input = inputs(&items, &fx);
        let plain = forecast_for_metal(&input, &config).unwrap().unwrap();
        assert_eq!(plain.signals.llm, 0.2 * 0.5 * 0.008);
        input.weights = Some(PerSignal {
            fx: 0.0,
            news: 0.0,
            llm: 0.25,
        });
        let made = forecast_for_metal(&input, &config).unwrap().unwrap();
        assert_eq!(made.signals, plain.signals);
        assert_eq!(made.implied_daily_return_pct, 0.02);
        let detail = |label: &str| {
            let row = made.driver_breakdown.iter().find(|row| row.label == label);
            row.unwrap().detail.clone()
        };
        assert_eq!(
            detail(text::LLM_LABEL),
            "スコア +0.200 / 確信度 0.500 / 実績の重み 25%"
        );
        assert!(detail(text::NEWS_LABEL).ends_with("5件 / 実績の重み 0%"));
        input.weights = Some(PerSignal::all(0.0));
        let flat = forecast_for_metal(&input, &config).unwrap().unwrap();
        assert_eq!(flat.projected_price_per_gram, flat.start_price_per_gram);
    }

    /// 既定の係数は、環境変数が無いときの読み方と同じで、Python の 0.15 / 100 は 0.0015 と同じビット。
    #[test]
    fn defaults_match_the_environment_reader() {
        let config = ForecastConfig::default();
        assert_eq!(config, ForecastConfig::from_env(&Env::from_fn(|_| None)));
        assert_eq!(config.tilt_max_per_day.to_bits(), 0.0015_f64.to_bits());
        let custom = ForecastConfig::from_env(&Env::from_fn(|key| match key {
            "FORECAST_ACCURACY_GOOD_MAE_PCT" => Some("7".to_string()),
            "FORECAST_INTERVAL_PROB" => Some("2".to_string()),
            "FORECAST_FX_BETA_MIN_SAMPLES" => Some("3".to_string()),
            _ => None,
        }));
        assert_eq!(custom.accuracy_bad_mae_pct, 7.1);
        assert_eq!(custom.interval_prob, 0.99);
        assert_eq!(custom.fx_beta_min_samples, 20);
    }

    /// 点が 2 つ未満・同じ日付だけなら作らない。2 点あれば正規近似の最小幅で作る。
    #[test]
    fn too_short_histories_give_none() {
        let fx = ReturnsByDate::new();
        let config = ForecastConfig::default();
        let one = history(&[100.0]);
        assert_eq!(
            forecast_for_metal(&inputs(&one, &fx), &config).unwrap(),
            None
        );
        let same_day = [
            json!({"date": "2026-06-01", "price_per_gram": 100.0}),
            json!({"date": "2026-06-01", "price_per_gram": 101.0}),
        ];
        assert_eq!(
            forecast_for_metal(&inputs(&same_day, &fx), &config).unwrap(),
            None
        );
        let two = history(&[100.0, 101.0]);
        let made = forecast_for_metal(&inputs(&two, &fx), &config)
            .unwrap()
            .unwrap();
        assert_eq!(made.interval_method, IntervalMethod::NormalApprox);
        assert_eq!(made.daily.len(), 7);
        assert_eq!(made.daily[6].date, "2026-09-07");
        assert_eq!(made.start_price_per_gram, 101.0);
    }

    /// 根拠の並び: primary 2・signal 3（大きい順）・reference（実績なし・AI 判定所見）。
    #[test]
    fn breakdown_follows_python_order() {
        let fx = ReturnsByDate::new();
        let config = ForecastConfig::default();
        let prices: Vec<f64> = (0..60).map(|i| 5000.0 + f64::from(i % 7) * 13.0).collect();
        let items = history(&prices);
        let made = forecast_for_metal(&inputs(&items, &fx), &config)
            .unwrap()
            .unwrap();
        let labels: Vec<&str> = made
            .driver_breakdown
            .iter()
            .map(|row| row.label.as_str())
            .collect();
        assert_eq!(
            labels,
            [
                text::CENTER_LABEL,
                "予測レンジ(80%)",
                text::LLM_LABEL,
                text::NEWS_LABEL,
                text::FX_LABEL,
                text::NO_RECORD_LABEL,
                text::RATIONALE_LABEL,
            ]
        );
        assert_eq!(
            made.drivers[2],
            "AI判定感応: +0.080%/日 (スコア +0.200 / 確信度 0.500)"
        );
        assert_eq!(
            made.drivers[5],
            "答え合わせ実績: (まだ無し(信頼度の上限を 75% に制限))"
        );
        assert!(made.confidence <= 0.75);
    }

    /// 傾きの実績: 標本が 0 なら出さず、基準の誤差が無ければ TypeError（Python が None を .2f で書く）。
    #[test]
    fn tilt_effect_rows_follow_python() {
        let zero = json!({"improvement_pct": 5.0, "samples": 0});
        assert_eq!(tilt_effect_row(zero.as_object().unwrap()).unwrap(), None);
        let missing = json!({"improvement_pct": 5.0, "samples": 3, "model_mae_pct": 1.0});
        let crash = tilt_effect_row(missing.as_object().unwrap()).unwrap_err();
        assert_eq!(crash.kind, "TypeError");
        let worse = json!({"improvement_pct": -8.0, "samples": 20.7, "baseline_mae_pct": 2.0, "model_mae_pct": 2.16});
        let row = tilt_effect_row(worse.as_object().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(
            row.detail,
            "直近20件で誤差 2.00% \u{2192} 2.16%(-8.0% 悪化)"
        );
    }

    /// 信頼度の補正（GOOD・BAD の端と間、被覆率のずれ。ずれ 0 は -0.0）。
    #[test]
    fn confidence_adjustments_follow_python() {
        let config = ForecastConfig::default();
        assert_eq!(accuracy_confidence_adjustment(None, &config), 0.0);
        assert_eq!(accuracy_confidence_adjustment(Some(-1.0), &config), 0.0);
        assert_eq!(accuracy_confidence_adjustment(Some(f64::NAN), &config), 0.0);
        assert_eq!(accuracy_confidence_adjustment(Some(1.5), &config), 0.05);
        assert_eq!(accuracy_confidence_adjustment(Some(6.0), &config), -0.30);
        assert_eq!(
            coverage_confidence_adjustment(Some(0.8), 0.8).to_bits(),
            (-0.0_f64).to_bits()
        );
        assert_eq!(coverage_confidence_adjustment(Some(0.3), 0.8), -0.15);
        assert_eq!(coverage_confidence_adjustment(Some(f64::NAN), 0.8), 0.0);
    }

    /// 傾き・ボラティリティ（足りないときの既定、窓のスライス、0 割り）。
    #[test]
    fn trend_and_volatility_follow_python() {
        assert_eq!(daily_trend(&[], 14).unwrap(), 0.0);
        assert_eq!(daily_trend(&[100.0, 110.0], 14).unwrap(), 0.03);
        assert_eq!(daily_trend(&[0.0, 100.0, 200.0], 14).unwrap(), 0.0);
        assert_eq!(daily_trend(&[5.0, 5.0, 5.0], 14).unwrap(), 0.0);
        assert_eq!(
            daily_trend(&[100.0, 101.0, 102.0], 1).unwrap_err().kind,
            "ZeroDivisionError"
        );
        assert_eq!(
            daily_trend(&[1.0, 2.0, 3.0], -5).unwrap_err().kind,
            "IndexError"
        );
        assert_eq!(daily_volatility(&[100.0, 101.0], 14).unwrap(), 0.004);
        assert_eq!(daily_volatility(&[100.0; 4], 14).unwrap(), 0.0);
        assert_eq!(daily_volatility(&[0.0, -1.0, 5.0], 14).unwrap(), 0.004);
        assert_eq!(python_tail(&[1.0, 2.0, 3.0], 0), [1.0, 2.0, 3.0]);
        assert_eq!(python_tail(&[1.0, 2.0, 3.0], 2), [2.0, 3.0]);
        assert_eq!(python_tail(&[1.0, 2.0, 3.0], -1), [2.0, 3.0]);
    }
}
