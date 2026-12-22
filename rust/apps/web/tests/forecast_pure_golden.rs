//! 予測の計算（`sycs_webapp::forecast`）が、本物の Python の `webapp/forecast_series.py`・`forecast_models.py`・
//! `forecast_utils.py`（と Python の `round`・`format`・`sum`・`math`・`statistics`）と**ビットまで同じ**答えを返すこと。
//!
//! 基準は `fixtures/forecast_pure/expected.json`（generate.py が cases.json の例を本物の Python に通した答え）。小数は
//! repr の文字（`{"$float": "…"}`）で書いてあり、Rust の答えも repr の文字にしてから比べる（repr は値ごとに 1 つなので、
//! 文字が同じならビットまで同じ。NaN だけは全部 `nan`）。serde_json の小数の読み方（`float_roundtrip` を付けていない）には
//! 頼らず、repr の文字を `str::parse` で正しく丸めて読む。比べるもの:
//!
//! - `forecast_for_metal` の例（60 ほど）: 返す辞書を鍵の並びまで（例外なら型の名前と文）
//! - 部品（区間・σ・分位点・β・信頼度の補正・傾き・ボラティリティ・履歴の読み方・float() の読み方・clip_text）
//! - Python の数の振る舞い（round・f-string・sum・fsum・fmean・median・pstdev・`**`）
//! - libm（基準を作った Python の `math.log`・`math.exp` が受けた値と返した値を、Rust の `ln`・`exp` で出し直す）
//! - 係数の既定（`ForecastConfig::default` と Python のモジュールの定数）

use std::sync::OnceLock;

use chrono::NaiveDate;
use serde_json::{Map, Number, Value, json};
use sycs_core::python_repr::repr_float;
use sycs_webapp::errors::Crash;
use sycs_webapp::forecast::models::{
    accuracy_confidence_adjustment, coverage_confidence_adjustment, daily_returns_by_date,
    estimate_fx_beta, extract_price_series,
};
use sycs_webapp::forecast::pymath::{
    fmean, format_fixed, format_percent, fsum, median, pstdev, py_pow, py_round, py_sum,
};
use sycs_webapp::forecast::series::{
    DailyReturn, PricePoint, build_return_series, count_gaps, horizon_interval,
    horizon_log_returns, interval_width_multiplier, normal_quantile, parse_price_history,
    percentile, robust_daily_sigma,
};
use sycs_webapp::forecast::utils::{clamp, clip_text, safe_float};
use sycs_webapp::forecast::{
    ForecastConfig, MetalInputs, PyValue, ReturnsByDate, daily_trend, daily_volatility,
    extract_prices, forecast_for_metal,
};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/forecast_pure");

/// 基準の部品のうち、`forecast_series.py` のもの。
const SERIES_PARTS: [&str; 9] = [
    "interval_width_multiplier",
    "parse_price_history",
    "build_return_series",
    "robust_daily_sigma",
    "percentile",
    "horizon_log_returns",
    "horizon_interval",
    "normal_quantile",
    "count_gaps",
];
/// `forecast_models.py` と `forecast_utils.py` のもの。
const MODEL_PARTS: [&str; 11] = [
    "extract_prices",
    "extract_price_series",
    "daily_returns_by_date",
    "estimate_fx_beta",
    "accuracy_confidence_adjustment",
    "coverage_confidence_adjustment",
    "daily_trend",
    "daily_volatility",
    "clamp",
    "safe_float",
    "clip_text",
];
/// Python の数の振る舞い。
const NUMBER_PARTS: [&str; 8] = [
    "round", "format", "sum", "fsum", "fmean", "median", "pstdev", "pow",
];

fn read(name: &str) -> Value {
    let path = format!("{DIR}/{name}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{path} が読めません: {e}。基準はリポジトリに固定してある（作り直す道具は無い。docs/CI.ja.md の 3.）"
        )
    });
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path} が JSON として読めません: {e}"))
}

/// 基準（大きいので 1 回だけ読む）。
fn expected() -> &'static Value {
    static DATA: OnceLock<Value> = OnceLock::new();
    DATA.get_or_init(|| read("expected.json"))
}

