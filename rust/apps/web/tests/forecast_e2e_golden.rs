//! 予測の作り直しの通し（`sycs_webapp::forecast::service::WeeklyForecasts::refresh_weekly_forecast_cache`）が、本物の
//! Python の `refresh_weekly_forecast_cache` と同じ要求を外へ送り、同じ payload を作り、同じ表を残すこと（W3-6。
//! 計画 5.6 の 4.）。
//!
//! 基準は `fixtures/forecast_e2e/expected.json`（generate.py が、空の Postgres と偽の Frankfurter・Google News・Groq
//! で本物を回した答え。例は cases.json）。ここでも同じ答え方の偽物（`forecast_support::FakeRemote`）を立て、同じ表
//! （Alembic と同じ形であることを先に確かめる）に同じ文で行を入れ、時計を同じ時刻に止めて回し、次を比べる:
//!
//! - 偽物に届いた要求（役の順）: 為替とニュースのパスと問い合わせ・User-Agent、Groq の本文（モデル・プロンプトの文字
//!   そのもの・temperature・枠・JSON の求め方。鍵の並びには頼らない）・Authorization・Content-Type
//! - 作った payload（Python の `json.dumps` と同じ書き方。鍵の並び・小数の repr まで）か、例外の型と文
//! - 呼んだあとの予測の 3 つの表（id の順。作った・直した時刻は比べない）
//!
//! 本物の Postgres が要るので `SYCS_TEST_DATABASE_URL` を使う（`#[ignore]`。CI は必ず回す）。Groq の鍵は偽物にしか
//! 届かない。

mod forecast_support;

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sycs_core::env::Env;
use sycs_core::groq::{Groq, GroqConfig};
use sycs_webapp::clock::FixedClock;
use sycs_webapp::forecast::pyjson::{self, PyJson};
use sycs_webapp::forecast::service::{ForecastSettings, WEB_GROQ_USER_AGENT, WeeklyForecasts};
use sycs_webapp::forecast::signals::{GroqChat, JsonChat};

use forecast_support::{
    Differ, FakeRemote, TRUNCATE_SQL, apply_settings, assert_same_tables, dec, decided, enc,
    error_json, isolated_pool, read, run_sql, tables, written,
};

const FIXTURE: &str = "forecast_e2e";
/// 偽の Groq に渡す鍵（偽物にしか届かない）。
const FAKE_KEY: &str = "fixture-key";

/// 例の前に流す文（表を空にする文・文書の seed・例の seed）。
fn seed_statements(cases: &Value, case: &Value) -> Vec<Value> {
    let library = &cases["library"];
    let mut statements = vec![json!(TRUNCATE_SQL)];
    if case
        .get("seed_base")
        .and_then(Value::as_bool)
        .unwrap_or(true)
    {
        statements.extend(cases["seed"].as_array().unwrap().iter().cloned());
    }
    if let Some(extra) = case.get("seed").and_then(Value::as_array) {
        statements.extend(extra.iter().cloned());
    }
    statements
        .iter()
        .map(|statement| pyjson::to_value(&dec(statement, library)).unwrap())
        .collect()
}

/// 例の Groq の口（偽物の場所と、例の has_key のときだけ鍵）。
fn chat_for(case: &Value, fake: &FakeRemote) -> Arc<dyn JsonChat> {
    let mut values = HashMap::new();
    values.insert("GROQ_BASE_URL".to_string(), fake.groq_base());
    if case.get("has_key").and_then(Value::as_bool).unwrap_or(true) {
        values.insert("GROQ_API_KEY".to_string(), FAKE_KEY.to_string());
    }
    let env = Env::from_fn(move |key| values.get(key).cloned());
    let groq = Groq::with_user_agent(GroqConfig::from_env(&env), WEB_GROQ_USER_AGENT);
    Arc::new(GroqChat::new(Arc::new(groq)))
}

/// 例を 1 つ残らず回して、Python と同じ要求・同じ payload・同じ表になること。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn refresh_matches_python_end_to_end() {
    let cases = read(FIXTURE, "cases.json");
    let expected = read(FIXTURE, "expected.json");
    let pool = isolated_pool("forecast_e2e").await;
    assert_same_tables(&pool, &expected).await;
    let now = DateTime::parse_from_rfc3339(cases["now"].as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    let fake = FakeRemote::start().await;
    let documents = cases["cases"].as_array().unwrap();
    let results = expected["cases"].as_array().unwrap();
    assert_eq!(
        documents.len(),
        results.len(),
        "基準が例の文書と違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
    );
    let mut differ = Differ::default();
    for (case, want) in documents.iter().zip(results) {
        let name = case["name"].as_str().unwrap();
        assert_eq!(want["name"], case["name"], "基準の並びが例の文書と違う");
        run_sql(&pool, &seed_statements(&cases, case)).await;
        let script = pyjson::to_value(&dec(&case["script"], &cases["library"])).unwrap();
        fake.script(script);
        let mut settings = ForecastSettings::from_lookup(|_| None);
        settings.signals.fx_base_url = fake.fx_base();
        settings.signals.news_url_template = fake.news_template();
        apply_settings(&mut settings.signals, &case["settings"]);
        // 実績から決める重みは Python に無い（下の the_track_record_weighs_the_signals で見る）。
        settings.learn_weights = false;
        let clock = Arc::new(FixedClock {
            now,
            monotonic: 0.0,
        });
        let forecasts = WeeklyForecasts::new(pool.clone(), clock, chat_for(case, &fake), settings);
        let result = match forecasts.refresh_weekly_forecast_cache(7).await {
            Ok(payload) => json!({"payload": enc(&payload)}),
            Err(e) => error_json(&e.kind, &e.message),
        };
        differ.check(&format!("「{name}」の答え"), &want["result"], &result);
        differ.check_unordered(
            &format!("「{name}」の外への要求"),
            &want["requests"],
            &Value::Array(fake.sorted_records()),
        );
        differ.check(
            &format!("「{name}」のあとの表"),
            &want["tables"],
            &tables(&pool).await,
        );
    }
    differ.finish();
}

