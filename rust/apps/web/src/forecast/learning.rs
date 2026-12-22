//! 予測の材料（為替・ニュース・AI の判定）を残し、過去の答え合わせから材料の重みを決める。
//!
//! 材料は中心を傾けるが、当たるとは限らない。2026-12-22 の直近 14 日は、傾けたほうが「今の値段のまま」より誤差が
//! 大きかった（金 13.2%・銀 3.3%・プラチナ 6.4%）。そこで、当たっていない材料は重みを 0 に近づける。
//!
//! - **残す**（[`record`]）: 予測のたびに、材料ごとの寄与・使った重み・AI に見せた材料を [`TABLE_SQL`] の表へ 1 金属
//!   1 行で足す（消さない）。`weekly_forecast_meta` は次の予測で上書きされ、`forecast_accuracy_log` には合計の傾きしか
//!   無いので、どの材料が当たったのかは、この表でしか分からない
//! - **重み**（[`load_weights`]）: 直近 [`WINDOW_DAYS`] 日の予測を 7 日後の値段と比べ、金属と材料ごとに 0〜1 で決める
//!   （[`weights_from`]）
//!
//! 重みは「材料の言う動き」に掛けて実際の動きにいちばん近くなる数（最小二乗）を、実績が少ないほど控えめな値へ寄せた
//! もの。寄せる先は、材料の合計の重み。その合計の重みは 0（傾けない）へ寄せる。材料ごとの記録が無い古い予測は、
//! `forecast_accuracy_log` の合計の傾きだけを使う。だから、表ができた日から合計の実績が効き、記録が貯まるほど材料ごとの
//! 実績に置き換わる。
//!
//! 表は Alembic の外の表（`web_vapid_key` と同じ扱い。版の確かめは数えない）。

use chrono::{NaiveDate, TimeDelta};
use indexmap::IndexMap;
use serde_json::Value;
use sqlx::PgPool;

use super::models::{MODEL_VARIANT, PerSignal};
use super::utils::clamp;
use crate::dates::iso;
use crate::jobs::JobError;
use crate::metals::METALS;

/// 表を作る文。`…_pct_per_day` は 1 日あたりの %（重みを掛ける前）、`tilt_pct_per_day` は使った傾き。
pub const TABLE_SQL: &str = "CREATE TABLE IF NOT EXISTS forecast_signal_log (\
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, metal_key varchar(32) NOT NULL, \
    as_of_date date NOT NULL, generated_at timestamptz NOT NULL, \
    start_price_per_gram double precision NOT NULL, fx_pct_per_day double precision NOT NULL, \
    news_pct_per_day double precision NOT NULL, llm_pct_per_day double precision NOT NULL, \
    fx_weight double precision NOT NULL, news_weight double precision NOT NULL, \
    llm_weight double precision NOT NULL, tilt_pct_per_day double precision NOT NULL, \
    inputs jsonb NOT NULL, created_at timestamptz NOT NULL DEFAULT now(), \
    UNIQUE (metal_key, as_of_date, generated_at))";

/// 1 行を足す文。
const RECORD_SQL: &str = "INSERT INTO forecast_signal_log (metal_key, as_of_date, generated_at, \
    start_price_per_gram, fx_pct_per_day, news_pct_per_day, llm_pct_per_day, fx_weight, \
    news_weight, llm_weight, tilt_pct_per_day, inputs) VALUES ($1, ($2)::text::date, \
    ($3)::text::timestamptz, $4, $5, $6, $7, $8, $9, $10, $11, ($12)::text::jsonb) \
    ON CONFLICT DO NOTHING";

/// 答えの出た予測（金属・為替・ニュース・AI・合計だけの傾き・7 日後の変化。どれも割合）。1 日に何度も作り直すので、
/// その日の最後の予測だけを使う（今の値段は同じなので、ほぼ同じ予測を何度も数えない）。
const CASES_SQL: &str = "WITH own AS (SELECT DISTINCT ON (metal_key, as_of_date) * \
    FROM forecast_signal_log WHERE as_of_date >= ($1)::text::date AND start_price_per_gram > 0 \
    ORDER BY metal_key, as_of_date, generated_at DESC) \
    SELECT own.metal_key::text, own.fx_pct_per_day / 100, own.news_pct_per_day / 100, \
    own.llm_pct_per_day / 100, NULL::double precision, \
    price.price_per_gram::double precision / own.start_price_per_gram - 1 \
    FROM own JOIN metal_price_daily price ON price.metal_key = own.metal_key \
    AND price.snapshot_date = own.as_of_date + 7 \
    UNION ALL SELECT old.metal_key::text, NULL, NULL, NULL, \
    old.tilt_pct_per_day::double precision / 100, \
    (old.actual_price_per_gram / old.baseline_price_per_gram - 1)::double precision \
    FROM forecast_accuracy_log old WHERE old.as_of_date >= ($1)::text::date \
    AND old.horizon_offset_days = 7 AND old.model_variant = $2 AND old.tilt_pct_per_day IS NOT NULL \
    AND old.actual_price_per_gram IS NOT NULL AND old.baseline_price_per_gram > 0 \
    AND NOT EXISTS (SELECT 1 FROM forecast_signal_log own WHERE own.metal_key = old.metal_key \
    AND own.as_of_date = old.as_of_date)";

