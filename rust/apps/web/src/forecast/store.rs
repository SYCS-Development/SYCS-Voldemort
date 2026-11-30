//! 予測の保存と読み出しと答え合わせ（Postgres）。Python の `webapp/forecast_service.py` の `store_weekly_forecast`・
//! `load_stored_weekly_forecast` と、`webapp/forecast_accuracy_service.py` の `record_forecast_snapshot`・
//! `reconcile_forecast_accuracy`・`load_recent_forecast_error`（W3-6。計画の 5.5）。
//!
//! - **保存**（[`store_weekly_forecast`]）: as_of より後・horizon 以内の日の行を（金属, 日）で置き換え、無い行は消す。
//!   meta は id の最も古い 1 行を使い回し、ほかを消す。1 つのトランザクション
//! - **控え**（[`record_forecast_snapshot`]）: （金属, as_of, 予測日）で UPSERT（予測・上下・傾き無し＝今の値段・傾き）
//! - **答え合わせ**（[`reconcile_forecast_accuracy`]）: 予測日が今日以前で実績が空の行（500 行まで）に、実績・誤差 %・
//!   傾き無しの誤差 %・区間に入ったか、を書く
//! - **直近の精度**（[`load_recent_forecast_error`]）: 14 日の平均絶対誤差・傾き無しとの比較・区間の被覆率
//! - **読み出し**（[`load_stored_weekly_forecast`]）: generated_at の新しい meta と、その as_of の行から形を組み直し、
//!   days が短ければ切る
//!
//! 数は Python の `as_decimal`（`Decimal(str(float))` を 4 桁か 6 桁へ四捨五入。[`quantize`]）で文字にして、SQL で
//! numeric にする。numeric は `::text` で読む（Python の Decimal と同じ桁。float にするときは 10 進から最も近い倍精度）。
//!
//! **物理的な順に気をつけたところ**: Python の読み出しは `ORDER BY` の無い文で行を読み、出てきた順に金属を並べる
//! （答えの `forecast` の鍵の順）。行の並びは表の物理的な順なので、Rust も Python と同じ順に同じ書き方をする:
//! SQLAlchemy の flush と同じく、書き換え（id の順。**値が変わる行だけ**）→ 足す（payload の順）→ 消す（id の順）。
//! 値が変わらない行は書き換えない（`IS DISTINCT FROM`。ORM も変わった列が無ければ UPDATE を出さない）。答え合わせの
//! 500 行の `LIMIT` にも `ORDER BY` が無い（Python のまま。計画の 12.）。`GROUP BY` の答えの順も、Python と同じ形の
//! 文で同じ計画にする（見立て。基準 `forecast_e2e`・`forecast_store_pg` で確かめる）。

use std::sync::OnceLock;

use chrono::{Datelike, Days, NaiveDate};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use sycs_core::env::Env;
use sycs_core::python_repr::{repr_float, repr_str};

use super::models::ForecastConfig;
use super::pyjson::{
    self, PyJson, int_of_float, json_loads, py_int, py_str, safe_float, safe_float_or,
};
use super::pymath::py_round;
use super::series::python_date_fromisoformat;
use super::signals::SignalsConfig;
use crate::clock::Clock;
use crate::dates::iso;
use crate::errors::Crash;
use crate::jobs::JobError;
use crate::metals;

/// 値段の桁（`PRICE_SCALE`。numeric(18,4)）。
pub const PRICE_SCALE: u32 = 4;
/// 割合の桁（`PCT_SCALE`。numeric(12,6)・numeric(18,6)）。
pub const PCT_SCALE: u32 = 6;
/// 答え合わせで 1 回に見る行の数（`reconcile_forecast_accuracy` の `max_rows`）。
pub const RECONCILE_MAX_ROWS: i64 = 500;
/// 直近の精度を見る日数（`load_recent_forecast_error` の `lookback_days`）。
pub const LOOKBACK_DAYS: i64 = 14;

/// 保存する payload が無いときの文。
pub const NOTHING_TO_STORE: &str = "保存可能な予測データがありません。";
/// payload に as_of_date が無いときの文。
pub const NO_AS_OF_DATE: &str = "as_of_date が予測payloadに存在しません。";

/// Python の `decimal.InvalidOperation` の `str()`。
const INVALID_OPERATION: &str = "[<class 'decimal.InvalidOperation'>]";

/// 今ある日次の行の鍵（Python の `select(WeeklyForecastDaily)`。表を順に読む）。
const DAILY_KEYS_SQL: &str = "SELECT id, metal_key, to_char(forecast_date, 'YYYY-MM-DD') \
    FROM weekly_forecast_daily";
/// 日次の行の書き換え（値が変わるときだけ。ORM の UPDATE と同じく `updated_at` も）。
const DAILY_UPDATE_SQL: &str = "UPDATE weekly_forecast_daily SET as_of_date = ($2)::text::date, \
    start_price_per_gram = ($3)::text::numeric, projected_price_per_gram = ($4)::text::numeric, \
    price_per_gram = ($5)::text::numeric, delta_from_previous = ($6)::text::numeric, \
    projected_change_pct_7d = ($7)::text::numeric, confidence = ($8)::text::numeric, \
    implied_daily_return_pct = ($9)::text::numeric, lower_price_per_gram = ($10)::text::numeric, \
    upper_price_per_gram = ($11)::text::numeric, drivers_json = $12, updated_at = now() \
    WHERE id = $1 AND (as_of_date, start_price_per_gram, projected_price_per_gram, price_per_gram, \
    delta_from_previous, projected_change_pct_7d, confidence, implied_daily_return_pct, \
    lower_price_per_gram, upper_price_per_gram, drivers_json) IS DISTINCT FROM \
    (($2)::text::date, ($3)::text::numeric, ($4)::text::numeric, ($5)::text::numeric, \
    ($6)::text::numeric, ($7)::text::numeric, ($8)::text::numeric, ($9)::text::numeric, \
    ($10)::text::numeric, ($11)::text::numeric, $12)";
/// 日次の行を足す。
const DAILY_INSERT_SQL: &str = "INSERT INTO weekly_forecast_daily (metal_key, forecast_date, as_of_date, \
    start_price_per_gram, projected_price_per_gram, price_per_gram, delta_from_previous, \
    projected_change_pct_7d, confidence, implied_daily_return_pct, lower_price_per_gram, \
    upper_price_per_gram, drivers_json) VALUES ($1, ($2)::text::date, ($3)::text::date, \
    ($4)::text::numeric, ($5)::text::numeric, ($6)::text::numeric, ($7)::text::numeric, \
    ($8)::text::numeric, ($9)::text::numeric, ($10)::text::numeric, ($11)::text::numeric, \
    ($12)::text::numeric, $13)";
/// 日次の行を消す（ORM と同じく 1 行ずつ）。
const DAILY_DELETE_SQL: &str = "DELETE FROM weekly_forecast_daily WHERE id = $1";
/// 使い回す meta（id の最も古い行）。
const META_FIRST_SQL: &str = "SELECT id FROM weekly_forecast_meta ORDER BY id ASC";
/// meta の書き換え（値が変わるときだけ）。
const META_UPDATE_SQL: &str = "UPDATE weekly_forecast_meta SET as_of_date = ($2)::text::date, \
    generated_at = ($3)::text::timestamptz, horizon_days = $4, model_name = $5, \
    model_description = $6, usd_jpy_available = $7, usd_jpy_source = $8, \
    usd_jpy_latest = ($9)::text::numeric, usd_jpy_weekly_change_pct = ($10)::text::numeric, \
    news_available = $11, news_source = $12, news_sentiment_json = $13, \
    news_article_counts_json = $14, news_headlines_json = $15, updated_at = now() \
    WHERE id = $1 AND (as_of_date, generated_at, horizon_days, model_name, model_description, \
    usd_jpy_available, usd_jpy_source, usd_jpy_latest, usd_jpy_weekly_change_pct, news_available, \
    news_source, news_sentiment_json, news_article_counts_json, news_headlines_json) \
    IS DISTINCT FROM (($2)::text::date, ($3)::text::timestamptz, $4, $5, $6, $7, $8, \
    ($9)::text::numeric, ($10)::text::numeric, $11, $12, $13, $14, $15)";
/// meta を足す。
const META_INSERT_SQL: &str = "INSERT INTO weekly_forecast_meta (as_of_date, generated_at, horizon_days, \
    model_name, model_description, usd_jpy_available, usd_jpy_source, usd_jpy_latest, \
    usd_jpy_weekly_change_pct, news_available, news_source, news_sentiment_json, \
    news_article_counts_json, news_headlines_json) VALUES (($1)::text::date, ($2)::text::timestamptz, \
    $3, $4, $5, $6, $7, ($8)::text::numeric, ($9)::text::numeric, $10, $11, $12, $13, $14) RETURNING id";