/// Workers AI の設定があれば、判定も要約も先にそちらへ尋ね、答えれば Groq には尋ねないこと。失敗したら Groq に
/// 尋ね直すこと（ここは Python には無い道なので、基準ではなく見込みと比べる）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn workers_ai_is_asked_before_groq() {
    let cases = read(FIXTURE, "cases.json");
    let expected = read(FIXTURE, "expected.json");
    let pool = isolated_pool("forecast_workers_ai").await;
    assert_same_tables(&pool, &expected).await;
    let now = DateTime::parse_from_rfc3339(cases["now"].as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    let fake = FakeRemote::start().await;
    // 全部が答える例。
    let case = &cases["cases"][0];
    let text = "上下どちらにも動く可能性があります。";
    let summaries = json!({"summaries": {"gold": text, "silver": text, "platinum": text}});
    let broken = json!({"status": 500, "content_type": "application/json", "body": "{}"});
    let steps = [
        (
            json!({"signal": decided(2.5, 0.5), "summary": written(&summaries.to_string())}),
            "Workers AI",
            vec!["workers:signal", "workers:summary"],
        ),
        (
            json!({"signal": broken, "summary": broken}),
            "Groq",
            vec![
                "groq:signal",
                "groq:summary",
                "workers:signal",
                "workers:summary",
            ],
        ),
    ];
    for (workers, source, roles) in steps {
        run_sql(&pool, &seed_statements(&cases, case)).await;
        let mut script = pyjson::to_value(&dec(&case["script"], &cases["library"])).unwrap();
        script["workers"] = workers;
        fake.script(script);
        let mut settings = ForecastSettings::from_lookup(|_| None);
        settings.signals.fx_base_url = fake.fx_base();
        settings.signals.news_url_template = fake.news_template();
        let clock = Arc::new(FixedClock {
            now,
            monotonic: 0.0,
        });
        let forecasts = WeeklyForecasts::new(pool.clone(), clock, chat_for(case, &fake), settings)
            .with_workers_ai(Some(fake.workers_ai()));
        let payload = forecasts.refresh_weekly_forecast_cache(7).await.unwrap();
        let asked: Vec<String> = fake
            .sorted_records()
            .iter()
            .map(|record| record["role"].as_str().unwrap().to_string())
            .filter(|role| role.starts_with("groq:") || role.starts_with("workers:"))
            .collect();
        assert_eq!(asked, roles, "{source}");
        let pick = |path: &[&str]| -> PyJson {
            path.iter()
                .fold(&payload, |value, key| value.get(key).unwrap())
                .clone()
        };
        assert_eq!(pick(&["signals", "llm", "source"]).as_str(), Some(source));
        let summary = pick(&["forecast", "gold", "summary"]);
        assert_eq!(summary.as_str() == Some(text), source == "Workers AI");
    }
}

/// 実績から決めた重みが予測に掛かり、使った材料が残ること。実績を読めなくても、傾けない予測を返すこと。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_track_record_weighs_the_signals() {
    let cases = read(FIXTURE, "cases.json");
    let expected = read(FIXTURE, "expected.json");
    let pool = isolated_pool("forecast_weights").await;
    assert_same_tables(&pool, &expected).await;
    let now = DateTime::parse_from_rfc3339(cases["now"].as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    let fake = FakeRemote::start().await;
    // 全部が答える例。金と銀には答えの出た予測が 1 日分だけある。
    let case = &cases["cases"][0];
    let refresh = async || {
        run_sql(&pool, &seed_statements(&cases, case)).await;
        fake.script(pyjson::to_value(&dec(&case["script"], &cases["library"])).unwrap());
        let mut settings = ForecastSettings::from_lookup(|_| None);
        settings.signals.fx_base_url = fake.fx_base();
        settings.signals.news_url_template = fake.news_template();
        let clock = Arc::new(FixedClock {
            now,
            monotonic: 0.0,
        });
        let payload = WeeklyForecasts::new(pool.clone(), clock, chat_for(case, &fake), settings)
            .refresh_weekly_forecast_cache(7)
            .await
            .unwrap();
        enc(payload.get("forecast").unwrap().get("gold").unwrap())
    };

    let gold = refresh().await;
    assert!(
        gold.to_string()
            .contains("スコア +0.400 / 確信度 0.600 / 実績の重み 0%"),
        "{gold}"
    );
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT json_build_array(metal_key, llm_weight BETWEEN 0.001 AND 0.01, \
         round(llm_pct_per_day::numeric, 3)::text, inputs->'llm'->>'rationale', \
         inputs->'metal' IS NOT NULL)::text FROM forecast_signal_log ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let rows: Vec<Value> = rows
        .iter()
        .map(|row| serde_json::from_str(row).unwrap())
        .collect();
    assert_eq!(
        rows,
        [
            json!(["gold", true, "0.192", "安全資産への需要", true]),
            json!(["silver", true, "-0.048", "工業需要の弱さ", true]),
            json!(["platinum", false, "0.000", "材料に乏しい", true]),
        ]
    );

    let broken = [
        json!("DROP TABLE forecast_signal_log"),
        json!("CREATE TABLE forecast_signal_log (id int)"),
    ];
    run_sql(&pool, &broken).await;
    let gold = refresh().await;
    assert_eq!(gold["implied_daily_return_pct"], json!({"$float": "0.0"}));
    assert_eq!(
        gold["projected_price_per_gram"],
        gold["start_price_per_gram"]
    );
}
