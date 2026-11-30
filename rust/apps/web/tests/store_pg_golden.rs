//! 値段の置き場の Postgres の読み書き（`sycs_webapp::store_pg`・`ingest`・`repair`）が、本物の Python の
//! `webapp/snapshot_service.py`・`webapp/repair_service.py` と同じ答えを返し、同じ表を残すこと。表の版の確かめ
//! （`sycs_webapp::db::check_schema`）が `alembic_version` を読み分けること。
//!
//! 基準は `fixtures/store_pg/expected.json`（generate.py が、空の Postgres に本物の `init_db` で Alembic の移行を
//! 流して表を作り、cases.json の行を入れて、読む 3 つ〔W3-3〕と `store_snapshot`・`repair_metalprice_integrity`
//! 〔W3-5〕を呼んだ答え）。ここでは、空のスキーマに同じ形の表（0001 の移行と同じ列。[`DDL`]）を作り、**列の形が
//! Alembic の作ったものと同じことを先に確かめてから**、同じ行を同じ文で入れ、同じ順に呼んで、答えを同じ書き方
//! （Python の `json.dumps`。鍵の並びと小数の書き方まで）で比べる。書く 2 つは、偽物に届いた呼び出しと、呼んだ
//! あとの表（id の順）も比べる（値段の API・保存済みの予測・作り直しは例の step が決める偽物。時計は step の now）。
//!
//! - 本物の Postgres が要るので `SYCS_TEST_DATABASE_URL` を使う。手元では飛ばし（`#[ignore]`）、CI は Postgres 16 を
//!   立てて `--include-ignored` で必ず回す
//! - テスト同士がぶつからないよう、テストごとに別のスキーマを使う（search_path をそのスキーマだけにする）

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{Map, Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use sycs_core::metal::{MetalError, PricesByCode};
use sycs_core::python_json::{COMPACT, dumps};
use sycs_webapp::clock::FixedClock;
use sycs_webapp::db::{EXPECTED_REVISION, SchemaCheck, check_schema, startup_schema_check};
use sycs_webapp::ingest::{PriceFuture, PriceSource, SnapshotRow, store_snapshot};
use sycs_webapp::jobs::{Forecasts, JobError, JobFuture};
use sycs_webapp::repair::Repairer;
use sycs_webapp::store::{History, LatestRows, PriceStore};
use sycs_webapp::store_pg::PgPriceStore;

static COUNTER: AtomicU32 = AtomicU32::new(0);

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/store_pg");

/// テストの表（`migrations/versions/0001_initial_schema.py` の `metal_price_daily` と同じ列・制約・索引）。
const DDL: [&str; 3] = [
    "CREATE TABLE metal_price_daily (id SERIAL NOT NULL, \
     metal_key VARCHAR(32) NOT NULL, metal_code VARCHAR(16) NOT NULL, snapshot_date DATE NOT NULL, \
     price_per_gram NUMERIC(18, 4) NOT NULL, delta_from_previous NUMERIC(18, 4), \
     created_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, PRIMARY KEY (id), \
     CONSTRAINT uq_metal_price_daily_key_date UNIQUE (metal_key, snapshot_date))",
    "CREATE INDEX ix_metal_price_daily_snapshot_date ON metal_price_daily (snapshot_date)",
    "CREATE INDEX ix_metal_price_daily_metal_key_date ON metal_price_daily (metal_key, snapshot_date)",
];
/// generate.py の `COLUMNS_SQL` と同じ文（表の形）。
const COLUMNS_SQL: &str = "SELECT column_name::text, data_type::text, \
    character_maximum_length::int, numeric_precision::int, numeric_scale::int, is_nullable::text \
    FROM information_schema.columns \
    WHERE table_schema = current_schema() AND table_name = 'metal_price_daily' \
    ORDER BY ordinal_position";
/// generate.py の `INSERT_SQL` と同じ文（`$n` の書き方。日付と値段は文字を Postgres に読ませる）。
const INSERT_SQL: &str = "INSERT INTO metal_price_daily \
    (metal_key, metal_code, snapshot_date, price_per_gram, delta_from_previous) \
    VALUES ($1, $2, ($3)::text::date, ($4)::text::numeric, ($5)::text::numeric)";
/// generate.py の `TABLE_SQL` と同じ文（書いたあとの表）。
const TABLE_SQL: &str = "SELECT id, metal_key, metal_code, to_char(snapshot_date, 'YYYY-MM-DD'), \
    price_per_gram::text, delta_from_previous::text FROM metal_price_daily ORDER BY id";

/// 表の形の 1 列（名前・型・文字の長さ・数の桁・小数の桁・null を許すか）。
type Column = (
    String,
    String,
    Option<i32>,
    Option<i32>,
    Option<i32>,
    String,
);
/// 表の 1 行（id・金属・コード・日付・値段・前日差）。
type TableRow = (i32, String, String, String, String, Option<String>);

fn read(name: &str) -> Value {
    let path = format!("{DIR}/{name}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{path} が読めません: {e}。CI の「基準」が作ったものを取ってきてコミットすること")
    });
    serde_json::from_str(&text).unwrap()
}

