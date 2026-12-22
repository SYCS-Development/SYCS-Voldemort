//! 予測の材料の記録と、実績から決める重み（`sycs_webapp::forecast::learning`）を、本物の Postgres で確かめる。
//! 計算そのものは `learning` の単体テスト、作り直しの中での使われ方は `forecast_e2e_golden` が見る。
//!
//! `SYCS_TEST_DATABASE_URL` が要るので `#[ignore]`。CI は必ず回す。

mod forecast_support;

use chrono::{NaiveDate, TimeDelta};
use serde_json::json;
use sqlx::PgPool;
use sycs_webapp::dates::iso;
use sycs_webapp::forecast::PerSignal;
use sycs_webapp::forecast::learning::{self, Learned, Record};

use forecast_support::{create_tables, isolated_pool, run_sql};

/// 傾きの上限（既定の 0.15%/日）。
const MAX: f64 = 0.0015;

fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 30).unwrap()
}

/// `days` 日前。
fn ago(days: i64) -> NaiveDate {
    today() - TimeDelta::days(days)
}

/// 金の予測を 1 回ぶん残す（今の値段は 100）。
async fn forecast(pool: &PgPool, as_of: NaiveDate, hour: u32, news: f64, llm: f64) {
    let record = Record {
        metal_key: "gold",
        start_price: 100.0,
        parts: PerSignal { fx: 0.0, news, llm },
        weights: PerSignal::all(1.0),
        tilt_pct_per_day: 0.0,
        inputs: json!({"llm": {"score": 0.5}}),
    };
    let generated_at = format!("{}T{hour:02}:05:00+09:00", iso(as_of));
    learning::record(pool, as_of, &generated_at, &[record])
        .await
        .unwrap();
}

/// 金のその日の値段。
async fn price(pool: &PgPool, date: NaiveDate, price: f64) {
    sqlx::query(
        "INSERT INTO metal_price_daily (metal_key, metal_code, snapshot_date, price_per_gram) \
         VALUES ('gold', 'XAU', ($1)::text::date, ($2)::float8::numeric)",
    )
    .bind(iso(date))
    .bind(price)
    .execute(pool)
    .await
    .unwrap();
}

async fn learned(pool: &PgPool, metal: &str) -> Learned {
    learning::load_weights(pool, today(), MAX).await.unwrap()[metal]
}

/// 残した材料を 7 日後の値段と比べ、当たる材料だけを使うこと。数えるのは、その日の最後の予測・答えの出た予測・
/// 直近の予測だけであること。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn recorded_signals_are_judged_by_the_price_a_week_later() {
    let pool = isolated_pool("forecast_learning").await;
    create_tables(&pool).await;
    for days in 8..68 {
        let sign = if days % 2 == 0 { 1.0 } else { -1.0 };
        // 朝の予測は逆を言っていた。使うのは夕方の予測。
        forecast(&pool, ago(days), 6, sign * 0.001, sign * -0.0015).await;
        forecast(&pool, ago(days), 18, sign * -0.001, sign * 0.0015).await;
        price(&pool, ago(days - 7), 100.0 + sign * 2.0).await;
    }
    // まだ答えの出ていない予測と、古すぎる予測。
    forecast(&pool, ago(3), 18, 0.001, -0.0015).await;
    forecast(&pool, ago(91), 18, 0.001, -0.0015).await;
    price(&pool, ago(84), 110.0).await;

    let gold = learned(&pool, "gold").await;
    assert_eq!(gold.days, 60);
    assert_eq!((gold.weights.news, gold.weights.llm), (0.0, 1.0));
    let silver = learned(&pool, "silver").await;
    assert_eq!((silver.days, silver.weights), (0, PerSignal::all(0.0)));

    // 同じ予測をもう一度残しても、増えも変わりもしない。
    forecast(&pool, ago(8), 18, 0.0, 0.0).await;
    assert_eq!(learned(&pool, "gold").await, gold);
}

/// 材料の記録が無い日は、`forecast_accuracy_log` の 7 日後の合計で決めること。記録がある日は二重に数えないこと。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn older_forecasts_are_judged_by_their_total() {
    let pool = isolated_pool("forecast_learning_old").await;
    create_tables(&pool).await;
    // 7 日後は言ったとおり、6 日後は逆に動いた。プラチナは別のモデルの予測。
    run_sql(
        &pool,
        &[json!(
            "INSERT INTO forecast_accuracy_log (metal_key, as_of_date, forecast_date, \
             horizon_offset_days, predicted_price_per_gram, model_variant, actual_price_per_gram, \
             baseline_price_per_gram, tilt_pct_per_day) \
             SELECT m.metal_key, DATE '2026-11-30' - n, DATE '2026-11-30' - n + h, h, 100, m.model, \
             100 + (CASE WHEN n % 2 = 0 THEN 1 ELSE -1 END) * (CASE WHEN h = 7 THEN 1 ELSE -5 END), \
             100, (CASE WHEN n % 2 = 0 THEN 0.1 ELSE -0.1 END) \
             FROM (VALUES ('gold', 'interval_rw_v1'), ('platinum', 'sarimax')) AS m(metal_key, model) \
             CROSS JOIN generate_series(8, 67) AS n CROSS JOIN generate_series(6, 7) AS h"
        )],
    )
    .await;
    let gold = learned(&pool, "gold").await;
    assert_eq!(gold.days, 60);
    assert!((0.6..0.8).contains(&gold.weights.llm), "{gold:?}");
    assert_eq!(gold.weights, PerSignal::all(gold.weights.llm));
    assert_eq!(learned(&pool, "platinum").await.days, 0);

    forecast(&pool, ago(8), 18, 0.0, 0.0015).await;
    price(&pool, ago(1), 101.0).await;
    assert_eq!(learned(&pool, "gold").await.days, 60);
}