/// 使い回した meta 以外を消す。
const META_DELETE_OTHERS_SQL: &str = "DELETE FROM weekly_forecast_meta WHERE id <> $1";
/// 答え合わせの控えの UPSERT（`on_conflict_do_update` は ORM の `onupdate` を足さないので、`updated_at` は書かない）。
const RECORD_SQL: &str = "INSERT INTO forecast_accuracy_log (metal_key, as_of_date, forecast_date, \
    horizon_offset_days, predicted_price_per_gram, model_variant, lower_price_per_gram, \
    upper_price_per_gram, baseline_price_per_gram, tilt_pct_per_day) VALUES ($1, ($2)::text::date, \
    ($3)::text::date, $4, ($5)::text::numeric, $6, ($7)::text::numeric, ($8)::text::numeric, \
    ($9)::text::numeric, ($10)::text::numeric) \
    ON CONFLICT ON CONSTRAINT uq_forecast_accuracy_key_asof_date DO UPDATE SET \
    horizon_offset_days = $4, predicted_price_per_gram = ($5)::text::numeric, \
    lower_price_per_gram = ($7)::text::numeric, upper_price_per_gram = ($8)::text::numeric, \
    baseline_price_per_gram = ($9)::text::numeric, tilt_pct_per_day = ($10)::text::numeric, \
    model_variant = $6";
/// 答え合わせを待つ行（Python のまま `ORDER BY` が無い）。
const PENDING_SQL: &str = "SELECT id, metal_key, to_char(forecast_date, 'YYYY-MM-DD'), \
    predicted_price_per_gram::text, baseline_price_per_gram::text, lower_price_per_gram::text, \
    upper_price_per_gram::text FROM forecast_accuracy_log \
    WHERE forecast_date <= ($1)::text::date AND actual_price_per_gram IS NULL LIMIT $2";
/// 実績の値段（その日付と金属の組）。
const ACTUAL_SQL: &str = "SELECT metal_key, to_char(snapshot_date, 'YYYY-MM-DD'), price_per_gram::text \
    FROM metal_price_daily WHERE snapshot_date = ANY(($1)::text[]::date[]) AND metal_key = ANY($2)";
/// 実績を書く（誤差と区間は、計算できたときだけ書く。ORM も代入しなかった列は触らない）。
const ACTUAL_UPDATE_SQL: &str = "UPDATE forecast_accuracy_log SET \
    actual_price_per_gram = ($2)::text::numeric, error_pct = COALESCE(($3)::text::numeric, error_pct), \
    baseline_error_pct = COALESCE(($4)::text::numeric, baseline_error_pct), \
    within_interval = COALESCE($5, within_interval), updated_at = now() WHERE id = $1";
/// 予測と傾き無しの両方の誤差がある行の平均（Python の `mae_stmt`）。
const MAE_SQL: &str = "SELECT metal_key, avg(abs(error_pct))::text, avg(abs(baseline_error_pct))::text, count(*) \
    FROM forecast_accuracy_log WHERE forecast_date >= ($1)::text::date AND forecast_date <= ($2)::text::date \
    AND error_pct IS NOT NULL AND baseline_error_pct IS NOT NULL GROUP BY metal_key";
/// 予測の誤差だけの平均（Python の `legacy_stmt`）。
const LEGACY_SQL: &str = "SELECT metal_key, avg(abs(error_pct))::text FROM forecast_accuracy_log \
    WHERE forecast_date >= ($1)::text::date AND forecast_date <= ($2)::text::date \
    AND error_pct IS NOT NULL GROUP BY metal_key";
/// 区間に入った割合（Python の `coverage_stmt`）。
const COVERAGE_SQL: &str = "SELECT metal_key, count(*), \
    sum(CASE WHEN (within_interval IS true) THEN 1 ELSE 0 END) FROM forecast_accuracy_log \
    WHERE forecast_date >= ($1)::text::date AND forecast_date <= ($2)::text::date \
    AND within_interval IS NOT NULL GROUP BY metal_key";
/// 最新の meta（Python の `order_by(generated_at.desc())` の先頭。`LIMIT` は付けない）。
const META_LATEST_SQL: &str = "SELECT to_char(as_of_date, 'YYYY-MM-DD'), \
    to_char(generated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US'), horizon_days, \
    model_name, model_description, usd_jpy_available, usd_jpy_source, usd_jpy_latest::text, \
    usd_jpy_weekly_change_pct::text, news_available, news_source, news_sentiment_json, \
    news_article_counts_json, news_headlines_json FROM weekly_forecast_meta ORDER BY generated_at DESC";
/// その as_of の日次の行（Python のまま `ORDER BY` が無い）。
const DAILY_FOR_SQL: &str = "SELECT metal_key, to_char(forecast_date, 'YYYY-MM-DD'), \
    start_price_per_gram::text, projected_price_per_gram::text, price_per_gram::text, \
    delta_from_previous::text, projected_change_pct_7d::text, confidence::text, \
    implied_daily_return_pct::text, lower_price_per_gram::text, upper_price_per_gram::text, \
    drivers_json FROM weekly_forecast_daily WHERE as_of_date = ($1)::text::date";

/// sqlx の失敗を、定期の仕事の失敗にする（SQLSTATE 42 は自己修復の対象。W3-5 の決まり）。
fn db(error: sqlx::Error) -> JobError {
    JobError::from_sqlx(&error)
}

/// 保存と読み出しが使う、モジュールの定数（Python の `FORECAST_INTERVAL_PROB`・`FORECAST_TILT_MAX_PCT_PER_DAY * 100`・
/// `FORECAST_LLM_MODEL`。保存していない区画を埋める既定）。
#[derive(Clone, Debug, PartialEq)]
pub struct StoreDefaults {
    /// 区間の名目の確率。
    pub interval_prob: f64,
    /// 傾きの上限（%/日）。
    pub tilt_max_pct_per_day: f64,
    /// AI のモデルの名前。
    pub llm_model: String,
}

impl StoreDefaults {
    /// 予測と材料の設定から作る。
    pub fn new(model: &ForecastConfig, signals: &SignalsConfig) -> Self {
        Self {
            interval_prob: model.interval_prob,
            tilt_max_pct_per_day: model.tilt_max_per_day * 100.0,
            llm_model: signals.llm_model.clone(),
        }
    }

    /// このプロセスの環境変数から 1 回だけ読む（Python のモジュールの定数と同じく、import のときに決まる値）。
    pub fn process() -> &'static StoreDefaults {
        static DEFAULTS: OnceLock<StoreDefaults> = OnceLock::new();
        DEFAULTS.get_or_init(|| {
            let model = ForecastConfig::from_env(&Env::from_process());
            Self::new(&model, &SignalsConfig::from_process())
        })
    }
}

/// `Decimal(str(value)).quantize(Decimal(10) ** -scale, rounding=ROUND_HALF_UP)` の `str()`。
///
/// `str(float)` は repr（指数の形も読む）。半分ちょうどは 0 から遠い方へ。符号は元の値のまま（`-0.0` は `-0.0000`。
/// numeric に入れれば 0）。丸めたあとの仮数が 28 桁を超えると、Python と同じく `InvalidOperation`。
pub fn quantize(value: f64, scale: u32) -> Result<String, Crash> {
    let invalid = || Crash::new("InvalidOperation", INVALID_OPERATION);
    let text = repr_float(value);
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.as_str()),
    };
    let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i64>().map_err(|_| invalid())?),
        None => (unsigned, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() || !digits(whole) || !digits(fraction) {
        return Err(invalid());
    }
    let coefficient: u128 = format!("{whole}{fraction}")
        .parse()
        .map_err(|_| invalid())?;
    let fraction_len = i64::try_from(fraction.len()).map_err(|_| invalid())?;
    let shift = exponent - fraction_len + i64::from(scale);
    let units: u128 = if shift >= 0 {
        u32::try_from(shift)
            .ok()
            .and_then(|shift| 10u128.checked_pow(shift))
            .and_then(|power| coefficient.checked_mul(power))
            .ok_or_else(invalid)?
    } else {
        let drop = u32::try_from(-shift).map_err(|_| invalid())?;
        match 10u128.checked_pow(drop) {
            Some(divisor) => {
                let quotient = coefficient / divisor;
                // ROUND_HALF_UP: 落とす部分が半分以上なら繰り上げる。
                if (coefficient % divisor) * 2 >= divisor {
                    quotient + 1
                } else {
                    quotient
                }
            }
            // 10^39 以上で割る（仮数は 17 桁までなので、半分に届かず 0）。
            None => 0,
        }
    };
    if units >= 10u128.pow(28) {
        return Err(invalid());
    }
    let unit = 10u128.pow(scale);
    let sign = if negative { "-" } else { "" };
    let width = usize::try_from(scale).unwrap_or(0);
    Ok(format!("{sign}{}.{:0width$}", units / unit, units % unit))
}