fn finish(wrong: &[String]) {
    let shown: Vec<&str> = wrong.iter().take(40).map(String::as_str).collect();
    assert!(
        wrong.is_empty(),
        "Python と違う（{} 件。最初の {} 件）:\n{}",
        wrong.len(),
        shown.len(),
        shown.join("\n")
    );
}

/// repr の文字を小数に（`nan`・`inf`・`-inf` も）。
fn parse_repr(text: &str) -> f64 {
    match text {
        "nan" => f64::NAN,
        "inf" => f64::INFINITY,
        "-inf" => f64::NEG_INFINITY,
        other => other
            .parse()
            .unwrap_or_else(|e| panic!("小数として読めない {other:?}: {e}")),
    }
}

fn float(value: &Value) -> f64 {
    let text = value
        .get("$float")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("$float でない: {value}"));
    parse_repr(text)
}

fn optional_float(value: &Value) -> Option<f64> {
    (!value.is_null()).then(|| float(value))
}

fn floats(value: &Value) -> Vec<f64> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("配列でない: {value}"))
        .iter()
        .map(float)
        .collect()
}

fn integer(value: &Value) -> i64 {
    value
        .as_i64()
        .unwrap_or_else(|| panic!("整数でない: {value}"))
}

fn count(value: &Value) -> usize {
    usize::try_from(integer(value)).unwrap_or_else(|_| panic!("負の数: {value}"))
}

fn text(value: &Value) -> &str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("文字でない: {value}"))
}

/// 入力の JSON（`$float` を JSON の数に戻す。JSON の数は NaN・無限大を持てないので、入力の辞書には書かない約束）。
fn json_input(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(json_input).collect()),
        Value::Object(map) if map.len() == 1 && map.contains_key("$float") => {
            let number = float(value);
            Value::Number(
                Number::from_f64(number)
                    .unwrap_or_else(|| panic!("入力の辞書の小数が有限でない: {value}")),
            )
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), json_input(item)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn items(value: &Value) -> Vec<Value> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("配列でない: {value}"))
        .iter()
        .map(json_input)
        .collect()
}

fn date(value: &Value) -> NaiveDate {
    let raw = value
        .get("$date")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("$date でない: {value}"));
    NaiveDate::parse_from_str(raw, "%Y-%m-%d").unwrap()
}

fn series(value: &Value) -> Vec<PricePoint> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|pair| (date(&pair[0]), float(&pair[1])))
        .collect()
}

fn returns(value: &Value) -> Vec<DailyReturn> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|pair| (float(&pair[0]), integer(&pair[1])))
        .collect()
}

fn returns_by_date(value: &Value) -> ReturnsByDate {
    value
        .as_object()
        .unwrap_or_else(|| panic!("辞書でない: {value}"))
        .iter()
        .map(|(key, item)| (key.clone(), float(item)))
        .collect()
}

/// 小数を基準の書き方に（Python の repr の文字）。
fn enc_float(value: f64) -> Value {
    json!({ "$float": repr_float(value) })
}

fn enc_floats(values: &[f64]) -> Value {
    Value::Array(values.iter().copied().map(enc_float).collect())
}

