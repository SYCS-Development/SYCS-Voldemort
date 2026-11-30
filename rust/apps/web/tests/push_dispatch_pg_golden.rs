//! 日次の Web Push の配信と起動時のテスト（`sycs_webapp::webpush::WebPushJobs`）が、本物の Python の
//! `dispatch_top_delta_notification`・`_run_startup_test_jobs` と同じ要求を送り、同じ表を残すこと。
//!
//! 基準は `fixtures/push_dispatch_pg/expected.json`（generate.py が、空の Postgres に本物の `init_db` で表を作り、偽物の
//! Push サービスを立てて、例ごとに Python を回した前後）。ここでは、空のスキーマに同じ形の表（0001 の移行と同じ列。
//! [`DDL`]）を作り、**notification_dispatch の列の形が Alembic の作ったものと同じことを先に確かめてから**、同じ文で
//! 表を空にして値段と購読を入れ、同じ step を同じ順に回し、step ごとに比べる:
//!
//! - 答え（Python が例外を出したか。型は比べない）
//! - 偽物に届いた要求（場所・TTL・Content-Encoding・受け手の鍵〔テスト用〕で戻した本文の文字）。並びも
//! - 0 時の仕事の呼び出し（起動時のテスト。強制の旗 2 つ）
//! - そのあとの notification_dispatch（id・種類・日付・detail）と push_subscription（id・送り先）
//!
//! 鍵はどれもテスト用（RFC 6979・RFC 8291 の例の値）。乱数（salt と使い捨ての鍵）は本物の OS の乱数のまま（本文は
//! 平文に戻して比べる。暗号文のバイトは基準 `webpush` が比べる）。
//!
//! - 本物の Postgres が要るので `SYCS_TEST_DATABASE_URL` を使う。手元では飛ばし（`#[ignore]`）、CI は Postgres 16 を
//!   立てて `--include-ignored` で必ず回す
//! - テスト同士がぶつからないよう、別のスキーマを使う（search_path をそのスキーマだけにする）

mod webpush_support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use sycs_webapp::app::WebApp;
use sycs_webapp::clock::FixedClock;
use sycs_webapp::config::Config;
use sycs_webapp::jobs::{Duties, DutyFuture, JobError};
use sycs_webapp::push::endpoint::SystemResolver;
use sycs_webapp::push::pybase64::urlsafe_b64encode_unpadded;
use sycs_webapp::push::store_pg::PgPushStore;
use sycs_webapp::push::vapid::{DEFAULT_VAPID_SUBJECT, VapidConfig, public_key_b64url};
use sycs_webapp::push::{Push, PushSettings};
use sycs_webapp::shared::SharedCache;
use sycs_webapp::store_pg::PgPriceStore;
use sycs_webapp::webpush::ece;
use sycs_webapp::webpush::{
    OsRandomness, PgDispatchStore, PushSender, StartupTestConfig, WebPushJobs,
};
use webpush_support::{FakePushService, b64url, read, secret_from_b64url, secret_from_hex};

static COUNTER: AtomicU32 = AtomicU32::new(0);

const DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/push_dispatch_pg"
);

