//! 購読の表の Postgres の読み書き（`sycs_webapp::push::store_pg`）と、購読の処理の本体（`push::api::subscribe_core`・
//! `unsubscribe_core`）が、本物の Python の `push_subscribe`・`push_unsubscribe` と同じ答えと同じ表になること。
//!
//! 基準は `fixtures/push_store_pg/expected.json`（generate.py が、空の Postgres に本物の `init_db` で Alembic の移行を
//! 流して表を作り、Python の 2 つの関数を本物のセッションで呼んだ前後の表）。ここでは、空のスキーマに同じ形の表
//! （0001 の移行と同じ列。[`DDL`]）を作り、**列の形が Alembic の作ったものと同じことを先に確かめてから**、同じ step を
//! 同じ順に回し、答え（状態と JSON・文）と、そのあとの表（書き換えた行か〔updated_at〕まで）と行の数を比べる。
//! 500 は Python の例外の型を比べない（Rust は拾えなかった例外として 500 にする）。
//!
//! 送り先の確かめは、Python は何もしない偽物、Rust はどの名前も公開アドレスを返す偽物の引き方（どちらも通す）。
//!
//! - 本物の Postgres が要るので `SYCS_TEST_DATABASE_URL` を使う。手元では飛ばし（`#[ignore]`）、CI は Postgres 16 を
//!   立てて `--include-ignored` で必ず回す
//! - テスト同士がぶつからないよう、テストごとに別のスキーマを使う（search_path をそのスキーマだけにする）

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use sycs_core::python_json::{COMPACT, dumps};
use sycs_webapp::errors::Failure;
use sycs_webapp::push::api::{subscribe_core, unsubscribe_core};
use sycs_webapp::push::body::SubscribeBody;
use sycs_webapp::push::endpoint::{ResolveFuture, Resolver};
use sycs_webapp::push::store_pg::PgPushStore;
use sycs_webapp::push::vapid::{DEFAULT_VAPID_SUBJECT, VapidConfig};
use sycs_webapp::push::{Push, PushSettings};

static COUNTER: AtomicU32 = AtomicU32::new(0);

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/push_store_pg");

/// テストの表（`migrations/versions/0001_initial_schema.py` の `push_subscription` と同じ列・制約・索引）。
const DDL: [&str; 2] = [
    "CREATE TABLE push_subscription (id SERIAL NOT NULL, \
     endpoint VARCHAR(1024) NOT NULL, p256dh_key VARCHAR(512) NOT NULL, auth_key VARCHAR(512) NOT NULL, \
     user_agent VARCHAR(512), created_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, \
     updated_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, PRIMARY KEY (id), \
     CONSTRAINT uq_push_subscription_endpoint UNIQUE (endpoint))",
    "CREATE INDEX ix_push_subscription_created_at ON push_subscription (created_at)",
];
/// generate.py の `COLUMNS_SQL` と同じ文（表の形）。
const COLUMNS_SQL: &str = "SELECT column_name::text, data_type::text, \
    character_maximum_length::int, numeric_precision::int, numeric_scale::int, is_nullable::text \
    FROM information_schema.columns \
    WHERE table_schema = current_schema() AND table_name = 'push_subscription' \
    ORDER BY ordinal_position";
/// generate.py の `TABLE_SQL` と同じ文（表の中身。bulk の行は数だけ）。
const TABLE_SQL: &str = "SELECT id::int8, endpoint::text, p256dh_key::text, auth_key::text, \
    user_agent::text, (updated_at <> created_at) AS updated FROM push_subscription \
    WHERE endpoint NOT LIKE 'https://bulk.example/%' ORDER BY id";
/// generate.py の `COUNT_SQL` と同じ文。
const COUNT_SQL: &str = "SELECT count(*)::int8 FROM push_subscription";

/// 表の形の 1 列（名前・型・文字の長さ・数の桁・小数の桁・null を許すか）。
type Column = (
    String,
    String,
    Option<i32>,
    Option<i32>,
    Option<i32>,
    String,
);
/// 表の 1 行（id・endpoint・p256dh_key・auth_key・user_agent・書き換えたか）。
type Row = (i64, String, String, String, Option<String>, bool);

fn read(name: &str) -> Value {
    let path = format!("{DIR}/{name}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{path} が読めません: {e}。CI の「基準」が作ったものを取ってきてコミットすること")
    });
    serde_json::from_str(&text).unwrap()
}

/// どの名前も公開アドレスを返す名前の引き方（送り先の確かめを通すだけ）。
struct AlwaysPublic;