/// JSON の値を基準の書き方に（整数でない数は `$float`）。
fn enc_json(value: &Value) -> Value {
    match value {
        Value::Number(number) if !(number.is_i64() || number.is_u64()) => {
            enc_float(number.as_f64().unwrap())
        }
        Value::Array(items) => Value::Array(items.iter().map(enc_json).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), enc_json(item)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn enc_py(value: &PyValue) -> Value {
    match value {
        PyValue::None => Value::Null,
        PyValue::Bool(flag) => Value::Bool(*flag),
        PyValue::Int(number) => Value::from(*number),
        PyValue::Float(number) => enc_float(*number),
        PyValue::Str(text) => Value::String(text.clone()),
        PyValue::List(items) => Value::Array(items.iter().map(enc_py).collect()),
        PyValue::Dict(pairs) => Value::Object(
            pairs
                .iter()
                .map(|(key, item)| (key.clone(), enc_py(item)))
                .collect::<Map<String, Value>>(),
        ),
        PyValue::Json(inner) => enc_json(inner),
    }
}

fn enc_series(points: &[PricePoint]) -> Value {
    Value::Array(
        points
            .iter()
            .map(|(day, price)| json!([{ "$date": day.format("%Y-%m-%d").to_string() }, enc_float(*price)]))
            .collect(),
    )
}

/// Python の例外の書き方（`{"$raise": 型の名前, "message": str(例外)}`）。
fn raised(crash: &Crash) -> Value {
    json!({ "$raise": crash.kind, "message": crash.message })
}

fn outcome<T>(result: Result<T, Crash>, encode: impl FnOnce(T) -> Value) -> Value {
    match result {
        Ok(value) => encode(value),
        Err(crash) => raised(&crash),
    }
}

/// 2 つの値の最初の違い（辞書は鍵の並びも比べる）。同じなら `None`。
fn first_difference(path: &str, want: &Value, got: &Value) -> Option<String> {
    match (want, got) {
        (Value::Object(a), Value::Object(b)) => {
            let want_keys: Vec<&String> = a.keys().collect();
            let got_keys: Vec<&String> = b.keys().collect();
            if want_keys != got_keys {
                return Some(format!(
                    "{path}: 鍵の並びが違う\n    Python {want_keys:?}\n    Rust   {got_keys:?}"
                ));
            }
            a.iter()
                .find_map(|(key, item)| first_difference(&format!("{path}.{key}"), item, &b[key]))
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                return Some(format!(
                    "{path}: 長さが違う（Python {} / Rust {}）\n    Python {want}\n    Rust   {got}",
                    a.len(),
                    b.len()
                ));
            }
            a.iter()
                .zip(b)
                .enumerate()
                .find_map(|(i, (x, y))| first_difference(&format!("{path}[{i}]"), x, y))
        }
        _ => (want != got).then(|| format!("{path}\n    Python {want}\n    Rust   {got}")),
    }
}

/// 失敗の文に出す、短くした引数。
fn short(value: &Value) -> String {
    let full = value.to_string();
    if full.chars().count() <= 160 {
        full
    } else {
        let head: String = full.chars().take(160).collect();
        format!("{head}…")
    }
}

/// `forecast_for_metal` の入力を、基準の args から持ち主つきで組み直したもの。
struct OwnedInputs {
    metal_key: String,
    history: Vec<Value>,
    horizon_days: i64,
    today: NaiveDate,
    fx_daily_factor: f64,
    news_score: f64,
    article_count: i64,
    fx_available: bool,
    llm_score: f64,
    llm_confidence: f64,
    llm_rationale: String,
    llm_available: bool,
    fx: ReturnsByDate,
    recent_mae_pct: Option<f64>,
    recent_coverage: Option<f64>,
    tilt_effect: Option<Map<String, Value>>,
}

impl OwnedInputs {
    fn from_args(args: &Value) -> Self {
        let today = text(&args["today"]);
        Self {
            metal_key: text(&args["metal_key"]).to_string(),
            history: items(&args["history_items"]),
            horizon_days: integer(&args["horizon_days"]),
            // Python の datetime の isoformat（先頭の 10 文字が、その時差での日付）。
            today: NaiveDate::parse_from_str(&today[..10], "%Y-%m-%d").unwrap(),
            fx_daily_factor: float(&args["fx_daily_factor"]),
            news_score: float(&args["news_score"]),
            article_count: integer(&args["article_count"]),
            fx_available: args["fx_available"].as_bool().unwrap(),
            llm_score: float(&args["llm_score"]),
            llm_confidence: float(&args["llm_confidence"]),
            llm_rationale: text(&args["llm_rationale"]).to_string(),
            llm_available: args["llm_available"].as_bool().unwrap(),
            fx: returns_by_date(&args["fx_returns_by_date"]),
            recent_mae_pct: optional_float(&args["recent_mae_pct"]),
            recent_coverage: optional_float(&args["recent_coverage"]),
            tilt_effect: match json_input(&args["tilt_effect"]) {
                Value::Null => None,
                Value::Object(map) => Some(map),
                other => panic!("tilt_effect が辞書でない: {other}"),
            },
        }
    }

    fn borrow(&self) -> MetalInputs<'_> {
        MetalInputs {
            metal_key: &self.metal_key,
            history_items: &self.history,
            horizon_days: self.horizon_days,
            today: self.today,
            fx_daily_factor: self.fx_daily_factor,
            news_score: self.news_score,
            article_count: self.article_count,
            fx_available: self.fx_available,
            llm_score: self.llm_score,
            llm_confidence: self.llm_confidence,
            llm_rationale: &self.llm_rationale,
            llm_available: self.llm_available,
            fx_returns_by_date: &self.fx,
            recent_mae_pct: self.recent_mae_pct,
            recent_coverage: self.recent_coverage,
            tilt_effect: self.tilt_effect.as_ref(),
            weights: None,
        }
    }
}