/// テストの表（`migrations/versions/0001_initial_schema.py` の 3 つの表と同じ列・制約・索引）。
const DDL: [&str; 6] = [
    "CREATE TABLE metal_price_daily (id SERIAL NOT NULL, \
     metal_key VARCHAR(32) NOT NULL, metal_code VARCHAR(16) NOT NULL, snapshot_date DATE NOT NULL, \
     price_per_gram NUMERIC(18, 4) NOT NULL, delta_from_previous NUMERIC(18, 4), \
     created_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, PRIMARY KEY (id), \
     CONSTRAINT uq_metal_price_daily_key_date UNIQUE (metal_key, snapshot_date))",
    "CREATE TABLE push_subscription (id SERIAL NOT NULL, \
     endpoint VARCHAR(1024) NOT NULL, p256dh_key VARCHAR(512) NOT NULL, auth_key VARCHAR(512) NOT NULL, \
     user_agent VARCHAR(512), created_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, \
     updated_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, PRIMARY KEY (id), \
     CONSTRAINT uq_push_subscription_endpoint UNIQUE (endpoint))",
    "CREATE TABLE notification_dispatch (id SERIAL NOT NULL, \
     notification_type VARCHAR(64) NOT NULL, snapshot_date DATE NOT NULL, detail VARCHAR(255), \
     created_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, PRIMARY KEY (id), \
     CONSTRAINT uq_notification_dispatch_type_date UNIQUE (notification_type, snapshot_date))",
    "CREATE INDEX ix_metal_price_daily_snapshot_date ON metal_price_daily (snapshot_date)",
    "CREATE INDEX ix_push_subscription_created_at ON push_subscription (created_at)",
    "CREATE INDEX ix_notification_dispatch_created_at ON notification_dispatch (created_at)",
];
/// generate.py の `COLUMNS_SQL` と同じ文（notification_dispatch の形）。
const COLUMNS_SQL: &str = "SELECT column_name::text, data_type::text, \
    character_maximum_length::int, numeric_precision::int, numeric_scale::int, is_nullable::text \
    FROM information_schema.columns \
    WHERE table_schema = current_schema() AND table_name = 'notification_dispatch' \
    ORDER BY ordinal_position";
/// generate.py の `DISPATCH_SQL` と同じ文。
const DISPATCH_SQL: &str = "SELECT id::int8, notification_type::text, \
    to_char(snapshot_date, 'YYYY-MM-DD'), detail::text FROM notification_dispatch ORDER BY id";
/// generate.py の `SUBSCRIPTION_SQL` と同じ文。
const SUBSCRIPTION_SQL: &str = "SELECT id::int8, endpoint::text FROM push_subscription ORDER BY id";

/// 表の形の 1 列。
type Column = (
    String,
    String,
    Option<i32>,
    Option<i32>,
    Option<i32>,
    String,
);

/// 0 時の仕事の呼び出しを控える記録係（ほかの仕事は起動時のテストから呼ばれない）。
#[derive(Default)]
struct Recorder {
    calls: Mutex<Vec<(bool, bool)>>,
}

impl Duties for Recorder {
    fn collect_daily_data(&self, snapshot: bool, forecast: bool) -> DutyFuture<'_, ()> {
        self.calls.lock().unwrap().push((snapshot, forecast));
        Box::pin(async {})
    }

    fn collect_weekly_forecast_cache(&self, _force_refresh: bool) -> DutyFuture<'_, ()> {
        panic!("起動時のテストは予測だけを作り直さない")
    }

    fn auto_repair_metalprice_data(&self, _force: bool) -> DutyFuture<'_, ()> {
        panic!("起動時のテストは修復を呼ばない")
    }

    fn dispatch_top_delta_notification(
        &self,
        _enforce: bool,
    ) -> DutyFuture<'_, Result<(), JobError>> {
        panic!("起動時のテストは日次の配信を呼ばない")
    }

    fn run_startup_test_jobs(&self) -> DutyFuture<'_, ()> {
        panic!("起動時のテストは自分を呼ばない")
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