/// `as_decimal(raw, scale)`（`safe_float` で読めなければ `None`）。
pub fn as_decimal(raw: Option<&PyJson>, scale: u32) -> Result<Option<String>, Crash> {
    match safe_float(raw)? {
        Some(value) => quantize(value, scale).map(Some),
        None => Ok(None),
    }
}

/// `date.fromisoformat(text)`（読めなければ Python と同じ `ValueError`）。
fn fromisoformat(text: &str) -> Result<NaiveDate, Crash> {
    python_date_fromisoformat(text).ok_or_else(|| {
        Crash::new(
            "ValueError",
            format!("Invalid isoformat string: {}", repr_str(text)),
        )
    })
}

/// `date + timedelta(days=n)`（9999 年を超えれば `OverflowError`）。
fn plus_days(date: NaiveDate, days: i64) -> Result<NaiveDate, Crash> {
    let overflow = || Crash::new("OverflowError", "date value out of range");
    let moved = u64::try_from(days)
        .ok()
        .and_then(|days| date.checked_add_days(Days::new(days)))
        .ok_or_else(overflow)?;
    if moved.year() > 9999 {
        return Err(overflow());
    }
    Ok(moved)
}

/// `obj.get(key, {}) if isinstance(obj.get(key), dict) else {}`。
fn dict_or_empty<'a>(obj: &'a PyJson, key: &str, empty: &'a PyJson) -> &'a PyJson {
    obj.get(key)
        .filter(|value| matches!(value, PyJson::Dict(_)))
        .unwrap_or(empty)
}

/// `obj.get(key, default)` を `str()` にしたもの。
fn str_or(obj: &PyJson, key: &str, default: &str) -> String {
    obj.get(key).map_or_else(|| default.to_string(), py_str)
}

/// 保存する日次の 1 行（`_desired_daily_rows` の値）。
#[derive(Clone, Debug, PartialEq)]
struct DesiredRow {
    metal_key: String,
    forecast_date: NaiveDate,
    start: Option<String>,
    projected: Option<String>,
    price: Option<String>,
    delta: Option<String>,
    change_pct: Option<String>,
    confidence: Option<String>,
    implied: Option<String>,
    lower: Option<String>,
    upper: Option<String>,
    drivers_json: String,
}

/// `_desired_daily_rows(payload, as_of_date=…, horizon_end=…)`（（金属, 予測日）の鍵。同じ鍵は最初の場所に後の値）。
fn desired_daily_rows(
    payload: &PyJson,
    as_of: NaiveDate,
    horizon_end: NaiveDate,
) -> Result<Vec<DesiredRow>, Crash> {
    let empty = PyJson::Dict(Vec::new());
    let forecast = dict_or_empty(payload, "forecast", &empty);
    let mut desired: Vec<DesiredRow> = Vec::new();
    for (metal_key, item) in forecast.as_dict().unwrap_or(&[]) {
        if metals::find(metal_key).is_none() {
            continue;
        }
        let daily: &[PyJson] = match item.attr_get("daily")? {
            Some(PyJson::List(items)) => items.as_slice(),
            _ => &[],
        };
        for daily_item in daily {
            let Some(PyJson::Str(raw_date)) = daily_item.attr_get("date")? else {
                continue;
            };
            let forecast_date = fromisoformat(raw_date)?;
            if forecast_date <= as_of || forecast_date > horizon_end {
                continue;
            }
            let row = DesiredRow {
                metal_key: metal_key.clone(),
                forecast_date,
                start: as_decimal(item.get("start_price_per_gram"), PRICE_SCALE)?,
                projected: as_decimal(item.get("projected_price_per_gram"), PRICE_SCALE)?,
                price: as_decimal(daily_item.get("price_per_gram"), PRICE_SCALE)?,
                delta: as_decimal(daily_item.get("delta_from_previous"), PRICE_SCALE)?,
                change_pct: as_decimal(item.get("projected_change_pct_7d"), PCT_SCALE)?,
                confidence: as_decimal(item.get("confidence"), PCT_SCALE)?,
                implied: as_decimal(item.get("implied_daily_return_pct"), PCT_SCALE)?,
                lower: as_decimal(daily_item.get("lower_price_per_gram"), PRICE_SCALE)?,
                upper: as_decimal(daily_item.get("upper_price_per_gram"), PRICE_SCALE)?,
                drivers_json: pyjson::dumps(
                    item.get("drivers").unwrap_or(&PyJson::List(Vec::new())),
                ),
            };
            match desired.iter_mut().find(|old| {
                old.metal_key == row.metal_key && old.forecast_date == row.forecast_date
            }) {
                Some(slot) => *slot = row,
                None => desired.push(row),
            }
        }
    }
    Ok(desired)
}

/// `value or Decimal("0")`（NOT NULL の列。`Decimal("0.0000")` も偽なので 0 になる。表に入れば同じ 0）。
fn or_zero(value: &Option<String>) -> String {
    value.clone().unwrap_or_else(|| "0".to_string())
}

/// 2 桁の数（`max` 以下）。
fn two_digits(part: &str, max: u32) -> Option<u32> {
    (part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit()))
        .then(|| part.parse().ok())
        .flatten()
        .filter(|value| *value <= max)
}

/// Python の `datetime.fromisoformat(text)` のうち、拡張形式の日付と時刻（`YYYY-MM-DD`、区切りの 1 文字、
/// `HH[:MM[:SS[.f…]]]`、`Z`・`±HH[:MM[:SS]]`・`±HHMM`）。読めれば Postgres が読める形の文字（時差が無ければ時差を
/// 書かない）。ここで読まない形（基本形式・週の日付など）は、Python が読めても読めないものとする（HANDBACK）。
fn generated_at_text(text: &str) -> Option<String> {
    let date = fromisoformat(text.get(..10)?).ok()?;
    if text.len() == 10 {
        return Some(format!("{} 00:00:00", iso(date)));
    }
    if text.as_bytes().get(4) != Some(&b'-') {
        return None;
    }
    let rest = text.get(11..)?;
    let (time, offset) = match rest.find(['+', '-', 'Z']) {
        Some(at) => (&rest[..at], Some(&rest[at..])),
        None => (rest, None),
    };
    let (clock, fraction) = match time.split_once(['.', ',']) {
        Some((clock, fraction)) => (clock, Some(fraction)),
        None => (time, None),
    };
    let parts: Vec<&str> = clock.split(':').collect();
    let hour = two_digits(parts.first().copied()?, 23)?;
    let minute = parts
        .get(1)
        .copied()
        .map_or(Some(0), |part| two_digits(part, 59))?;
    let second = parts
        .get(2)
        .copied()
        .map_or(Some(0), |part| two_digits(part, 59))?;
    if parts.len() > 3 || (fraction.is_some() && parts.len() != 3) {
        return None;
    }
    let micros = match fraction {
        Some(digits)
            if !digits.is_empty()
                && digits.len() <= 6
                && digits.bytes().all(|b| b.is_ascii_digit()) =>
        {
            format!("{digits:0<6}")
        }
        Some(_) => return None,
        None => "000000".to_string(),
    };
    let zone = match offset {
        None => String::new(),
        Some("Z") => "+00:00".to_string(),
        Some(zone) => {
            let (sign, body) = zone.split_at(1);
            let pieces: Vec<&str> = if body.contains(':') {
                body.split(':').collect()
            } else if body.len() == 4 {
                vec![&body[..2], &body[2..]]
            } else {
                vec![body]
            };
            let hours = two_digits(pieces.first().copied()?, 23)?;
            let minutes = pieces
                .get(1)
                .copied()
                .map_or(Some(0), |part| two_digits(part, 59))?;
            let seconds = pieces
                .get(2)
                .copied()
                .map_or(Some(0), |part| two_digits(part, 59))?;
            if pieces.len() > 3 {
                return None;
            }
            if seconds > 0 {
                format!("{sign}{hours:02}:{minutes:02}:{seconds:02}")
            } else {
                format!("{sign}{hours:02}:{minutes:02}")
            }
        }
    };
    Some(format!(
        "{} {hour:02}:{minute:02}:{second:02}.{micros}{zone}",
        iso(date)
    ))
}