/// `f"{x:{spec}}"`（基準の format の節が使う書き方: `+.Nf`・`.Nf`・`.N%`）。
fn format_spec(value: f64, spec: &str) -> String {
    let plus = spec.starts_with('+');
    let rest = spec.trim_start_matches('+').trim_start_matches('.');
    if let Some(digits) = rest.strip_suffix('%') {
        assert!(!plus, "{spec}");
        return format_percent(value, digits.parse().unwrap());
    }
    let digits = rest
        .strip_suffix('f')
        .unwrap_or_else(|| panic!("知らない書式 {spec}"));
    format_fixed(value, digits.parse().unwrap(), plus)
}

/// 部品を 1 つ呼んで、答えを基準の書き方にする（知らない名前なら `None`）。
fn run_part(name: &str, a: &[Value], config: &ForecastConfig) -> Option<Value> {
    Some(match name {
        "interval_width_multiplier" => enc_float(interval_width_multiplier(
            integer(&a[0]),
            optional_float(&a[1]),
            float(&a[2]),
            config,
        )),
        "parse_price_history" => outcome(parse_price_history(&items(&a[0])), |s| enc_series(&s)),
        "build_return_series" => outcome(build_return_series(&series(&a[0])), |r| {
            Value::Array(
                r.iter()
                    .map(|(value, elapsed)| json!([enc_float(*value), elapsed]))
                    .collect(),
            )
        }),
        "robust_daily_sigma" => outcome(robust_daily_sigma(&returns(&a[0])), enc_float),
        "percentile" => outcome(percentile(&floats(&a[0]), float(&a[1])), enc_float),
        "horizon_log_returns" => outcome(
            horizon_log_returns(&series(&a[0]), integer(&a[1])),
            |values| enc_floats(&values),
        ),
        "horizon_interval" => outcome(
            horizon_interval(
                &series(&a[0]),
                &returns(&a[1]),
                integer(&a[2]),
                float(&a[3]),
                optional_float(&a[4]),
                config,
            ),
            |interval| {
                json!([
                    enc_float(interval.lower),
                    enc_float(interval.upper),
                    interval.method.as_str(),
                    interval.samples,
                    enc_float(interval.multiplier),
                ])
            },
        ),
        "normal_quantile" => enc_float(normal_quantile(float(&a[0]))),
        "count_gaps" => json!(count_gaps(&series(&a[0]))),
        "extract_prices" => outcome(extract_prices(&items(&a[0])), |p| enc_floats(&p)),
        "extract_price_series" => outcome(extract_price_series(&items(&a[0])), |pairs| {
            Value::Array(
                pairs
                    .iter()
                    .map(|(day, price)| json!([day, enc_float(*price)]))
                    .collect(),
            )
        }),
        "daily_returns_by_date" => {
            let pairs: Vec<(String, f64)> = a[0]
                .as_array()
                .unwrap()
                .iter()
                .map(|pair| (text(&pair[0]).to_string(), float(&pair[1])))
                .collect();
            let map = daily_returns_by_date(&pairs);
            Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), enc_float(*value)))
                    .collect(),
            )
        }
        "estimate_fx_beta" => outcome(
            estimate_fx_beta(
                &returns_by_date(&a[0]),
                &returns_by_date(&a[1]),
                float(&a[2]),
                config,
            ),
            |(beta, samples)| json!([enc_float(beta), samples]),
        ),
        "accuracy_confidence_adjustment" => enc_float(accuracy_confidence_adjustment(
            optional_float(&a[0]),
            config,
        )),
        "coverage_confidence_adjustment" => enc_float(coverage_confidence_adjustment(
            optional_float(&a[0]),
            float(&a[1]),
        )),
        "daily_trend" => outcome(daily_trend(&floats(&a[0]), integer(&a[1])), enc_float),
        "daily_volatility" => outcome(daily_volatility(&floats(&a[0]), integer(&a[1])), enc_float),
        "clamp" => enc_float(clamp(float(&a[0]), float(&a[1]), float(&a[2]))),
        "safe_float" => {
            let raw = json_input(&a[0]);
            safe_float(Some(&raw)).map_or(Value::Null, enc_float)
        }
        "clip_text" => json!(clip_text(text(&a[0]), count(&a[1]))),
        "round" => enc_float(py_round(float(&a[0]), count(&a[1]))),
        "format" => json!(format_spec(float(&a[0]), text(&a[1]))),
        "sum" => enc_float(py_sum(&floats(&a[0]))),
        "fsum" => outcome(fsum(&floats(&a[0])), enc_float),
        "fmean" => outcome(fmean(&floats(&a[0])), enc_float),
        "median" => outcome(median(&floats(&a[0])), enc_float),
        "pstdev" => outcome(pstdev(&floats(&a[0])), enc_float),
        "pow" => outcome(py_pow(float(&a[0]), float(&a[1])), enc_float),
        _ => return None,
    })
}