/// 実績を見る日数。長いと、当たるようになった・当たらなくなった変化に気づくのが遅れる。
pub const WINDOW_DAYS: i64 = 90;
/// 控えめな値へ寄せる強さ（上限いっぱいに傾けた予測の、重ならない何週間ぶんか）。
pub const PRIOR_WEEKS: f64 = 4.0;
/// 何日後の値段と比べるか。毎日の予測の 7 日間は重なるので、1 日ぶんは 1/7 と数える。
const HORIZON_DAYS: f64 = 7.0;

/// 答えの出た 1 日ぶんの予測（どれも割合。1% は 0.01）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Case {
    /// 材料ごとの寄与（1 日あたり。重みを掛ける前。古い予測には無い）。
    pub parts: Option<PerSignal>,
    /// 合計の傾き（1 日あたり。上限で切ったもの）。
    pub total: f64,
    /// 7 日後までの実際の変化。
    pub outcome: f64,
}

/// 1 金属の重みと、決めるのに使った日数。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Learned {
    /// 材料ごとの重み（0〜1）。
    pub weights: PerSignal,
    /// 答えの出た予測の日数。
    pub days: usize,
}

/// 残す 1 行。
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// 金属の鍵。
    pub metal_key: &'static str,
    /// 今の値段。
    pub start_price: f64,
    /// 材料ごとの寄与（1 日あたりの割合。重みを掛ける前）。
    pub parts: PerSignal,
    /// 使った重み。
    pub weights: PerSignal,
    /// 使った傾き（%/日）。
    pub tilt_pct_per_day: f64,
    /// そのときの材料（AI に見せたものと、AI の答え）。
    pub inputs: Value,
}

/// `（材料の言う 1 日あたりの動き, 実際の動き）` の並びから重みを決める。
fn fit(pairs: impl Iterator<Item = (f64, f64)>, strength: f64, prior: f64) -> f64 {
    let (mut square, mut product) = (0.0, 0.0);
    for (daily, outcome) in pairs {
        let said = daily * HORIZON_DAYS;
        square += said * said / HORIZON_DAYS;
        product += said * outcome / HORIZON_DAYS;
    }
    let bottom = square + strength;
    if bottom > 0.0 {
        clamp((product + strength * prior) / bottom, 0.0, 1.0)
    } else {
        prior
    }
}

/// 1 金属の重み。`tilt_max` は傾きの上限（1 日あたりの割合）。
pub fn weights_from(cases: &[Case], tilt_max: f64) -> PerSignal {
    let widest = tilt_max * HORIZON_DAYS;
    let strength = PRIOR_WEEKS * widest * widest;
    let whole = fit(
        cases.iter().map(|case| (case.total, case.outcome)),
        strength,
        0.0,
    );
    let part = |pick: fn(PerSignal) -> f64| {
        let pairs = cases
            .iter()
            .filter_map(|case| case.parts.map(|parts| (pick(parts), case.outcome)));
        fit(pairs, strength, whole)
    };
    PerSignal {
        fx: part(|parts| parts.fx),
        news: part(|parts| parts.news),
        llm: part(|parts| parts.llm),
    }
}

/// sqlx の失敗を、定期の仕事の失敗にする。
fn db(error: sqlx::Error) -> JobError {
    JobError::from_sqlx(&error)
}

/// [`CASES_SQL`] の 1 行。
type CaseRow = (
    String,
    Option<f64>,
    Option<f64>,
    Option<f64>,
    Option<f64>,
    f64,
);

/// 直近の実績から、全部の金属の重みを決める（実績が無い金属は 0）。
pub async fn load_weights(
    pool: &PgPool,
    today: NaiveDate,
    tilt_max: f64,
) -> Result<IndexMap<&'static str, Learned>, JobError> {
    sqlx::query(TABLE_SQL).execute(pool).await.map_err(db)?;
    let rows: Vec<CaseRow> = sqlx::query_as(CASES_SQL)
        .bind(iso(today - TimeDelta::days(WINDOW_DAYS)))
        .bind(MODEL_VARIANT)
        .fetch_all(pool)
        .await
        .map_err(db)?;
    let mut cases: IndexMap<&str, Vec<Case>> = IndexMap::new();
    for (metal, fx, news, llm, total, outcome) in &rows {
        let parts = match (fx, news, llm) {
            (Some(fx), Some(news), Some(llm)) => Some(PerSignal {
                fx: *fx,
                news: *news,
                llm: *llm,
            }),
            _ => None,
        };
        let total = parts.map_or(total.unwrap_or(0.0), |parts| {
            clamp(parts.sum(), -tilt_max, tilt_max)
        });
        cases.entry(metal).or_default().push(Case {
            parts,
            total,
            outcome: *outcome,
        });
    }
    Ok(METALS
        .iter()
        .map(|metal| {
            let cases = cases.get(metal.key).map_or(&[][..], Vec::as_slice);
            let learned = Learned {
                weights: weights_from(cases, tilt_max),
                days: cases.len(),
            };
            (metal.key, learned)
        })
        .collect())
}