/// `_generated_at_of(payload)`（読めなければ今の JST）。
fn generated_at_of(payload: &PyJson, clock: &dyn Clock) -> String {
    if let Some(PyJson::Str(raw)) = payload.get("generated_at")
        && let Some(text) = generated_at_text(raw)
    {
        return text;
    }
    let now = clock.now().with_timezone(&crate::clock::jst());
    now.format("%Y-%m-%d %H:%M:%S%.6f%:z").to_string()
}

/// `_headlines_json(payload, signal_data)`（見出し・AI・区間・精度・要約・内訳を 1 つの列に相乗りさせる）。
fn headlines_json(
    payload: &PyJson,
    signals: &PyJson,
    defaults: &StoreDefaults,
) -> Result<String, Crash> {
    let empty = PyJson::Dict(Vec::new());
    let news = dict_or_empty(signals, "news", &empty);
    let llm = dict_or_empty(signals, "llm", &empty);
    let interval = dict_or_empty(signals, "interval", &empty);
    let accuracy = dict_or_empty(signals, "accuracy", &empty);
    let forecast = dict_or_empty(payload, "forecast", &empty);
    let or_empty = |obj: &PyJson, key: &str| {
        obj.get(key)
            .cloned()
            .unwrap_or_else(|| PyJson::Dict(Vec::new()))
    };
    let lookback = match safe_float(accuracy.get("lookback_days"))? {
        Some(value) if value != 0.0 => int_of_float(value),
        _ => PyJson::Int(14),
    };
    let mut summaries = Vec::new();
    let mut breakdowns = Vec::new();
    for metal in metals::METALS {
        // `(forecast_map.get(metal_key) or {})`（偽の値は空の辞書。辞書でない真の値は `.get` で AttributeError）。
        let item = forecast
            .get(metal.key)
            .filter(|item| item.truthy())
            .unwrap_or(&empty);
        let summary = item.attr_get("summary")?.map_or_else(String::new, py_str);
        summaries.push((metal.key, PyJson::text(summary)));
        let breakdown = item
            .attr_get("driver_breakdown")?
            .cloned()
            .unwrap_or_else(|| PyJson::List(Vec::new()));
        breakdowns.push((metal.key, breakdown));
    }
    let value = PyJson::dict(vec![
        ("sample_headlines", or_empty(news, "sample_headlines")),
        (
            "llm",
            PyJson::dict(vec![
                (
                    "available",
                    PyJson::Bool(llm.get("available").is_some_and(PyJson::truthy)),
                ),
                ("source", PyJson::text(str_or(llm, "source", "Groq"))),
                (
                    "model",
                    PyJson::text(str_or(llm, "model", &defaults.llm_model)),
                ),
                ("scores", or_empty(llm, "scores")),
                ("confidences", or_empty(llm, "confidences")),
                ("rationales", or_empty(llm, "rationales")),
                (
                    "global_comment",
                    PyJson::text(str_or(llm, "global_comment", "")),
                ),
            ]),
        ),
        (
            "interval",
            PyJson::dict(vec![
                (
                    "prob",
                    PyJson::Float(safe_float_or(interval.get("prob"), defaults.interval_prob)?),
                ),
                (
                    "tilt_max_pct_per_day",
                    PyJson::Float(safe_float_or(
                        interval.get("tilt_max_pct_per_day"),
                        defaults.tilt_max_pct_per_day,
                    )?),
                ),
            ]),
        ),
        (
            "accuracy",
            PyJson::dict(vec![
                (
                    "available",
                    PyJson::Bool(accuracy.get("available").is_some_and(PyJson::truthy)),
                ),
                ("lookback_days", lookback),
                (
                    "mean_abs_error_pct",
                    or_empty(accuracy, "mean_abs_error_pct"),
                ),
            ]),
        ),
        ("summaries", PyJson::dict(summaries)),
        ("driver_breakdowns", PyJson::dict(breakdowns)),
    ]);
    Ok(pyjson::dumps(&value))
}

/// meta の 1 行の値（`_replace_meta_row` が代入するもの）。
struct MetaValues {
    as_of: String,
    generated_at: String,
    horizon: i32,
    model_name: String,
    model_description: String,
    usd_jpy_available: bool,
    usd_jpy_source: String,
    usd_jpy_latest: Option<String>,
    usd_jpy_weekly_change_pct: Option<String>,
    news_available: bool,
    news_source: String,
    news_sentiment_json: String,
    news_article_counts_json: String,
    news_headlines_json: String,
}

/// `_replace_meta_row` が代入する値を作る。
fn meta_values(
    payload: &PyJson,
    as_of: NaiveDate,
    horizon: i32,
    clock: &dyn Clock,
    defaults: &StoreDefaults,
) -> Result<MetaValues, Crash> {
    let empty = PyJson::Dict(Vec::new());
    let model = dict_or_empty(payload, "model", &empty);
    let signals = dict_or_empty(payload, "signals", &empty);
    let usd_jpy = dict_or_empty(signals, "usd_jpy", &empty);
    let news = dict_or_empty(signals, "news", &empty);
    let json_of =
        |obj: &PyJson, key: &str| pyjson::dumps(obj.get(key).unwrap_or(&PyJson::Dict(Vec::new())));
    Ok(MetaValues {
        as_of: iso(as_of),
        generated_at: generated_at_of(payload, clock),
        horizon,
        model_name: str_or(model, "name", "heuristic_fx_news_v1"),
        model_description: str_or(
            model,
            "description",
            "直近価格トレンド + USD/JPY + ニュース見出し極性を合成した簡易予測。",
        ),
        usd_jpy_available: usd_jpy.get("available").is_some_and(PyJson::truthy),
        usd_jpy_source: str_or(usd_jpy, "source", "Stooq"),
        usd_jpy_latest: as_decimal(usd_jpy.get("latest"), PCT_SCALE)?,
        usd_jpy_weekly_change_pct: as_decimal(usd_jpy.get("weekly_change_pct"), PCT_SCALE)?,
        news_available: news.get("available").is_some_and(PyJson::truthy),
        news_source: str_or(news, "source", "Google News RSS"),
        news_sentiment_json: json_of(news, "sentiment"),
        news_article_counts_json: json_of(news, "article_counts"),
        news_headlines_json: headlines_json(payload, signals, defaults)?,
    })
}

/// 今ある日次の行の鍵（id・金属・予測日）。
type DailyKey = (i32, String, String);