/// 部品の節を全部比べる。
fn check_parts(names: &[&str]) {
    let config = ForecastConfig::default();
    let parts = &expected()["parts"];
    let mut wrong = Vec::new();
    for name in names {
        let rows = parts[*name]
            .as_array()
            .unwrap_or_else(|| panic!("基準に parts.{name} が無い"));
        assert!(!rows.is_empty(), "parts.{name} が空");
        for (index, row) in rows.iter().enumerate() {
            let args = row["args"].as_array().unwrap();
            let got =
                run_part(name, args, &config).unwrap_or_else(|| panic!("比べ方の無い部品 {name}"));
            if let Some(diff) = first_difference("", &row["result"], &got) {
                wrong.push(format!("{name}[{index}] {}: {diff}", short(&row["args"])));
            }
        }
    }
    finish(&wrong);
}

/// 例の文書の部品の 1 行が、基準で何行になるか（pow の `$squares`・`$roots` は道具が開く）。
fn entry_count(entry: &Value) -> usize {
    if let Some(spec) = entry.get("$squares") {
        return count(&spec["count"]);
    }
    if let Some(spec) = entry.get("$roots") {
        return count(&spec["upto"]) - 1;
    }
    1
}

/// 基準が例の文書と同じ例を同じ並びで持ち、Rust のテストが全部の部品を比べること（例を足して基準に足し忘れる・
/// 部品を足して比べ忘れる、を防ぐ）。
#[test]
fn the_golden_covers_every_case() {
    let data = expected();
    let document = read("cases.json");
    let names = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|case| text(&case["name"]).to_string())
            .collect()
    };
    assert_eq!(
        names(&data["forecast_for_metal"]),
        names(&document["forecast_for_metal"]),
        "基準が例の文書（cases.json）と違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
    );
    let want = document["parts"].as_object().unwrap();
    let got = data["parts"].as_object().unwrap();
    assert_eq!(
        got.keys().collect::<Vec<_>>(),
        want.keys().collect::<Vec<_>>(),
        "部品の節が例の文書と違う"
    );
    for (name, entries) in want {
        let rows: usize = entries.as_array().unwrap().iter().map(entry_count).sum();
        assert_eq!(
            got[name].as_array().unwrap().len(),
            rows,
            "parts.{name}: 基準の行の数が例の文書と違う"
        );
    }
    let mut tested: Vec<&str> = SERIES_PARTS
        .iter()
        .chain(&MODEL_PARTS)
        .chain(&NUMBER_PARTS)
        .copied()
        .collect();
    tested.sort_unstable();
    let mut sections: Vec<&str> = got.keys().map(String::as_str).collect();
    sections.sort_unstable();
    assert_eq!(
        tested, sections,
        "Rust のテストが比べる部品と、基準の部品が違う"
    );
    assert!(
        !data["libm"].as_array().unwrap().is_empty(),
        "libm の控えが無い"
    );
}

