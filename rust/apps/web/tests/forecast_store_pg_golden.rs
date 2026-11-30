//! 予測の保存・読み出し・答え合わせ（`sycs_webapp::forecast::store`）が、本物の Python の
//! `webapp/forecast_service.py`（`store_weekly_forecast`・`load_stored_weekly_forecast`）と
//! `webapp/forecast_accuracy_service.py`（`record_forecast_snapshot`・`reconcile_forecast_accuracy`・
//! `load_recent_forecast_error`）と同じ答えを返し、同じ表を残すこと（W3-6。計画 5.6 の 3.）。
//!
//! 基準は `fixtures/forecast_store_pg/expected.json`（generate.py が、空の Postgres に本物の `init_db` で表を作り、
//! cases.json の step を順に回した答えと、呼んだあとの表）。ここでは、空のスキーマに同じ形の表を作り（列と索引が
//! Alembic の作ったものと同じことを先に確かめる）、同じ文で行を入れ、同じ順に呼んで、答え（Python の `json.dumps` と
//! 同じ書き方。鍵の並びまで。読み出しの `forecast` の鍵の並びは、表の物理的な順で決まる）と表を比べる。時計は step の
//! now（無ければ文書の now）。
//!
//! 本物の Postgres が要るので `SYCS_TEST_DATABASE_URL` を使う（`#[ignore]`。CI は必ず回す）。

mod forecast_support;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use sycs_webapp::clock::{Clock, FixedClock};
use sycs_webapp::forecast::ForecastConfig;
use sycs_webapp::forecast::signals::SignalsConfig;
use sycs_webapp::forecast::store::{
    StoreDefaults, load_recent_forecast_error, load_stored_weekly_forecast,
    reconcile_forecast_accuracy, record_forecast_snapshot, store_weekly_forecast,
};
use sycs_webapp::jobs::JobError;

use forecast_support::{
    Differ, assert_same_tables, dec, enc, error_json, isolated_pool, read, run_sql, tables,
};

const FIXTURE: &str = "forecast_store_pg";

/// step の now（無ければ文書の now）に止めた時計。
fn clock_at(cases: &Value, step: &Value) -> FixedClock {
    let now = step
        .get("now")
        .and_then(Value::as_str)
        .unwrap_or_else(|| cases["now"].as_str().unwrap());
    FixedClock {
        now: DateTime::parse_from_rfc3339(now)
            .unwrap()
            .with_timezone(&Utc),
        monotonic: 0.0,
    }
}

/// step の整数の引数（無ければ既定）。
fn int_arg(step: &Value, key: &str, default: i64) -> i64 {
    step.get(key).and_then(Value::as_i64).unwrap_or(default)
}

/// fn の step を回し、答えを Python の道具と同じ書き方にする（例外は型と文）。
async fn run_fn(pool: &PgPool, cases: &Value, step: &Value, defaults: &StoreDefaults) -> Value {
    let library = &cases["library"];
    let clock = clock_at(cases, step);
    let today = clock.today_jst();
    let outcome: Result<Value, JobError> = match step["fn"].as_str().unwrap() {
        "store_weekly_forecast" => {
            let payload = dec(&step["payload"], library);
            let horizon = int_arg(step, "horizon_days", 7);
            store_weekly_forecast(pool, &payload, horizon, &clock, defaults)
                .await
                .map(|()| Value::Null)
        }
        "record_forecast_snapshot" => {
            let payload = dec(&step["payload"], library);
            record_forecast_snapshot(pool, &payload)
                .await
                .map(|count| json!(count))
        }
        "reconcile_forecast_accuracy" => {
            reconcile_forecast_accuracy(pool, today, int_arg(step, "max_rows", 500))
                .await
                .map(|stats| enc(&stats.to_py()))
        }
        "load_recent_forecast_error" => {
            load_recent_forecast_error(pool, today, int_arg(step, "lookback_days", 14))
                .await
                .map(|accuracy| enc(&accuracy.to_py()))
        }
        "load_stored_weekly_forecast" => {
            load_stored_weekly_forecast(pool, int_arg(step, "days", 7), defaults)
                .await
                .map(|payload| payload.as_ref().map_or(Value::Null, enc))
        }
        other => panic!("知らない fn: {other}"),
    };
    outcome.unwrap_or_else(|e| error_json(&e.kind, &e.message))
}

/// 同じ形の表に同じ行を入れて、Python の 5 つの関数と同じ答えを返し、同じ表を残すこと（列と索引も Alembic と同じ）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn store_matches_python_in_postgres() {
    let cases = read(FIXTURE, "cases.json");
    let expected = read(FIXTURE, "expected.json");
    let pool = isolated_pool("forecast_store").await;
    assert_same_tables(&pool, &expected).await;
    let defaults = StoreDefaults::new(
        &ForecastConfig::default(),
        &SignalsConfig::from_lookup(|_| None),
    );
    let steps = cases["steps"].as_array().unwrap();
    let results = expected["steps"].as_array().unwrap();
    assert_eq!(
        steps.len(),
        results.len(),
        "基準が例の文書と違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
    );
    let mut differ = Differ::default();
    for (step, want) in steps.iter().zip(results) {
        let name = step["name"].as_str().unwrap();
        assert_eq!(want["name"], step["name"], "基準の並びが例の文書と違う");
        if let Some(statements) = step["sql"].as_array() {
            run_sql(&pool, statements).await;
            continue;
        }
        let result = run_fn(&pool, &cases, step, &defaults).await;
        differ.check(&format!("「{name}」の答え"), &want["result"], &result);
        differ.check(
            &format!("「{name}」のあとの表"),
            &want["tables"],
            &tables(&pool).await,
        );
    }
    differ.finish();
}