impl Resolver for AlwaysPublic {
    fn getaddrinfo<'a>(&'a self, _host: &'a str) -> ResolveFuture<'a> {
        let address: IpAddr = "142.250.196.106".parse().unwrap();
        Box::pin(async move { Ok(vec![address]) })
    }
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

/// 表の中身と行の数（generate.py の `read_table` と同じ形）。
async fn read_table(pool: &PgPool) -> Value {
    let rows: Vec<Row> = sqlx::query_as(TABLE_SQL).fetch_all(pool).await.unwrap();
    let rows: Vec<Value> = rows
        .into_iter()
        .map(|(id, endpoint, p256dh, auth, agent, updated)| {
            json!([id, endpoint, p256dh, auth, agent, updated])
        })
        .collect();
    let count: i64 = sqlx::query_scalar(COUNT_SQL).fetch_one(pool).await.unwrap();
    json!({"table": rows, "count": count})
}

/// 基準の env から組んだ Push（鍵は有効にしておく。テスト用の文字で、署名には使わない）。
fn push_for(data: &Value, pool: &PgPool) -> Push {
    let env: BTreeMap<String, String> = data["env"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, value)| (key.clone(), value.as_str().unwrap().to_string()))
        .collect();
    let settings = PushSettings::from_lookup(move |key| env.get(key).cloned());
    let vapid = VapidConfig {
        public_key: Some("test-public-key".to_string()),
        private_key: Some("test-private-key".to_string()),
        subject: DEFAULT_VAPID_SUBJECT.to_string(),
    };
    Push::new(
        settings,
        vapid,
        Arc::new(PgPushStore::new(pool.clone())),
        Arc::new(AlwaysPublic),
    )
}

/// step の答えを、generate.py の `call_endpoint` と同じ形に（500 は状態だけ）。
fn answer(result: Result<Value, Failure>) -> Value {
    match result {
        Ok(json) => json!({"status": 200, "json": json}),
        Err(Failure::Http(error)) => json!({"status": error.status, "detail": error.detail}),
        Err(Failure::Crash(_)) => json!({"status": 500}),
        Err(Failure::Validation(errors)) => panic!("検証は step の外で済んでいるはず: {errors:?}"),
    }
}

/// 500 は、Python の例外の型（raises）を除いて比べる。
fn comparable(result: &Value) -> Value {
    if result["status"] == 500 {
        json!({"status": 500})
    } else {
        result.clone()
    }
}

/// 例の step を順に回し、Python と違うところを並べる。
async fn run_steps(pool: &PgPool, data: &Value) -> Vec<String> {
    let push = push_for(data, pool);
    let mut wrong = Vec::new();
    for step in data["steps"].as_array().unwrap() {
        let name = step["name"].as_str().unwrap();
        if let Some(sql) = step["sql"].as_str() {
            sqlx::query(AssertSqlSafe(sql.to_string()))
                .execute(pool)
                .await
                .unwrap();
        } else {
            let result = if let Some(request) = step.get("subscribe") {
                let body = SubscribeBody {
                    endpoint: request["endpoint"].as_str().unwrap().to_string(),
                    p256dh: request["keys"]["p256dh"].as_str().unwrap().to_string(),
                    auth: request["keys"]["auth"].as_str().unwrap().to_string(),
                };
                let agent = step["user_agent"].as_str().map(str::to_string);
                subscribe_core(&push, body, agent).await
            } else {
                let endpoint = step["unsubscribe"]["endpoint"].as_str().unwrap();
                unsubscribe_core(&push, endpoint).await
            };
            let got = answer(result);
            let want = comparable(&step["result"]);
            if dumps(&got, COMPACT) != dumps(&want, COMPACT) {
                wrong.push(format!(
                    "「{name}」の答え:\n    Python {want}\n    Rust   {got}"
                ));
            }
        }
        let table = read_table(pool).await;
        let want = json!({"table": step["table"], "count": step["count"]});
        if dumps(&table, COMPACT) != dumps(&want, COMPACT) {
            wrong.push(format!(
                "「{name}」のあとの表:\n    Python {want}\n    Rust   {table}"
            ));
        }
    }
    wrong
}

/// 同じ形の表に同じ step を当てて、Python の 2 つの関数と同じ答え・同じ表になること（列の形も Alembic と同じ）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn subscriptions_match_python_in_postgres() {
    let cases = read("cases.json");
    let data = read("expected.json");
    let names = |document: &Value| -> Vec<String> {
        document["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|step| step["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        names(&data),
        names(&cases),
        "基準が例の文書（cases.json）と違う。CI の「基準」で作り直したものを取ってくること"
    );
    let pool = isolated_pool("push").await;
    let columns = create_table(&pool).await;
    assert_eq!(
        dumps(&columns, COMPACT),
        dumps(&data["columns"], COMPACT),
        "テストの表の形が、Alembic の移行で作った表と違う（DDL を移行に合わせること）"
    );
    let wrong = run_steps(&pool, &data).await;
    assert!(
        wrong.is_empty(),
        "Python と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