/// 係数の既定が、環境変数の無いときの Python のモジュールの定数と同じビット。
#[test]
fn config_matches_python() {
    let config = ForecastConfig::default();
    let rust = json!({
        "FORECAST_INTERVAL_WIDTH_MULTIPLIER": enc_float(config.interval_width_multiplier),
        "FORECAST_INTERVAL_WIDTH_MULTIPLIER_MIN": enc_float(config.interval_width_multiplier_min),
        "FORECAST_LLM_WEIGHT": enc_float(config.llm_weight),
        "FORECAST_TILT_MAX_PCT_PER_DAY": enc_float(config.tilt_max_per_day),
        "FORECAST_INTERVAL_PROB": enc_float(config.interval_prob),
        "FX_BETA_MIN_SAMPLES": config.fx_beta_min_samples,
        "FORECAST_ACCURACY_GOOD_MAE_PCT": enc_float(config.accuracy_good_mae_pct),
        "FORECAST_ACCURACY_BAD_MAE_PCT": enc_float(config.accuracy_bad_mae_pct),
        "FORECAST_CONFIDENCE_CAP_WITHOUT_ACCURACY": enc_float(config.confidence_cap_without_accuracy),
        "FORECAST_WIDTH_REFERENCE_PCT": enc_float(config.width_reference_pct),
    });
    if let Some(diff) = first_difference("config", &expected()["config"], &rust) {
        panic!("係数の既定が Python と違う: {diff}");
    }
}

/// `forecast_for_metal` の例を 1 つ残らず回して、返す辞書（鍵の並び・数のビット・根拠の文）が Python と同じこと。
#[test]
fn forecasts_match_python() {
    let config = ForecastConfig::default();
    let cases = expected()["forecast_for_metal"].as_array().unwrap();
    assert!(!cases.is_empty(), "基準に例が無い");
    let mut wrong = Vec::new();
    for case in cases {
        let owned = OwnedInputs::from_args(&case["args"]);
        let got = outcome(forecast_for_metal(&owned.borrow(), &config), |made| {
            made.map_or(Value::Null, |forecast| enc_py(&forecast.to_py()))
        });
        if let Some(diff) = first_difference("", &case["result"], &got) {
            let note = case["note"].as_str().unwrap_or_default();
            wrong.push(format!("{}（{note}）: {diff}", text(&case["name"])));
        }
    }
    finish(&wrong);
}

/// `forecast_series.py` の部品。
#[test]
fn series_parts_match_python() {
    check_parts(&SERIES_PARTS);
}

/// `forecast_models.py`・`forecast_utils.py` の部品。
#[test]
fn model_parts_match_python() {
    check_parts(&MODEL_PARTS);
}

/// Python の数の振る舞い（round・f-string・sum・fsum・fmean・median・pstdev・`**`）。
#[test]
fn python_numbers_match() {
    check_parts(&NUMBER_PARTS);
}

/// 基準を作った Python の `math.log`・`math.exp` の答えを、Rust の `f64::ln`・`f64::exp`（Linux では glibc の `log`・`exp`）が
/// ビットまで出し直すこと。
///
/// ここが落ちたら、Rust の写しの誤りではなく、基準を作った環境（python:3.13-slim の glibc・CPU の FMA の有無で選ばれる
/// 実装）と、テストを回した環境（rust:…-bookworm の glibc・QEMU の Sandy Bridge）の libm の違い。ほかのテストの食い違いも
/// それが元になっていないかを、ここで先に見る（HANDBACK の「確かめられなかったこと」）。
#[test]
fn libm_agrees_with_python() {
    let lines = expected()["libm"].as_array().unwrap();
    assert!(!lines.is_empty(), "libm の控えが無い");
    let mut wrong = Vec::new();
    for line in lines {
        let entry = text(line);
        let fields: Vec<&str> = entry.split(' ').collect();
        let [name, input, output] = fields.as_slice() else {
            panic!("読めない控え: {entry}");
        };
        let x = parse_repr(input);
        let want = parse_repr(output);
        let got = match *name {
            "log" => x.ln(),
            "exp" => x.exp(),
            other => panic!("知らない関数 {other}"),
        };
        let same = (want.is_nan() && got.is_nan()) || want.to_bits() == got.to_bits();
        if !same {
            wrong.push(format!(
                "{name}({input}): Python {output} / Rust {}",
                repr_float(got)
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "libm が基準を作った Python と違う（{} 件 / {} 件）。glibc の版か CPU（FMA）の違い:\n{}",
        wrong.len(),
        lines.len(),
        wrong
            .iter()
            .take(40)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