/// `store_weekly_forecast(session, payload, horizon_days=…)`（最新の 1 回ぶんだけに置き換える。1 つのトランザクション）。
pub async fn store_weekly_forecast(
    pool: &PgPool,
    payload: &PyJson,
    horizon_days: i64,
    clock: &dyn Clock,
    defaults: &StoreDefaults,
) -> Result<(), JobError> {
    let Some(PyJson::Str(raw_as_of)) = payload.attr_get("as_of_date")? else {
        return Err(JobError::new("RuntimeError", NO_AS_OF_DATE));
    };
    let as_of = fromisoformat(raw_as_of)?;
    let given = match payload.get("horizon_days") {
        Some(value) => py_int(value)?,
        None => i128::from(horizon_days),
    };
    let horizon = given.min(i128::from(horizon_days)).max(1);
    let horizon = i64::try_from(horizon).unwrap_or(1);
    let horizon_end = plus_days(as_of, horizon)?;
    let desired = desired_daily_rows(payload, as_of, horizon_end)?;
    if desired.is_empty() {
        return Err(JobError::new("RuntimeError", NOTHING_TO_STORE));
    }
    let horizon = i32::try_from(horizon).unwrap_or(i32::MAX);
    let meta = meta_values(payload, as_of, horizon, clock, defaults)?;
    let mut tx = pool.begin().await.map_err(db)?;
    let existing: Vec<DailyKey> = sqlx::query_as(DAILY_KEYS_SQL)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
    let key_of = |row: &DesiredRow| (row.metal_key.clone(), iso(row.forecast_date));
    // 書き換え（id の順。SQLAlchemy の flush は、持っている行を主キーの順に UPDATE する）。
    let mut updates: Vec<(i32, &DesiredRow)> = existing
        .iter()
        .filter_map(|(id, metal, date)| {
            desired
                .iter()
                .find(|row| key_of(row) == (metal.clone(), date.clone()))
                .map(|row| (*id, row))
        })
        .collect();
    updates.sort_by_key(|(id, _)| *id);
    let as_of_text = iso(as_of);
    for (id, row) in updates {
        sqlx::query(DAILY_UPDATE_SQL)
            .bind(id)
            .bind(as_of_text.clone())
            .bind(or_zero(&row.start))
            .bind(or_zero(&row.projected))
            .bind(or_zero(&row.price))
            .bind(row.delta.clone())
            .bind(or_zero(&row.change_pct))
            .bind(or_zero(&row.confidence))
            .bind(or_zero(&row.implied))
            .bind(row.lower.clone())
            .bind(row.upper.clone())
            .bind(row.drivers_json.clone())
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    // 足す（payload の順）。
    for row in &desired {
        let key = key_of(row);
        if existing
            .iter()
            .any(|(_, metal, date)| (metal.clone(), date.clone()) == key)
        {
            continue;
        }
        sqlx::query(DAILY_INSERT_SQL)
            .bind(row.metal_key.clone())
            .bind(iso(row.forecast_date))
            .bind(as_of_text.clone())
            .bind(or_zero(&row.start))
            .bind(or_zero(&row.projected))
            .bind(or_zero(&row.price))
            .bind(row.delta.clone())
            .bind(or_zero(&row.change_pct))
            .bind(or_zero(&row.confidence))
            .bind(or_zero(&row.implied))
            .bind(row.lower.clone())
            .bind(row.upper.clone())
            .bind(row.drivers_json.clone())
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    // 消す（id の順。今回の payload に無い行は、as_of が違っても消す）。
    let mut stale: Vec<i32> = existing
        .iter()
        .filter(|(_, metal, date)| {
            !desired
                .iter()
                .any(|row| key_of(row) == (metal.clone(), date.clone()))
        })
        .map(|(id, _, _)| *id)
        .collect();
    stale.sort_unstable();
    for id in stale {
        sqlx::query(DAILY_DELETE_SQL)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    let first: Option<i32> = sqlx::query_scalar(META_FIRST_SQL)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
    let kept = match first {
        Some(id) => {
            sqlx::query(META_UPDATE_SQL)
                .bind(id)
                .bind(meta.as_of.clone())
                .bind(meta.generated_at.clone())
                .bind(meta.horizon)
                .bind(meta.model_name.clone())
                .bind(meta.model_description.clone())
                .bind(meta.usd_jpy_available)
                .bind(meta.usd_jpy_source.clone())
                .bind(meta.usd_jpy_latest.clone())
                .bind(meta.usd_jpy_weekly_change_pct.clone())
                .bind(meta.news_available)
                .bind(meta.news_source.clone())
                .bind(meta.news_sentiment_json.clone())
                .bind(meta.news_article_counts_json.clone())
                .bind(meta.news_headlines_json.clone())
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            id
        }
        None => sqlx::query_scalar(META_INSERT_SQL)
            .bind(meta.as_of.clone())
            .bind(meta.generated_at.clone())
            .bind(meta.horizon)
            .bind(meta.model_name.clone())
            .bind(meta.model_description.clone())
            .bind(meta.usd_jpy_available)
            .bind(meta.usd_jpy_source.clone())
            .bind(meta.usd_jpy_latest.clone())
            .bind(meta.usd_jpy_weekly_change_pct.clone())
            .bind(meta.news_available)
            .bind(meta.news_source.clone())
            .bind(meta.news_sentiment_json.clone())
            .bind(meta.news_article_counts_json.clone())
            .bind(meta.news_headlines_json.clone())
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?,
    };
    sqlx::query(META_DELETE_OTHERS_SQL)
        .bind(kept)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(())
}

/// `record_forecast_snapshot(session, payload)`（書いた行の数。as_of_date が文字でなければ何もせず 0）。
pub async fn record_forecast_snapshot(pool: &PgPool, payload: &PyJson) -> Result<i64, JobError> {
    let Some(PyJson::Str(raw_as_of)) = payload.attr_get("as_of_date")? else {
        return Ok(0);
    };
    let as_of = iso(fromisoformat(raw_as_of)?);
    let empty = PyJson::Dict(Vec::new());
    let forecast = dict_or_empty(payload, "forecast", &empty);
    let mut tx = pool.begin().await.map_err(db)?;
    let mut upserted = 0i64;
    for (metal_key, item) in forecast.as_dict().unwrap_or(&[]) {
        if !matches!(item, PyJson::Dict(_)) {
            continue;
        }
        let model_variant = str_or(item, "model_variant", "unknown");
        let baseline = as_decimal(item.get("start_price_per_gram"), PRICE_SCALE)?;
        let tilt = as_decimal(item.get("implied_daily_return_pct"), PCT_SCALE)?;
        let daily: &[PyJson] = match item.get("daily") {
            Some(PyJson::List(items)) => items.as_slice(),
            _ => &[],
        };
        // enumerate(daily, start=1)（飛ばした要素も数える）。
        for (index, daily_item) in daily.iter().enumerate() {
            if !matches!(daily_item, PyJson::Dict(_)) {
                continue;
            }
            let predicted = safe_float(daily_item.get("price_per_gram"))?;
            let (Some(PyJson::Str(raw_date)), Some(predicted)) =
                (daily_item.get("date"), predicted)
            else {
                continue;
            };
            let forecast_date = iso(fromisoformat(raw_date)?);
            let predicted = quantize(predicted, PRICE_SCALE)?;
            let lower = as_decimal(daily_item.get("lower_price_per_gram"), PRICE_SCALE)?;
            let upper = as_decimal(daily_item.get("upper_price_per_gram"), PRICE_SCALE)?;
            let offset = i32::try_from(index + 1).unwrap_or(i32::MAX);
            sqlx::query(RECORD_SQL)
                .bind(metal_key.clone())
                .bind(as_of.clone())
                .bind(forecast_date)
                .bind(offset)
                .bind(predicted)
                .bind(model_variant.clone())
                .bind(lower)
                .bind(upper)
                .bind(baseline.clone())
                .bind(tilt.clone())
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            upserted += 1;
        }
    }
    tx.commit().await.map_err(db)?;
    Ok(upserted)
}

/// 答え合わせの数（`reconcile_forecast_accuracy` の答え）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconcileStats {
    /// 見た行。
    pub checked: i64,
    /// 実績があった行。
    pub matched: i64,
    /// 実績が無かった行。
    pub unmatched: i64,
}

impl ReconcileStats {
    /// Python の辞書（`{"checked", "matched", "unmatched"}`）。
    pub fn to_py(&self) -> PyJson {
        PyJson::dict(vec![
            ("checked", PyJson::Int(self.checked)),
            ("matched", PyJson::Int(self.matched)),
            ("unmatched", PyJson::Int(self.unmatched)),
        ])
    }
}

/// 答え合わせを待つ 1 行（id・金属・予測日・予測・傾き無し・下・上）。
type PendingRow = (
    i32,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// numeric の文字を float に（`float(Decimal)`。10 進から最も近い倍精度）。
fn numeric_float(text: &str) -> Result<f64, Crash> {
    text.parse()
        .map_err(|e| Crash::new("ValueError", format!("数として読めません（{text:?}）: {e}")))
}

/// `reconcile_forecast_accuracy(session, max_rows=…)`（`today` は JST の今日）。
pub async fn reconcile_forecast_accuracy(
    pool: &PgPool,
    today: NaiveDate,
    max_rows: i64,
) -> Result<ReconcileStats, JobError> {
    let mut tx = pool.begin().await.map_err(db)?;
    let pending: Vec<PendingRow> = sqlx::query_as(PENDING_SQL)
        .bind(iso(today))
        .bind(max_rows)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
    if pending.is_empty() {
        return Ok(ReconcileStats {
            checked: 0,
            matched: 0,
            unmatched: 0,
        });
    }
    let mut dates: Vec<String> = pending.iter().map(|row| row.2.clone()).collect();
    dates.dedup();
    let mut keys: Vec<String> = pending.iter().map(|row| row.1.clone()).collect();
    keys.dedup();
    let actuals: Vec<(String, String, String)> = sqlx::query_as(ACTUAL_SQL)
        .bind(dates)
        .bind(keys)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
    let mut matched_rows = Vec::new();
    for (id, metal, date, predicted, baseline, lower, upper) in &pending {
        let Some((_, _, actual)) = actuals.iter().find(|(m, d, _)| m == metal && d == date) else {
            continue;
        };
        let actual_f = numeric_float(actual)?;
        let predicted_f = numeric_float(predicted)?;
        // as_decimal(((x - actual_f) / actual_f) * 100, PCT_SCALE)（有限でなければ None）。
        let percent = |value: f64| -> Result<Option<String>, Crash> {
            let pct = ((value - actual_f) / actual_f) * 100.0;
            if pct.is_finite() {
                quantize(pct, PCT_SCALE).map(Some)
            } else {
                Ok(None)
            }
        };
        let error_pct = if actual_f != 0.0 {
            percent(predicted_f)?
        } else {
            None
        };
        let baseline_error_pct = match baseline.as_deref() {
            Some(text) if actual_f != 0.0 => percent(numeric_float(text)?)?,
            _ => None,
        };
        let within = match (lower.as_deref(), upper.as_deref()) {
            (Some(lower), Some(upper)) => {
                Some(numeric_float(lower)? <= actual_f && actual_f <= numeric_float(upper)?)
            }
            _ => None,
        };
        matched_rows.push((*id, actual.clone(), error_pct, baseline_error_pct, within));
    }
    // ORM は変わった行を主キーの順に UPDATE する（表の中身は順に依らない）。
    matched_rows.sort_by_key(|row| row.0);
    let matched = matched_rows.len() as i64;
    for (id, actual, error_pct, baseline_error_pct, within) in matched_rows {
        sqlx::query(ACTUAL_UPDATE_SQL)
            .bind(id)
            .bind(actual)
            .bind(error_pct)
            .bind(baseline_error_pct)
            .bind(within)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    tx.commit().await.map_err(db)?;
    let checked = pending.len() as i64;
    Ok(ReconcileStats {
        checked,
        matched,
        unmatched: checked - matched,
    })
}

/// 直近の精度（`load_recent_forecast_error` の答え）。答え合わせの実績が無い金属は鍵ごと無い。
#[derive(Clone, Debug, PartialEq)]
pub struct RecentAccuracy {
    /// 見た日数。
    pub lookback_days: i64,
    /// 金属 → 予測の平均絶対誤差 %。
    pub mean_abs_error_pct: IndexMap<String, f64>,
    /// 金属 → 傾き無しの平均絶対誤差 %。
    pub baseline_mean_abs_error_pct: IndexMap<String, f64>,
    /// 金属 → 傾きの実績（`model_mae_pct`・`baseline_mae_pct`・`improvement_pct`・`samples`）。
    pub tilt_effect: IndexMap<String, Map<String, Value>>,
    /// 金属 → 区間に入った割合。
    pub coverage: IndexMap<String, f64>,
}

impl RecentAccuracy {
    /// Python の辞書。
    pub fn to_py(&self) -> PyJson {
        let floats = |values: &IndexMap<String, f64>| {
            PyJson::Dict(
                values
                    .iter()
                    .map(|(key, value)| (key.clone(), PyJson::Float(*value)))
                    .collect(),
            )
        };
        PyJson::dict(vec![
            ("lookback_days", PyJson::Int(self.lookback_days)),
            ("mean_abs_error_pct", floats(&self.mean_abs_error_pct)),
            (
                "baseline_mean_abs_error_pct",
                floats(&self.baseline_mean_abs_error_pct),
            ),
            (
                "tilt_effect",
                PyJson::Dict(
                    self.tilt_effect
                        .iter()
                        .map(|(key, map)| {
                            (key.clone(), pyjson::from_value(&Value::Object(map.clone())))
                        })
                        .collect(),
                ),
            ),
            ("coverage", floats(&self.coverage)),
        ])
    }
}

/// `load_recent_forecast_error(session, lookback_days=…)`（`today` は JST の今日）。並びは GROUP BY の答えの順。
pub async fn load_recent_forecast_error(
    pool: &PgPool,
    today: NaiveDate,
    lookback_days: i64,
) -> Result<RecentAccuracy, JobError> {
    let since = iso(today - chrono::TimeDelta::days(lookback_days));
    let until = iso(today);
    let mae_rows: Vec<(String, Option<String>, Option<String>, i64)> = sqlx::query_as(MAE_SQL)
        .bind(since.clone())
        .bind(until.clone())
        .fetch_all(pool)
        .await
        .map_err(db)?;
    let legacy_rows: Vec<(String, Option<String>)> = sqlx::query_as(LEGACY_SQL)
        .bind(since.clone())
        .bind(until.clone())
        .fetch_all(pool)
        .await
        .map_err(db)?;
    let coverage_rows: Vec<(String, i64, Option<i64>)> = sqlx::query_as(COVERAGE_SQL)
        .bind(since)
        .bind(until)
        .fetch_all(pool)
        .await
        .map_err(db)?;
    let mut accuracy = RecentAccuracy {
        lookback_days,
        mean_abs_error_pct: IndexMap::new(),
        baseline_mean_abs_error_pct: IndexMap::new(),
        tilt_effect: IndexMap::new(),
        coverage: IndexMap::new(),
    };
    for (metal, mae) in &legacy_rows {
        if let Some(mae) = mae {
            accuracy
                .mean_abs_error_pct
                .insert(metal.clone(), numeric_float(mae)?);
        }
    }
    for (metal, _, base, _) in &mae_rows {
        if let Some(base) = base {
            accuracy
                .baseline_mean_abs_error_pct
                .insert(metal.clone(), numeric_float(base)?);
        }
    }
    for (metal, mae, base, count) in &mae_rows {
        let (Some(mae), Some(base)) = (mae, base) else {
            continue;
        };
        let (mae, base) = (numeric_float(mae)?, numeric_float(base)?);
        if base == 0.0 || *count == 0 {
            continue;
        }
        let mut effect = Map::new();
        effect.insert("model_mae_pct".into(), json!(mae));
        effect.insert("baseline_mae_pct".into(), json!(base));
        effect.insert("improvement_pct".into(), json!((1.0 - mae / base) * 100.0));
        effect.insert("samples".into(), Value::from(*count));
        accuracy.tilt_effect.insert(metal.clone(), effect);
    }
    for (metal, total, hits) in &coverage_rows {
        if *total != 0 {
            let hits = hits.unwrap_or(0) as f64;
            accuracy
                .coverage
                .insert(metal.clone(), hits / *total as f64);
        }
    }
    Ok(accuracy)
}

/// 最新の meta（as_of・generated_at〔UTC〕・horizon・モデル・説明・為替の 4 つ・ニュースの 2 つ・JSON の 3 つ）。
type MetaRow = (
    String,
    String,
    i32,
    String,
    String,
    bool,
    String,
    Option<String>,
    Option<String>,
    bool,
    String,
    String,
    String,
    String,
);

/// 日次の 1 行（金属・予測日・今・最終日・その日・前日差・変化率・信頼度・傾き・下・上・根拠）。
type DailyRow = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    String,
);

/// `_headline_sections(meta)` の区画（見出し・AI・区間・精度・要約・内訳）。
struct Sections {
    sample_headlines: PyJson,
    llm: PyJson,
    interval: PyJson,
    accuracy: PyJson,
    summaries: PyJson,
    driver_breakdowns: PyJson,
}

/// `_headline_sections(meta)`（`sample_headlines` の鍵があれば新しい形、無ければ辞書全体が見出し）。
fn headline_sections(text: &str) -> Result<Sections, Crash> {
    let payload = json_loads(Some(text), PyJson::Dict(Vec::new()))?;
    let empty = || PyJson::Dict(Vec::new());
    let or_empty = |key: &str| {
        payload
            .get(key)
            .filter(|v| v.truthy())
            .cloned()
            .unwrap_or_else(empty)
    };
    if matches!(payload, PyJson::Dict(_)) && payload.get("sample_headlines").is_some() {
        return Ok(Sections {
            sample_headlines: or_empty("sample_headlines"),
            llm: or_empty("llm"),
            interval: or_empty("interval"),
            accuracy: or_empty("accuracy"),
            summaries: or_empty("summaries"),
            driver_breakdowns: or_empty("driver_breakdowns"),
        });
    }
    let sample_headlines = if matches!(payload, PyJson::Dict(_)) {
        payload.clone()
    } else {
        empty()
    };
    Ok(Sections {
        sample_headlines,
        llm: empty(),
        interval: empty(),
        accuracy: empty(),
        summaries: empty(),
        driver_breakdowns: empty(),
    })
}

/// numeric の文字か null を、float か `None` に。
fn optional_numeric(text: Option<&String>) -> Result<PyJson, Crash> {
    Ok(match text {
        Some(text) => PyJson::Float(numeric_float(text)?),
        None => PyJson::None,
    })
}

/// `_change_pct(bound, start_price)`（帯の端が今の値段から何 % 離れているか）。
fn change_pct(bound: &PyJson, start_price: f64) -> PyJson {
    match bound {
        PyJson::Float(bound) if start_price > 0.0 => {
            PyJson::Float(py_round((bound - start_price) / start_price * 100.0, 3))
        }
        _ => PyJson::None,
    }
}

/// `_metal_payload(metal_key, metal_rows, sections)`（行は日付の順に並べ替える。帯は最終日の行から）。
fn metal_payload(
    metal_key: &str,
    rows: &[&DailyRow],
    sections: &Sections,
    defaults: &StoreDefaults,
) -> Result<PyJson, Crash> {
    let mut sorted: Vec<(NaiveDate, &DailyRow)> = Vec::new();
    for row in rows {
        sorted.push((fromisoformat(&row.1)?, *row));
    }
    // sorted(key=forecast_date)（安定。同じ日付は元の順）。
    sorted.sort_by_key(|(date, _)| *date);
    let mut daily = Vec::new();
    for (_, row) in &sorted {
        daily.push(PyJson::dict(vec![
            ("date", PyJson::text(row.1.clone())),
            ("price_per_gram", PyJson::Float(numeric_float(&row.4)?)),
            ("delta_from_previous", optional_numeric(row.5.as_ref())?),
            ("lower_price_per_gram", optional_numeric(row.9.as_ref())?),
            ("upper_price_per_gram", optional_numeric(row.10.as_ref())?),
        ]));
    }
    let first = sorted[0].1;
    let start_price = numeric_float(&first.2)?;
    let last_daily = daily.last().cloned().unwrap_or(PyJson::Dict(Vec::new()));
    let projected_lower = last_daily
        .get("lower_price_per_gram")
        .cloned()
        .unwrap_or(PyJson::None);
    let projected_upper = last_daily
        .get("upper_price_per_gram")
        .cloned()
        .unwrap_or(PyJson::None);
    let interval_prob = safe_float_or(sections.interval.attr_get("prob")?, defaults.interval_prob)?;
    let summary = match &sections.summaries {
        PyJson::Dict(_) => sections
            .summaries
            .get(metal_key)
            .map_or_else(String::new, py_str),
        _ => String::new(),
    };
    let breakdown = match &sections.driver_breakdowns {
        PyJson::Dict(_) => sections
            .driver_breakdowns
            .get(metal_key)
            .filter(|value| value.truthy())
            .cloned()
            .unwrap_or_else(|| PyJson::List(Vec::new())),
        _ => PyJson::List(Vec::new()),
    };
    let lower_change = change_pct(&projected_lower, start_price);
    let upper_change = change_pct(&projected_upper, start_price);
    Ok(PyJson::dict(vec![
        ("start_price_per_gram", PyJson::Float(start_price)),
        (
            "projected_price_per_gram",
            PyJson::Float(numeric_float(&first.3)?),
        ),
        (
            "projected_change_pct_7d",
            PyJson::Float(numeric_float(&first.6)?),
        ),
        ("confidence", PyJson::Float(numeric_float(&first.7)?)),
        (
            "implied_daily_return_pct",
            PyJson::Float(numeric_float(&first.8)?),
        ),
        ("projected_lower_per_gram", projected_lower),
        ("projected_upper_per_gram", projected_upper),
        ("projected_lower_change_pct", lower_change),
        ("projected_upper_change_pct", upper_change),
        ("interval_prob", PyJson::Float(interval_prob)),
        ("daily", PyJson::List(daily)),
        (
            "drivers",
            json_loads(Some(first.11.as_str()), PyJson::List(Vec::new()))?,
        ),
        ("summary", PyJson::text(summary)),
        ("driver_breakdown", breakdown),
    ]))
}

/// `_signals_payload(meta, sections)`（保存されていない区画は既定で補う）。
fn signals_payload(
    meta: &MetaRow,
    sections: &Sections,
    defaults: &StoreDefaults,
) -> Result<PyJson, Crash> {
    let llm = if sections.llm.truthy() {
        sections.llm.clone()
    } else {
        PyJson::dict(vec![
            ("available", PyJson::Bool(false)),
            ("source", PyJson::text("Groq")),
            ("model", PyJson::text(defaults.llm_model.clone())),
            ("scores", PyJson::Dict(Vec::new())),
            ("confidences", PyJson::Dict(Vec::new())),
            ("rationales", PyJson::Dict(Vec::new())),
            ("global_comment", PyJson::text("")),
        ])
    };
    let interval = if sections.interval.truthy() {
        sections.interval.clone()
    } else {
        PyJson::dict(vec![
            ("prob", PyJson::Float(defaults.interval_prob)),
            (
                "tilt_max_pct_per_day",
                PyJson::Float(defaults.tilt_max_pct_per_day),
            ),
        ])
    };
    let accuracy = if sections.accuracy.truthy() {
        sections.accuracy.clone()
    } else {
        PyJson::dict(vec![
            ("available", PyJson::Bool(false)),
            ("lookback_days", PyJson::Int(14)),
            ("mean_abs_error_pct", PyJson::Dict(Vec::new())),
        ])
    };
    let weekly = match meta.8.as_ref() {
        Some(text) => PyJson::Float(numeric_float(text)?),
        None => PyJson::Float(0.0),
    };
    Ok(PyJson::dict(vec![
        (
            "usd_jpy",
            PyJson::dict(vec![
                ("available", PyJson::Bool(meta.5)),
                ("source", PyJson::text(meta.6.clone())),
                ("latest", optional_numeric(meta.7.as_ref())?),
                ("weekly_change_pct", weekly),
            ]),
        ),
        (
            "news",
            PyJson::dict(vec![
                ("available", PyJson::Bool(meta.9)),
                ("source", PyJson::text(meta.10.clone())),
                (
                    "sentiment",
                    json_loads(Some(meta.11.as_str()), PyJson::Dict(Vec::new()))?,
                ),
                (
                    "article_counts",
                    json_loads(Some(meta.12.as_str()), PyJson::Dict(Vec::new()))?,
                ),
                ("sample_headlines", sections.sample_headlines.clone()),
            ]),
        ),
        ("llm", llm),
        ("interval", interval),
        ("accuracy", accuracy),
    ]))
}

/// `datetime.isoformat()`（asyncpg は timestamptz を UTC で返す。マイクロ秒が 0 なら書かない）。
fn utc_isoformat(text: &str) -> String {
    let base = text.strip_suffix(".000000").unwrap_or(text);
    format!("{base}+00:00")
}

/// `_trim_payload_to_days(payload, days)`（保存済みの 7 日から先頭 days 日を切り出す。最終日に合わせて中心と変化率を
/// 作り直す。帯と帯の変化率は作り直さない〔Python のまま〕）。
pub fn trim_payload_to_days(payload: PyJson, days: i64) -> Result<PyJson, Crash> {
    let horizon = py_int(payload.get("horizon_days").unwrap_or(&PyJson::Int(7)))?;
    if i128::from(days) >= horizon {
        return Ok(payload);
    }
    // json_loads(json_dumps(payload)) の写し（この形の値は、書いて読み戻すと元と同じ値になる）。
    let mut trimmed = payload;
    trimmed.set("horizon_days", PyJson::Int(days));
    let take = usize::try_from(days).unwrap_or(0);
    let Some(PyJson::Dict(items)) = trimmed.get_mut("forecast") else {
        return Ok(trimmed);
    };
    for (_, item) in items.iter_mut() {
        let daily: Vec<PyJson> = match item.attr_get("daily")? {
            Some(PyJson::List(points)) => points.iter().take(take).cloned().collect(),
            Some(other) => {
                return Err(Crash::new(
                    "TypeError",
                    format!("'{}' object is not iterable", other.type_name()),
                ));
            }
            None => Vec::new(),
        };
        item.set("daily", PyJson::List(daily.clone()));
        let Some(last) = daily.last() else {
            continue;
        };
        let projected = last
            .attr_get("price_per_gram")?
            .cloned()
            .unwrap_or(PyJson::None);
        item.set("projected_price_per_gram", projected);
        let start = safe_float(item.get("start_price_per_gram"))?;
        let projected = safe_float(item.get("projected_price_per_gram"))?;
        if let (Some(start), Some(projected)) = (start, projected)
            && start != 0.0
            && projected != 0.0
        {
            let change = py_round(((projected - start) / start) * 100.0, 3);
            item.set("projected_change_pct_7d", PyJson::Float(change));
        }
    }
    Ok(trimmed)
}

/// `load_stored_weekly_forecast(session, days=…)`（保存済みの最新の予測。無ければ `None`。計算はしない）。
pub async fn load_stored_weekly_forecast(
    pool: &PgPool,
    days: i64,
    defaults: &StoreDefaults,
) -> Result<Option<PyJson>, JobError> {
    let meta: Option<MetaRow> = sqlx::query_as(META_LATEST_SQL)
        .fetch_optional(pool)
        .await
        .map_err(db)?;
    let Some(meta) = meta else {
        return Ok(None);
    };
    let rows: Vec<DailyRow> = sqlx::query_as(DAILY_FOR_SQL)
        .bind(meta.0.clone())
        .fetch_all(pool)
        .await
        .map_err(db)?;
    if rows.is_empty() {
        return Ok(None);
    }
    // by_metal.setdefault(row.metal_key, []).append(row)（金属は、行が出てきた順に並ぶ）。
    let mut by_metal: Vec<(String, Vec<&DailyRow>)> = Vec::new();
    for row in &rows {
        match by_metal.iter_mut().find(|(metal, _)| *metal == row.0) {
            Some((_, group)) => group.push(row),
            None => by_metal.push((row.0.clone(), vec![row])),
        }
    }
    let sections = headline_sections(&meta.13)?;
    let mut forecast = Vec::new();
    for (metal, group) in &by_metal {
        forecast.push((
            metal.clone(),
            metal_payload(metal, group, &sections, defaults)?,
        ));
    }
    let payload = PyJson::dict(vec![
        ("timezone", PyJson::text("Asia/Tokyo")),
        ("as_of_date", PyJson::text(meta.0.clone())),
        ("generated_at", PyJson::text(utc_isoformat(&meta.1))),
        ("horizon_days", PyJson::Int(i64::from(meta.2))),
        (
            "model",
            PyJson::dict(vec![
                ("name", PyJson::text(meta.3.clone())),
                ("description", PyJson::text(meta.4.clone())),
            ]),
        ),
        ("signals", signals_payload(&meta, &sections, defaults)?),
        ("forecast", PyJson::Dict(forecast)),
    ]);
    Ok(Some(trim_payload_to_days(payload, days)?))
}

/// API の読み方（[`load_stored_weekly_forecast`] を答えの JSON の値にする。DB の誤りも、NaN が入っていて JSON に
/// できないのも、拾えなかった例外〔素の 500〕）。既定はこのプロセスの環境変数（[`StoreDefaults::process`]）。
pub async fn load_stored_json(pool: &PgPool, days: i64) -> Result<Option<Value>, Crash> {
    let stored = load_stored_weekly_forecast(pool, days, StoreDefaults::process())
        .await
        .map_err(|e| Crash::new(&e.kind, e.message))?;
    stored.map(|payload| pyjson::to_value(&payload)).transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// as_decimal: 半分ちょうどは 0 から遠い方へ、符号は元のまま、指数の形も読み、28 桁を超えれば InvalidOperation。
    #[test]
    fn quantize_follows_python_decimal() {
        for (value, scale, want) in [
            (10123.45678, 4, "10123.4568"),
            (151.00005, 4, "151.0001"),
            (0.0000005, 6, "0.000001"),
            (1e-05, 4, "0.0000"),
            (-0.0, 4, "-0.0000"),
            (-0.00004, 4, "-0.0000"),
            (-2.00005, 4, "-2.0001"),
            (0.15, 6, "0.150000"),
            (1e20, 6, "100000000000000000000.000000"),
            (5e-324, 6, "0.000000"),
        ] {
            assert_eq!(quantize(value, scale).unwrap(), want, "{value} {scale}");
        }
        for bad in [1e23, f64::INFINITY, f64::NAN] {
            assert_eq!(
                quantize(bad, 6).unwrap_err().kind,
                "InvalidOperation",
                "{bad}"
            );
        }
        assert_eq!(as_decimal(Some(&PyJson::text("nan")), 4).unwrap(), None);
        assert_eq!(as_decimal(None, 4).unwrap(), None);
    }

    /// generated_at の読み方（拡張形式。読めないものは None で、今の時刻にする）。
    #[test]
    fn generated_at_follows_fromisoformat() {
        let read = |text: &str| generated_at_text(text);
        assert_eq!(
            read("2026-11-30T06:05:00.123456+09:00").as_deref(),
            Some("2026-11-30 06:05:00.123456+09:00")
        );
        assert_eq!(
            read("2026-11-30T06:05:00+09:00").as_deref(),
            Some("2026-11-30 06:05:00.000000+09:00")
        );
        assert_eq!(
            read("2026-11-30 06:05Z").as_deref(),
            Some("2026-11-30 06:05:00.000000+00:00")
        );
        assert_eq!(
            read("2026-11-30T06").as_deref(),
            Some("2026-11-30 06:00:00.000000")
        );
        assert_eq!(
            read("2026-11-30T06:05:00.5-0130").as_deref(),
            Some("2026-11-30 06:05:00.500000-01:30")
        );
        assert_eq!(read("2026-11-30").as_deref(), Some("2026-11-30 00:00:00"));
        for bad in [
            "2026-11-30T25:00",
            "not a date",
            "2026-11-30T06:05:00.1234567",
            "2026-13-01T00:00",
        ] {
            assert_eq!(read(bad), None, "{bad}");
        }
    }

    /// 日数を切る: 中心と変化率は最終日に合わせ、帯はそのまま。horizon 以上なら元のまま。
    #[test]
    fn payloads_are_trimmed_like_python() {
        let payload = pyjson::loads(
            r#"{"horizon_days": 3, "forecast": {"gold": {"start_price_per_gram": 100.0,
            "projected_price_per_gram": 103.0, "projected_change_pct_7d": 3.0, "projected_lower_per_gram": 90.0,
            "daily": [{"price_per_gram": 101.0}, {"price_per_gram": 102.0}, {"price_per_gram": 103.0}]},
            "silver": {"start_price_per_gram": 0, "daily": [{"price_per_gram": 5.0}]}}}"#,
        )
        .unwrap();
        let same = trim_payload_to_days(payload.clone(), 3).unwrap();
        assert_eq!(same, payload);
        let trimmed = trim_payload_to_days(payload, 2).unwrap();
        let gold = trimmed.get("forecast").unwrap().get("gold").unwrap();
        assert_eq!(trimmed.get("horizon_days"), Some(&PyJson::Int(2)));
        assert_eq!(gold.get("daily").unwrap().as_list().unwrap().len(), 2);
        assert_eq!(
            gold.get("projected_price_per_gram"),
            Some(&PyJson::Float(102.0))
        );
        assert_eq!(
            gold.get("projected_change_pct_7d"),
            Some(&PyJson::Float(2.0))
        );
        assert_eq!(
            gold.get("projected_lower_per_gram"),
            Some(&PyJson::Float(90.0))
        );
        let silver = trimmed.get("forecast").unwrap().get("silver").unwrap();
        assert_eq!(silver.get("projected_change_pct_7d"), None);
    }

    /// 旧い形の news_headlines_json（辞書全体が見出し）と、新しい形の読み分け。
    #[test]
    fn headline_sections_read_both_shapes() {
        let old = headline_sections(r#"{"gold": ["a"]}"#).unwrap();
        assert_eq!(
            old.sample_headlines.get("gold"),
            Some(&PyJson::List(vec![PyJson::text("a")]))
        );
        assert!(!old.llm.truthy());
        let new = headline_sections(
            r#"{"sample_headlines": {}, "llm": {"available": true}, "interval": null}"#,
        )
        .unwrap();
        assert!(new.llm.truthy());
        assert!(!new.interval.truthy());
        let broken = headline_sections("not json").unwrap();
        assert!(!broken.sample_headlines.truthy());
    }

    /// 書く文と読む文が、Python の models.py の表と列の名前・制約の名前を使っていること。
    #[test]
    fn the_statements_follow_the_models() {
        let models = include_str!("../../../../../webapp/models.py");
        for name in [
            "__tablename__ = \"weekly_forecast_meta\"",
            "__tablename__ = \"weekly_forecast_daily\"",
            "__tablename__ = \"forecast_accuracy_log\"",
            "name=\"uq_forecast_accuracy_key_asof_date\",",
        ] {
            assert!(models.contains(name), "{name}");
        }
        assert!(
            RECORD_SQL.contains("ON CONFLICT ON CONSTRAINT uq_forecast_accuracy_key_asof_date")
        );
        let accuracy = include_str!("../../../../../webapp/forecast_accuracy_service.py");
        for line in [
            "async def reconcile_forecast_accuracy(session: AsyncSession, *, max_rows: int = 500)",
            "async def load_recent_forecast_error(session: AsyncSession, *, lookback_days: int = 14)",
            "row.within_interval = bool(lower <= actual_f <= upper)",
            "\"improvement_pct\": (1.0 - float(mae) / float(base)) * 100.0,",
        ] {
            assert!(accuracy.contains(line), "{line}");
        }
        let service = include_str!("../../../../../webapp/forecast_service.py");
        for line in [
            "horizon = max(1, min(horizon_days, int(payload.get(\"horizon_days\", horizon_days))))",
            "raise RuntimeError(\"保存可能な予測データがありません。\")",
            "raise RuntimeError(\"as_of_date が予測payloadに存在しません。\")",
            "return round((bound - start_price) / start_price * 100, 3)",
        ] {
            assert!(service.contains(line), "{line}");
        }
    }
}