/// テスト 1 本ぶんの、空のスキーマにつないだ接続の束。
async fn isolated_pool(name: &str) -> PgPool {
    let url = std::env::var("SYCS_TEST_DATABASE_URL")
        .expect("SYCS_TEST_DATABASE_URL が無い（CI では必須。手元では Postgres を立てて渡す）");
    let schema = format!(
        "t_web_{}_{}_{}",
        name,
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    );
    let admin = PgPool::connect(&url)
        .await
        .expect("Postgres につながらない");
    // スキーマ名はこのテストが英数字だけで作ったもの（外から来た文字列は入らない）。
    sqlx::query(AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    let options: PgConnectOptions = url
        .parse::<PgConnectOptions>()
        .unwrap()
        .options([("search_path", schema.as_str())])
        .application_name(&schema);
    PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .unwrap()
}

/// 表を作り、形（information_schema）を JSON の並び（generate.py と同じ形）で返す。
async fn create_table(pool: &PgPool) -> Value {
    for ddl in DDL {
        sqlx::query(ddl).execute(pool).await.unwrap();
    }
    let columns: Vec<Column> = sqlx::query_as(COLUMNS_SQL).fetch_all(pool).await.unwrap();
    let rows: Vec<Value> = columns
        .into_iter()
        .map(|(name, kind, length, precision, scale, nullable)| {
            json!([name, kind, length, precision, scale, nullable])
        })
        .collect();
    Value::Array(rows)
}

/// insert の step の行を入れる。
async fn insert_rows(pool: &PgPool, rows: &[Value]) {
    for row in rows {
        let text = |column: &str| row[column].as_str().map(str::to_string);
        sqlx::query(INSERT_SQL)
            .bind(text("metal_key").unwrap())
            .bind(text("metal_code").unwrap())
            .bind(text("snapshot_date").unwrap())
            .bind(text("price_per_gram").unwrap())
            .bind(text("delta_from_previous"))
            .execute(pool)
            .await
            .unwrap();
    }
}

/// 書いたあとの表（generate.py の `_read_rows` と同じ形）。
async fn table(pool: &PgPool) -> Value {
    let rows: Vec<TableRow> = sqlx::query_as(TABLE_SQL).fetch_all(pool).await.unwrap();
    Value::Array(
        rows.into_iter()
            .map(|(id, key, code, date, price, delta)| json!([id, key, code, date, price, delta]))
            .collect(),
    )
}

fn iso(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

/// generate.py の `encode_latest` と同じ形（金属の鍵の順。値段は文字のまま）。
fn latest_json(rows: &LatestRows) -> Value {
    let mut map = Map::new();
    for (metal, row) in rows {
        let value = json!({
            "snapshot_date": iso(row.snapshot_date),
            "price_per_gram": row.price_per_gram,
            "delta_from_previous": row.delta_from_previous,
        });
        map.insert(metal.clone(), value);
    }
    Value::Object(map)
}

/// Python の `load_history` の答えの形（金属の並びのまま。値段は float、前日差は float か null）。
fn history_json(history: &History) -> Value {
    let mut map = Map::new();
    for (metal, points) in history {
        let points: Vec<Value> = points
            .iter()
            .map(|point| {
                json!({
                    "date": iso(point.date),
                    "price_per_gram": point.price_per_gram,
                    "delta_from_previous": point.delta_from_previous,
                })
            })
            .collect();
        map.insert(metal.clone(), Value::Array(points));
    }
    Value::Object(map)
}

/// generate.py の `encode_records` と同じ形。
fn records_json(records: &[SnapshotRow]) -> Value {
    Value::Array(
        records
            .iter()
            .map(|row| {
                json!({
                    "metal_key": row.metal_key,
                    "snapshot_date": iso(row.snapshot_date),
                    "price_per_gram": row.price_per_gram,
                    "delta_from_previous": row.delta_from_previous,
                })
            })
            .collect(),
    )
}

/// generate.py の `encode_error` と同じ形。
fn error_json(error: &JobError) -> Value {
    json!({"error": {"type": error.kind, "message": error.message}})
}

/// 例の step が決める偽物（値段の API・保存済みの予測・作り直し）。届いた呼び出しを generate.py と同じ形で控える。
struct StepFakes {
    step: Value,
    calls: Mutex<Vec<Value>>,
}

impl StepFakes {
    fn new(step: &Value) -> Self {
        Self {
            step: step.clone(),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn note(&self, call: Value) {
        self.calls.lock().unwrap().push(call);
    }

    fn calls(&self) -> Value {
        Value::Array(self.calls.lock().unwrap().clone())
    }
}

impl PriceSource for StepFakes {
    fn fetch_prices<'a>(&'a self, codes: &'a [&'a str]) -> PriceFuture<'a> {
        self.note(json!({"fn": "fetch_metal_prices_per_gram", "codes": codes}));
        let answer = match self.step.get("prices_raise") {
            Some(spec) => Err(MetalError::Other(
                spec["message"].as_str().unwrap_or_default().to_string(),
            )),
            None => {
                let mut prices = PricesByCode::new();
                if let Some(given) = self.step["prices"].as_object() {
                    for (code, value) in given {
                        prices.insert(code.clone(), value.as_f64().unwrap());
                    }
                }
                Ok(prices)
            }
        };
        Box::pin(async move { answer })
    }
}

impl Forecasts for StepFakes {
    fn load_stored(&self, days: u32) -> JobFuture<'_, Option<Value>> {
        self.note(json!({"fn": "load_stored_weekly_forecast", "days": days}));
        let stored = match self.step.get("stored_forecast") {
            None | Some(Value::Null) => None,
            Some(payload) => Some(payload.clone()),
        };
        Box::pin(async move { Ok(stored) })
    }

    fn refresh(&self, horizon_days: u32) -> JobFuture<'_, ()> {
        self.note(json!({"fn": "refresh_weekly_forecast_cache", "horizon_days": horizon_days}));
        let answer = match self.step.get("refresh_raise") {
            Some(spec) => Err(JobError::new(
                spec["$raise"].as_str().unwrap(),
                spec["message"].as_str().unwrap_or_default(),
            )),
            None => Ok(()),
        };
        Box::pin(async move { answer })
    }

    fn reconcile(&self) -> JobFuture<'_, ()> {
        Box::pin(async {
            Err(JobError::new("RuntimeError", "修復は答え合わせを呼ばない"))
        })
    }
}