/// 表を作り、notification_dispatch の形（information_schema）を generate.py と同じ形で返す。
async fn create_tables(pool: &PgPool) -> Value {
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

/// 文を順に流す（例の文は、印を置き換えたあとの、このテストと道具が書いたもの）。
async fn execute(pool: &PgPool, statements: &[String]) {
    for statement in statements {
        sqlx::query(AssertSqlSafe(statement.clone()))
            .execute(pool)
            .await
            .unwrap_or_else(|e| panic!("{statement} が流れない: {e}"));
    }
}

/// 2 つの表（generate.py の `read_tables` と同じ形。送り先は $server に戻す）。
async fn read_tables(pool: &PgPool, service: &FakePushService) -> Value {
    let dispatches: Vec<(i64, String, String, Option<String>)> =
        sqlx::query_as(DISPATCH_SQL).fetch_all(pool).await.unwrap();
    let subscriptions: Vec<(i64, String)> = sqlx::query_as(SUBSCRIPTION_SQL)
        .fetch_all(pool)
        .await
        .unwrap();
    let dispatches: Vec<Value> = dispatches
        .into_iter()
        .map(|(id, kind, date, detail)| json!([id, kind, date, detail]))
        .collect();
    let subscriptions: Vec<Value> = subscriptions
        .into_iter()
        .map(|(id, endpoint)| json!([id, endpoint.replace(&service.base, "$server")]))
        .collect();
    json!({"dispatches": dispatches, "subscriptions": subscriptions})
}

/// テスト用の鍵（基準の test_keys）。
struct Keys {
    vapid_raw: String,
    vapid_public: String,
    receiver: p256::SecretKey,
    receiver_public: String,
    auth: String,
}

fn keys(data: &Value) -> Keys {
    let test = &data["test_keys"];
    let text = |key: &str| test[key].as_str().unwrap().to_string();
    let vapid = secret_from_hex(&text("vapid"));
    Keys {
        vapid_raw: urlsafe_b64encode_unpadded(&vapid.to_bytes()),
        vapid_public: public_key_b64url(&vapid),
        receiver: secret_from_b64url(&text("receiver_private")),
        receiver_public: text("receiver_public"),
        auth: text("auth"),
    }
}

/// 文の印（$server・$p256dh・$auth）を、いまの値に置き換える。
fn with_marks(sql: &str, service: &FakePushService, keys: &Keys) -> String {
    sql.replace("$server", &service.base)
        .replace("$p256dh", &keys.receiver_public)
        .replace("$auth", &keys.auth)
}

/// 例の vapid（enabled・disabled・broken）の VapidConfig（generate.py の `vapid_config` と同じ）。
fn vapid_config(spec: &str, keys: &Keys, data: &Value) -> VapidConfig {
    let subject = data["subject"].as_str().unwrap().to_string();
    match spec {
        "disabled" => VapidConfig::disabled(DEFAULT_VAPID_SUBJECT),
        "enabled" => VapidConfig {
            public_key: Some(keys.vapid_public.clone()),
            private_key: Some(keys.vapid_raw.clone()),
            subject,
        },
        "broken" => VapidConfig {
            public_key: Some(keys.vapid_public.clone()),
            private_key: Some("not-a-key".to_string()),
            subject,
        },
        other => panic!("知らない vapid（{other}）"),
    }
}

/// 例の app と配信の一式（設定は例の env、時計は例の now、キャッシュは空〔Valkey は使わない〕）。
fn jobs_for(case: &Value, data: &Value, pool: &PgPool, keys: &Keys) -> (Arc<WebApp>, WebPushJobs) {
    let env: BTreeMap<String, String> = case["env"]
        .as_object()
        .map(|map| {
            map.iter()
                .map(|(key, value)| (key.clone(), value.as_str().unwrap().to_string()))
                .collect()
        })
        .unwrap_or_default();
    let now: DateTime<Utc> = DateTime::parse_from_rfc3339(
        case["now"]
            .as_str()
            .or_else(|| data["now"].as_str())
            .unwrap(),
    )
    .unwrap()
    .with_timezone(&Utc);
    let clock = Arc::new(FixedClock {
        now,
        monotonic: 0.0,
    });
    let settings_env = env.clone();
    let push = Push::new(
        PushSettings::from_lookup(move |key| settings_env.get(key).cloned()),
        vapid_config(case["vapid"].as_str().unwrap_or("enabled"), keys, data),
        Arc::new(PgPushStore::new(pool.clone())),
        Arc::new(SystemResolver),
    );
    let app = WebApp::new(
        Config::from_lookup(|_| None).unwrap(),
        clock.clone(),
        Arc::new(SharedCache::disabled()),
    )
    .with_prices(Arc::new(PgPriceStore::new(pool.clone())))
    .with_push(Arc::new(push));
    let app = Arc::new(app);
    let sender = PushSender::new(clock, Arc::new(OsRandomness)).unwrap();
    let in_container = case["in_container"].as_bool().unwrap_or(false);
    let jobs = WebPushJobs::new(
        Arc::clone(&app),
        Arc::new(PgDispatchStore::new(pool.clone())),
        Arc::new(sender),
        StartupTestConfig::from_lookup(move |key| env.get(key).cloned()),
    )
    .with_container_probe(move || in_container);
    (app, jobs)
}

/// 偽物に届いた要求を、generate.py の `record_request` と同じ形にする（本文は受け手の鍵で戻す）。
fn request_json(received: &webpush_support::Received, keys: &Keys) -> Value {
    let payload = if received.body.is_empty() {
        String::new()
    } else {
        let opened = ece::decrypt(&received.body, &keys.receiver, &b64url(&keys.auth)).unwrap();
        String::from_utf8(opened).unwrap()
    };
    json!({
        "target": received.target,
        "ttl": received.header("ttl"),
        "content_encoding": received.header("content-encoding"),
        "payload": payload,
    })
}

/// 例を 1 つ回し、step ごとに Python と違うところを並べる。
async fn run_case(
    pool: &PgPool,
    data: &Value,
    case: &Value,
    service: &FakePushService,
    keys: &Keys,
) -> Vec<String> {
    let name = case["name"].as_str().unwrap();
    let mut statements: Vec<String> = data["reset"]
        .as_array()
        .unwrap()
        .iter()
        .map(|sql| sql.as_str().unwrap().to_string())
        .collect();
    for sql in case["setup"].as_array().unwrap() {
        statements.push(with_marks(sql.as_str().unwrap(), service, keys));
    }
    execute(pool, &statements).await;
    service.take();
    service.set_replies(&case["replies"]);
    let (app, jobs) = jobs_for(case, data, pool, keys);
    let recorder = Recorder::default();
    let mut wrong = Vec::new();
    for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
        let mut result = Value::Null;
        if let Some(sql) = step["sql"].as_str() {
            execute(pool, &[with_marks(sql, service, keys)]).await;
            app.caches().clear_all().await;
        } else if let Some(dispatch) = step.get("dispatch") {
            let enforce = dispatch["enforce"].as_bool().unwrap_or(false);
            result = match jobs.dispatch(enforce).await {
                Ok(()) => json!({"ok": true}),
                Err(_) => json!({"raised": true}),
            };
        } else {
            jobs.run_startup_tests(&recorder).await;
            result = json!({"ok": true});
        }
        let requests: Vec<Value> = service
            .take()
            .iter()
            .map(|received| request_json(received, keys))
            .collect();
        let calls: Vec<Value> = std::mem::take(&mut *recorder.calls.lock().unwrap())
            .into_iter()
            .map(|(snapshot, forecast)| json!([snapshot, forecast]))
            .collect();
        let tables = read_tables(pool, service).await;
        let want_result = match step.get("result") {
            Some(want) if want.get("raised").is_some() => json!({"raised": true}),
            Some(want) => want.clone(),
            None => Value::Null,
        };
        let got = json!({
            "result": result,
            "requests": requests,
            "calls": calls,
            "dispatches": tables["dispatches"],
            "subscriptions": tables["subscriptions"],
        });
        let want = json!({
            "result": want_result,
            "requests": step["requests"],
            "calls": step["calls"],
            "dispatches": step["dispatches"],
            "subscriptions": step["subscriptions"],
        });
        if got != want {
            wrong.push(format!(
                "「{name}」の {} 番目の step:\n    Python {want}\n    Rust   {got}",
                index + 1
            ));
        }
    }
    wrong
}

/// 同じ形の表に同じ文と step を当てて、Python と同じ要求・同じ表になること（列の形も Alembic と同じ）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn dispatches_match_python_in_postgres() {
    let cases = read(DIR, "cases.json");
    let data = read(DIR, "expected.json");
    let names = |document: &Value| -> Vec<String> {
        document["cases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|case| case["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        names(&data),
        names(&cases),
        "基準が例の文書（cases.json）と違う。CI の「基準」で作り直したものを取ってくること"
    );
    let pool = isolated_pool("dispatch").await;
    let columns = create_tables(&pool).await;
    assert_eq!(
        columns, data["columns"],
        "テストの notification_dispatch の形が、Alembic の移行で作った表と違う（DDL を移行に合わせること）"
    );
    let keys = keys(&data);
    let service = FakePushService::start().await;
    let mut wrong = Vec::new();
    for case in data["cases"].as_array().unwrap() {
        wrong.extend(run_case(&pool, &data, case, &service, &keys).await);
    }
    assert!(
        wrong.is_empty(),
        "Python と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