/// 材料を残す（全部の金属を 1 つのトランザクションで）。`generated_at` は予測の時刻（ISO 8601）。
pub async fn record(
    pool: &PgPool,
    as_of: NaiveDate,
    generated_at: &str,
    records: &[Record],
) -> Result<(), JobError> {
    sqlx::query(TABLE_SQL).execute(pool).await.map_err(db)?;
    let mut tx = pool.begin().await.map_err(db)?;
    for record in records {
        sqlx::query(RECORD_SQL)
            .bind(record.metal_key)
            .bind(iso(as_of))
            .bind(generated_at)
            .bind(record.start_price)
            .bind(record.parts.fx * 100.0)
            .bind(record.parts.news * 100.0)
            .bind(record.parts.llm * 100.0)
            .bind(record.weights.fx)
            .bind(record.weights.news)
            .bind(record.weights.llm)
            .bind(record.tilt_pct_per_day)
            .bind(record.inputs.to_string())
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    tx.commit().await.map_err(db)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 傾きの上限（既定の 0.15%/日）。
    const MAX: f64 = 0.0015;

    /// 材料ごとの記録がある予測。
    fn case(news: f64, llm: f64, outcome: f64) -> Case {
        let parts = PerSignal { fx: 0.0, news, llm };
        Case {
            parts: Some(parts),
            total: clamp(parts.sum(), -MAX, MAX),
            outcome,
        }
    }

    /// 上がる日と下がる日が交互に来る `days` 日ぶんの予測。
    fn cases(days: usize, make: impl Fn(f64) -> Case) -> Vec<Case> {
        (0..days)
            .map(|day| make(if day % 2 == 0 { 1.0 } else { -1.0 }))
            .collect()
    }

    /// 実績が無ければ傾けないこと。上限が 0 でも割り算で壊れないこと。
    #[test]
    fn without_a_track_record_nothing_is_tilted() {
        assert_eq!(weights_from(&[], MAX), PerSignal::all(0.0));
        assert_eq!(weights_from(&[], 0.0), PerSignal::all(0.0));
    }

    /// 逆を言う材料は 0、言ったとおりに動いた材料は、実績が貯まるほど 1 に近づくこと。
    #[test]
    fn the_track_record_decides() {
        let wrong = cases(60, |sign| case(0.0, sign * 0.0015, -sign * 0.02));
        assert_eq!(weights_from(&wrong, MAX).llm, 0.0);
        let right = |days| {
            let cases = cases(days, |sign| case(0.0, sign * 0.0015, sign * 0.0105));
            weights_from(&cases, MAX).llm
        };
        let (week, quarter) = (right(7), right(90));
        assert!(week < 0.4, "{week}");
        assert!(quarter > 0.85, "{quarter}");
    }

    /// 大げさな材料は、実際の動きに合う大きさまで縮めること。
    #[test]
    fn an_exaggerating_signal_is_scaled_down() {
        let cases = cases(90, |sign| case(0.0, sign * 0.006, sign * 0.0105));
        let weight = weights_from(&cases, MAX).llm;
        assert!((0.2..0.35).contains(&weight), "{weight}");
    }

    /// 材料ごとに分けること（当たるニュースは残し、外れる AI は止める）。
    #[test]
    fn each_signal_is_judged_on_its_own() {
        let cases: Vec<Case> = (0..80)
            .map(|day| {
                let news = if day % 2 == 0 { 0.0015 } else { -0.0015 };
                let llm = if day % 4 < 2 { 0.0015 } else { -0.0015 };
                case(news, llm, 7.0 * news - 7.0 * llm)
            })
            .collect();
        let weights = weights_from(&cases, MAX);
        assert!(weights.news > 0.7, "{weights:?}");
        assert_eq!(weights.llm, 0.0);
    }

    /// 材料ごとの記録が無い古い予測だけなら、合計の実績を全部の材料に使うこと。
    #[test]
    fn old_forecasts_share_the_total() {
        let old = cases(90, |sign| Case {
            parts: None,
            total: sign * 0.0015,
            outcome: sign * 0.0105,
        });
        let weights = weights_from(&old, MAX);
        assert!(weights.llm > 0.7, "{weights:?}");
        assert_eq!(weights, PerSignal::all(weights.llm));
    }
}