/// step の now に止めた時計。
fn clock_at(step: &Value) -> FixedClock {
    let now = step["now"].as_str().expect("修復の step には now が要る");
    FixedClock {
        now: DateTime::parse_from_rfc3339(now)
            .unwrap()
            .with_timezone(&Utc),
        monotonic: 0.0,
    }
}

/// 書く関数の step を回して、（答え・呼び出し）を返す。
async fn run_writer(pool: &PgPool, repairer: &Repairer, step: &Value) -> (Value, Value) {
    let fakes = StepFakes::new(step);
    let result = match step["fn"].as_str().unwrap() {
        "store_snapshot" => {
            let day =
                NaiveDate::parse_from_str(step["snapshot_date"].as_str().unwrap(), "%Y-%m-%d")
                    .unwrap();
            let skip = step["skip_if_exists"].as_bool().unwrap();
            match store_snapshot(pool, &fakes, day, skip).await {
                Ok(records) => records_json(&records),
                Err(error) => error_json(&error),
            }
        }
        "repair_metalprice_integrity" => {
            let force = step["force_forecast_refresh"].as_bool().unwrap_or(false);
            let clock = clock_at(step);
            match repairer
                .repair(pool, &fakes, Some(&fakes), &clock, force)
                .await
            {
                Ok(stats) => stats.to_json(),
                Err(error) => error_json(&error),
            }
        }
        other => panic!("知らない書く関数: {other}"),
    };
    (result, fakes.calls())
}

/// 例の文書の step を順に回し、Python と違うところを並べる。
async fn run_steps(pool: &PgPool, cases: &Value, expected: &Value) -> Vec<String> {
    let store = PgPriceStore::new(pool.clone());
    // クールダウンの「前に取り直しを試みた時刻」は、Python と同じく step をまたいで持ち越す（6 時間。基準の env）。
    let cooldown = expected["env"]["METAL_REPAIR_RETRY_COOLDOWN_HOURS"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let repairer = Repairer::new(cooldown);
    let steps = cases["steps"].as_array().unwrap();
    let results = expected["steps"].as_array().unwrap();
    assert_eq!(steps.len(), results.len(), "基準が例の文書と食い違う");
    let mut wrong = Vec::new();
    let mut differ = |name: &str, what: &str, python: &Value, rust: &Value| {
        let (python, rust) = (dumps(python, COMPACT), dumps(rust, COMPACT));
        if python != rust {
            wrong.push(format!(
                "「{name}」の{what}:\n    Python {python}\n    Rust   {rust}"
            ));
        }
    };
    for (step, want) in steps.iter().zip(results) {
        let name = step["name"].as_str().unwrap();
        assert_eq!(want["name"], step["name"], "基準の並びが例の文書と違う");
        if let Some(rows) = step["insert"].as_array() {
            insert_rows(pool, rows).await;
            continue;
        }
        if let Some(sql) = step["sql"].as_str() {
            sqlx::query(AssertSqlSafe(sql.to_string()))
                .execute(pool)
                .await
                .unwrap();
            continue;
        }
        let got = match step["fn"].as_str().unwrap() {
            "load_latest_rows" => latest_json(&store.load_latest_rows().await.unwrap()),
            "load_history" => {
                let days = step["days"].as_i64().unwrap();
                let end = step["end_date"].as_str().unwrap();
                let end = NaiveDate::parse_from_str(end, "%Y-%m-%d").unwrap();
                history_json(&store.load_history(days, end).await.unwrap())
            }
            "load_earliest_snapshot_date" => {
                let earliest = store.load_earliest_snapshot_date().await.unwrap();
                earliest.map_or(Value::Null, |date| Value::String(iso(date)))
            }
            "store_snapshot" | "repair_metalprice_integrity" => {
                let (result, calls) = run_writer(pool, &repairer, step).await;
                differ(name, "呼び出し", &want["calls"], &calls);
                differ(name, "あとの表", &want["table"], &table(pool).await);
                result
            }
            other => panic!("知らない fn: {other}"),
        };
        differ(name, "答え", &want["result"], &got);
    }
    wrong
}

/// 同じ形の表に同じ行を入れて、Python の 5 つの関数と同じ答えを返し、同じ表を残すこと（列の形も Alembic と同じ）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn reads_and_writes_match_python_in_postgres() {
    let cases = read("cases.json");
    let expected = read("expected.json");
    let pool = isolated_pool("store").await;
    let columns = create_table(&pool).await;
    assert_eq!(
        dumps(&columns, COMPACT),
        dumps(&expected["columns"], COMPACT),
        "テストの表の形が、Alembic の移行で作った表と違う（DDL を移行に合わせること）"
    );
    let wrong = run_steps(&pool, &cases, &expected).await;
    assert!(
        wrong.is_empty(),
        "Python と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

async fn run(pool: &PgPool, sql: &'static str) {
    sqlx::query(sql).execute(pool).await.unwrap();
}

/// 表の版の確かめ: 表が無い・空・古い版・知っている版・2 行、を読み分け、知っている版のときだけ定期の仕事を許すこと。
/// 基準（Alembic の移行を head まで流した DB）の版が [`EXPECTED_REVISION`] であることも確かめる。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_schema_check_reads_alembic_version() {
    let expected = read("expected.json");
    assert_eq!(
        expected["alembic_version"],
        json!([EXPECTED_REVISION]),
        "Alembic の head が変わった。Rust の読み方を確かめてから EXPECTED_REVISION を上げること"
    );
    let pool = isolated_pool("schema").await;
    assert_eq!(check_schema(&pool).await.unwrap(), SchemaCheck::Missing);
    assert!(!startup_schema_check(&pool).await);
    run(
        &pool,
        "CREATE TABLE alembic_version (version_num VARCHAR(32) NOT NULL, \
         CONSTRAINT alembic_version_pkc PRIMARY KEY (version_num))",
    )
    .await;
    assert_eq!(
        check_schema(&pool).await.unwrap(),
        SchemaCheck::Other(Vec::new())
    );
    run(
        &pool,
        "INSERT INTO alembic_version (version_num) VALUES ('0004')",
    )
    .await;
    assert_eq!(
        check_schema(&pool).await.unwrap(),
        SchemaCheck::Other(vec!["0004".to_string()])
    );
    assert!(!startup_schema_check(&pool).await);
    run(&pool, "UPDATE alembic_version SET version_num = '0005'").await;
    assert_eq!(check_schema(&pool).await.unwrap(), SchemaCheck::Current);
    assert!(startup_schema_check(&pool).await);
    run(
        &pool,
        "INSERT INTO alembic_version (version_num) VALUES ('0006')",
    )
    .await;
    let both = vec!["0005".to_string(), "0006".to_string()];
    assert_eq!(check_schema(&pool).await.unwrap(), SchemaCheck::Other(both));
    assert!(!startup_schema_check(&pool).await);
}
