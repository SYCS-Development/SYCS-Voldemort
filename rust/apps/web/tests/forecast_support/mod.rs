//! 予測（W3-6）の基準のテストが共有する道具。Python の道具（`fixtures/forecast_harness.py`）と同じ決めごと:
//!
//! - 値の書き方（`$float`・`$int`・`$ref`/`with`。長い文字は `$repeat`）。基準と Rust の答えは、Python の
//!   `json.dumps` と同じ書き方の文字（鍵の並びまで）で比べる
//! - 空のスキーマに、Alembic の移行と同じ形の表（列・制約・索引。[`DDL`]）。形が同じことを基準の `columns`・`indexes`
//!   と比べてから使う（`ORDER BY` の無い読み方の並びを Python と同じにするため、索引まで揃える）
//! - 表の中身は、Python と同じ文（`json_build_array` で 1 行を 1 つの JSON の並びにする）で読む
//! - 偽の為替・ニュース・Groq（[`FakeRemote`]。1 つの HTTP の受け口がパスで兼ねる。控えは役の順）
#![allow(dead_code)]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use indexmap::IndexMap;
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use sycs_core::python_json::{COMPACT, dumps};
use sycs_core::python_repr::repr_float;
use sycs_webapp::forecast::pyjson::{self, PyJson};
use sycs_webapp::forecast::signals::{NEWS_QUERY_BY_METAL, SignalsConfig};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// 基準の置き場の 1 つのファイルを読む。
pub fn read(fixture: &str, name: &str) -> Value {
    let path = format!(
        "{}/tests/fixtures/{fixture}/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{path} が読めません: {e}。CI の「基準」が作ったものを取ってきてコミットすること")
    });
    serde_json::from_str(&text).unwrap()
}

/// Python の値を基準の書き方にする（`forecast_harness.enc`）。
pub fn enc(value: &PyJson) -> Value {
    match value {
        PyJson::None => Value::Null,
        PyJson::Bool(flag) => Value::Bool(*flag),
        PyJson::Int(number) => Value::from(*number),
        PyJson::BigInt(text) => json!({"$int": text}),
        PyJson::Float(number) => json!({"$float": repr_float(*number)}),
        PyJson::Str(text) => Value::String(text.clone()),
        PyJson::List(items) => Value::Array(items.iter().map(enc).collect()),
        PyJson::Dict(pairs) => Value::Object(
            pairs
                .iter()
                .map(|(key, item)| (key.clone(), enc(item)))
                .collect(),
        ),
    }
}

/// 例の JSON を Python の値にする（`forecast_harness.dec`）。
pub fn dec(value: &Value, library: &Value) -> PyJson {
    match value {
        Value::Array(items) => PyJson::List(items.iter().map(|item| dec(item, library)).collect()),
        Value::Object(map) => {
            if map.len() == 1
                && let Some(Value::String(text)) = map.get("$float")
            {
                return PyJson::Float(text.parse().unwrap());
            }
            if map.len() == 1
                && let Some(Value::String(text)) = map.get("$int")
            {
                return PyJson::int_from_text(text);
            }
            if let Some(Value::String(name)) = map.get("$ref")
                && map.keys().all(|key| key == "$ref" || key == "with")
            {
                let mut base = dec(&library[name.as_str()], library);
                if let Some(with) = map.get("with")
                    && let PyJson::Dict(pairs) = dec(with, library)
                {
                    for (key, item) in pairs {
                        base.set(&key, item);
                    }
                }
                return base;
            }
            PyJson::Dict(
                map.iter()
                    .map(|(key, item)| (key.clone(), dec(item, library)))
                    .collect(),
            )
        }
        other => pyjson::from_value(other),
    }
}

/// 例の文字（`{"$repeat": [頭, 繰り返す文字, 回数, 尻]}` なら組み立てる）。
pub fn text_of(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        Value::Object(map) => {
            let parts = map["$repeat"].as_array().unwrap();
            let count = usize::try_from(parts[2].as_u64().unwrap()).unwrap();
            Some(format!(
                "{}{}{}",
                parts[0].as_str().unwrap(),
                parts[1].as_str().unwrap().repeat(count),
                parts[3].as_str().unwrap()
            ))
        }
        other => panic!("文字として読めない例: {other}"),
    }
}

/// 例外の書き方（`forecast_harness.error_record`）。
pub fn error_json(kind: &str, message: &str) -> Value {
    json!({"error": {"type": kind, "message": message}})
}

/// 違うところを控える係（Python の `json.dumps` と同じ書き方の文字で比べる）。
#[derive(Default)]
pub struct Differ {
    /// 違うところ。
    pub wrong: Vec<String>,
}

impl Differ {
    /// 2 つの値を比べ、違えば控える。
    pub fn check(&mut self, label: &str, python: &Value, rust: &Value) {
        let (python, rust) = (dumps(python, COMPACT), dumps(rust, COMPACT));
        if python != rust {
            self.wrong
                .push(format!("{label}:\n    Python {python}\n    Rust   {rust}"));
        }
    }

    /// 2 つの値を、辞書の鍵の並びに頼らずに比べる（groq SDK と Rust で本文の鍵の並びが違いうるもの）。
    pub fn check_unordered(&mut self, label: &str, python: &Value, rust: &Value) {
        if python != rust {
            self.wrong.push(format!(
                "{label}（鍵の並びは見ない）:\n    Python {}\n    Rust   {}",
                dumps(python, COMPACT),
                dumps(rust, COMPACT)
            ));
        }
    }

    /// 違うところが無ければ通す。
    pub fn finish(self) {
        assert!(
            self.wrong.is_empty(),
            "Python と違う（{} 件）:\n{}",
            self.wrong.len(),
            self.wrong.join("\n")
        );
    }
}

/// 例の settings（`forecast_signals` のモジュールの定数の名前）を、材料の設定に当てる。
pub fn apply_settings(config: &mut SignalsConfig, settings: &Value) {
    let Some(settings) = settings.as_object() else {
        return;
    };
    for (name, value) in settings {
        match name.as_str() {
            "FORECAST_LLM_ENABLED" => config.llm_enabled = value.as_bool().unwrap(),
            "FORECAST_LLM_MODEL" => config.llm_model = value.as_str().unwrap().to_string(),
            "FORECAST_LLM_TIMEOUT_SECONDS" => config.llm_timeout_seconds = value.as_i64().unwrap(),
            "FORECAST_SUMMARY_ENABLED" => config.summary_enabled = value.as_bool().unwrap(),
            "FORECAST_SUMMARY_TIMEOUT_SECONDS" => {
                config.summary_timeout_seconds = value.as_i64().unwrap();
            }
            "FORECAST_LLM_MAX_COMPLETION_TOKENS" => {
                config.llm_max_completion_tokens = value.as_i64().unwrap();
            }
            "FORECAST_SUMMARY_MAX_COMPLETION_TOKENS" => {
                config.summary_max_completion_tokens = value.as_i64().unwrap();
            }
            "FORECAST_LLM_REASONING_EFFORT" => {
                config.reasoning_effort = value.as_str().unwrap().to_string();
            }
            other => panic!("知らない settings: {other}"),
        }
    }
}

/// テストの表（`migrations/versions/` の 0001・0003・0004・0005 を流したあとと同じ列・制約・索引。足した列は後ろ）。
pub const DDL: [&str; 11] = [
    "CREATE TABLE metal_price_daily (id SERIAL NOT NULL, metal_key VARCHAR(32) NOT NULL, \
     metal_code VARCHAR(16) NOT NULL, snapshot_date DATE NOT NULL, price_per_gram NUMERIC(18, 4) NOT NULL, \
     delta_from_previous NUMERIC(18, 4), created_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, \
     PRIMARY KEY (id), CONSTRAINT uq_metal_price_daily_key_date UNIQUE (metal_key, snapshot_date))",
    "CREATE INDEX ix_metal_price_daily_snapshot_date ON metal_price_daily (snapshot_date)",
    "CREATE INDEX ix_metal_price_daily_metal_key_date ON metal_price_daily (metal_key, snapshot_date)",
    "CREATE TABLE weekly_forecast_meta (id SERIAL NOT NULL, as_of_date DATE NOT NULL, \
     generated_at TIMESTAMP WITH TIME ZONE NOT NULL, horizon_days INTEGER NOT NULL, \
     model_name VARCHAR(64) NOT NULL, model_description VARCHAR(255) NOT NULL, \
     usd_jpy_available BOOLEAN NOT NULL, usd_jpy_source VARCHAR(64) NOT NULL, usd_jpy_latest NUMERIC(18, 6), \
     usd_jpy_weekly_change_pct NUMERIC(18, 6), news_available BOOLEAN NOT NULL, news_source VARCHAR(64) NOT NULL, \
     news_sentiment_json TEXT NOT NULL, news_article_counts_json TEXT NOT NULL, news_headlines_json TEXT NOT NULL, \
     created_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, \
     updated_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, PRIMARY KEY (id))",
    "CREATE INDEX ix_weekly_forecast_meta_as_of_date ON weekly_forecast_meta (as_of_date)",
    "CREATE TABLE weekly_forecast_daily (id SERIAL NOT NULL, metal_key VARCHAR(32) NOT NULL, \
     as_of_date DATE NOT NULL, forecast_date DATE NOT NULL, start_price_per_gram NUMERIC(18, 4) NOT NULL, \
     projected_price_per_gram NUMERIC(18, 4) NOT NULL, price_per_gram NUMERIC(18, 4) NOT NULL, \
     delta_from_previous NUMERIC(18, 4), projected_change_pct_7d NUMERIC(12, 6) NOT NULL, \
     confidence NUMERIC(12, 6) NOT NULL, implied_daily_return_pct NUMERIC(12, 6) NOT NULL, \
     drivers_json TEXT NOT NULL, created_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, \
     updated_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, lower_price_per_gram NUMERIC(18, 4), \
     upper_price_per_gram NUMERIC(18, 4), PRIMARY KEY (id), \
     CONSTRAINT uq_weekly_forecast_daily_key_date UNIQUE (metal_key, forecast_date))",
    "CREATE INDEX ix_weekly_forecast_daily_as_of_date ON weekly_forecast_daily (as_of_date)",
    "CREATE INDEX ix_weekly_forecast_daily_forecast_date ON weekly_forecast_daily (forecast_date)",
    "CREATE TABLE forecast_accuracy_log (id SERIAL NOT NULL, metal_key VARCHAR(32) NOT NULL, \
     as_of_date DATE NOT NULL, forecast_date DATE NOT NULL, horizon_offset_days INTEGER NOT NULL, \
     predicted_price_per_gram NUMERIC(18, 4) NOT NULL, model_variant VARCHAR(32) NOT NULL, \
     actual_price_per_gram NUMERIC(18, 4), error_pct NUMERIC(12, 6), \
     created_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, \
     updated_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, lower_price_per_gram NUMERIC(18, 4), \
     upper_price_per_gram NUMERIC(18, 4), within_interval BOOLEAN, baseline_price_per_gram NUMERIC(18, 4), \
     tilt_pct_per_day NUMERIC(12, 6), baseline_error_pct NUMERIC(12, 6), PRIMARY KEY (id), \
     CONSTRAINT uq_forecast_accuracy_key_asof_date UNIQUE (metal_key, as_of_date, forecast_date))",
    "CREATE INDEX ix_forecast_accuracy_forecast_date ON forecast_accuracy_log (forecast_date)",
    "CREATE INDEX ix_forecast_accuracy_metal_forecast_date ON forecast_accuracy_log (metal_key, forecast_date)",
];

/// 表の形（`forecast_harness.COLUMNS_SQL` と同じ文）。
const COLUMNS_SQL: &str = "SELECT table_name::text, column_name::text, data_type::text, \
    character_maximum_length::int, numeric_precision::int, numeric_scale::int, is_nullable::text \
    FROM information_schema.columns WHERE table_schema = current_schema() AND table_name IN \
    ('metal_price_daily', 'weekly_forecast_meta', 'weekly_forecast_daily', 'forecast_accuracy_log') \
    ORDER BY table_name, ordinal_position";
/// 索引（`forecast_harness.INDEXES_SQL` と同じ文）。
const INDEXES_SQL: &str = "SELECT tablename::text, indexname::text, \
    replace(indexdef, schemaname || '.', '')::text FROM pg_indexes \
    WHERE schemaname = current_schema() AND tablename IN \
    ('metal_price_daily', 'weekly_forecast_meta', 'weekly_forecast_daily', 'forecast_accuracy_log') \
    ORDER BY tablename, indexname";
/// 例ごとに表を空にする（`forecast_harness.TRUNCATE_SQL`）。
pub const TRUNCATE_SQL: &str = "TRUNCATE metal_price_daily, weekly_forecast_meta, weekly_forecast_daily, \
    forecast_accuracy_log RESTART IDENTITY";
/// 書いたあとの表（`forecast_harness.TABLE_SQL` と同じ文）。
const TABLE_SQL: [(&str, &str); 3] = [
    (
        "weekly_forecast_meta",
        "SELECT json_build_array(id, to_char(as_of_date, 'YYYY-MM-DD'), \
         to_char(generated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US'), horizon_days, model_name, \
         model_description, usd_jpy_available, usd_jpy_source, usd_jpy_latest::text, \
         usd_jpy_weekly_change_pct::text, news_available, news_source, news_sentiment_json, \
         news_article_counts_json, news_headlines_json)::text FROM weekly_forecast_meta ORDER BY id",
    ),
    (
        "weekly_forecast_daily",
        "SELECT json_build_array(id, metal_key, to_char(as_of_date, 'YYYY-MM-DD'), \
         to_char(forecast_date, 'YYYY-MM-DD'), start_price_per_gram::text, projected_price_per_gram::text, \
         price_per_gram::text, delta_from_previous::text, projected_change_pct_7d::text, confidence::text, \
         implied_daily_return_pct::text, lower_price_per_gram::text, upper_price_per_gram::text, \
         drivers_json)::text FROM weekly_forecast_daily ORDER BY id",
    ),
    (
        "forecast_accuracy_log",
        "SELECT json_build_array(id, metal_key, to_char(as_of_date, 'YYYY-MM-DD'), \
         to_char(forecast_date, 'YYYY-MM-DD'), horizon_offset_days, predicted_price_per_gram::text, \
         model_variant, actual_price_per_gram::text, error_pct::text, lower_price_per_gram::text, \
         upper_price_per_gram::text, within_interval, baseline_price_per_gram::text, tilt_pct_per_day::text, \
         baseline_error_pct::text)::text FROM forecast_accuracy_log ORDER BY id",
    ),
];

/// 表の形の 1 列（表・列・型・文字の長さ・数の桁・小数の桁・null を許すか）。
type Column = (
    String,
    String,
    String,
    Option<i32>,
    Option<i32>,
    Option<i32>,
    String,
);

/// テスト 1 本ぶんの、空のスキーマにつないだ接続の束（`store_pg_golden` と同じ作り）。
pub async fn isolated_pool(name: &str) -> PgPool {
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

/// 表を作り、形（列と索引）を基準と同じ書き方で返す。
pub async fn create_tables(pool: &PgPool) -> (Value, Value) {
    for ddl in DDL {
        sqlx::query(ddl).execute(pool).await.unwrap();
    }
    let columns: Vec<Column> = sqlx::query_as(COLUMNS_SQL).fetch_all(pool).await.unwrap();
    let columns = columns
        .into_iter()
        .map(|(table, name, kind, length, precision, scale, nullable)| {
            json!([table, name, kind, length, precision, scale, nullable])
        })
        .collect();
    let indexes: Vec<(String, String, String)> =
        sqlx::query_as(INDEXES_SQL).fetch_all(pool).await.unwrap();
    let indexes = indexes
        .into_iter()
        .map(|(table, name, definition)| json!([table, name, definition]))
        .collect();
    (Value::Array(columns), Value::Array(indexes))
}

/// 表の形が Alembic の移行で作ったもの（基準）と同じこと。
pub async fn assert_same_tables(pool: &PgPool, expected: &Value) {
    let (columns, indexes) = create_tables(pool).await;
    assert_eq!(
        dumps(&columns, COMPACT),
        dumps(&expected["columns"], COMPACT),
        "テストの表の列が、Alembic の移行で作った表と違う（DDL を移行に合わせること）"
    );
    assert_eq!(
        dumps(&indexes, COMPACT),
        dumps(&expected["indexes"], COMPACT),
        "テストの表の索引が、Alembic の移行で作った表と違う（DDL を移行に合わせること）"
    );
}

/// 文を順に流す（例の seed・sql）。
pub async fn run_sql(pool: &PgPool, statements: &[Value]) {
    let mut tx = pool.begin().await.unwrap();
    for statement in statements {
        let sql = statement.as_str().unwrap().to_string();
        sqlx::query(AssertSqlSafe(sql))
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
}

/// 予測の 3 つの表の中身（`forecast_harness.read_tables` と同じ形）。
pub async fn tables(pool: &PgPool) -> Value {
    let mut out = serde_json::Map::new();
    for (name, sql) in TABLE_SQL {
        let rows: Vec<String> = sqlx::query_scalar(sql).fetch_all(pool).await.unwrap();
        let rows = rows
            .iter()
            .map(|row| serde_json::from_str::<Value>(row).unwrap())
            .collect();
        out.insert(name.to_string(), Value::Array(rows));
    }
    Value::Object(out)
}

/// 偽の受け口が持つもの（例の script と、届いた要求の控え）。
#[derive(Default)]
struct Shared {
    script: Mutex<Value>,
    records: Mutex<Vec<Value>>,
}

/// 偽の為替・ニュース・Groq（`forecast_harness.FakeRemote` と同じ答え方）。
pub struct FakeRemote {
    /// 行き先の頭（`http://127.0.0.1:口`）。
    pub base: String,
    shared: Arc<Shared>,
}

impl FakeRemote {
    /// 127.0.0.1 の空いた口で待ち受ける。
    pub async fn start() -> Self {
        let shared = Arc::new(Shared::default());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let router = axum::Router::new()
            .fallback(handle)
            .with_state(Arc::clone(&shared));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self {
            base: format!("http://{addr}"),
            shared,
        }
    }

    /// 例の script（fx・news・groq）を入れ、控えを空にする。
    pub fn script(&self, script: Value) {
        *self
            .shared
            .script
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = script;
        self.shared
            .records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// 控えを役の順に（同じ役の中は届いた順のまま。安定な並べ替え）。
    pub fn sorted_records(&self) -> Vec<Value> {
        let mut records = std::mem::take(
            &mut *self
                .shared
                .records
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        records.sort_by(|a, b| a["role"].as_str().cmp(&b["role"].as_str()));
        records
    }

    /// 為替の API の場所。
    pub fn fx_base(&self) -> String {
        format!("{}/frankfurter/v1", self.base)
    }

    /// ニュースの RSS の場所の型（`{query}` に検索語）。
    pub fn news_template(&self) -> String {
        format!(
            "{}/news/rss/search?q={{query}}&hl=en-US&gl=US&ceid=US:en",
            self.base
        )
    }

    /// Groq の場所（`GROQ_BASE_URL`）。
    pub fn groq_base(&self) -> String {
        format!("{}/groq", self.base)
    }
}

/// `application/x-www-form-urlencoded` の値を戻す（`+` は空白、`%XX` はバイト）。
fn form_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 要求の役（`forecast_harness.FakeRemote.role`）。
fn role_of(target: &str, body: Option<&Value>) -> String {
    if target.starts_with("/frankfurter/") {
        return "fx".into();
    }
    if target.starts_with("/news/") {
        let query = target.split_once('?').map_or("", |(_, query)| query);
        let q = query
            .split('&')
            .filter_map(|pair| pair.strip_prefix("q="))
            .next_back()
            .map(form_decode);
        for (metal, text) in NEWS_QUERY_BY_METAL {
            if q.as_deref() == Some(text) {
                return format!("news:{metal}");
            }
        }
        return "news:?".into();
    }
    if target.starts_with("/groq/") {
        let system = body
            .and_then(|body| body.get("messages"))
            .and_then(|messages| messages.get(0))
            .and_then(|first| first.get("content"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if system.starts_with("You are a conservative financial signal analyst") {
            return "groq:signal".into();
        }
        if system.starts_with("You are a friendly Japanese financial writer") {
            return "groq:summary".into();
        }
        return "groq:other".into();
    }
    "other".into()
}

/// 答えを作る。
fn reply(status: u64, content_type: &str, body: Vec<u8>) -> Response {
    let status = StatusCode::from_u16(u16::try_from(status).unwrap()).unwrap();
    let mut response = (status, body).into_response();
    response
        .headers_mut()
        .insert("content-type", HeaderValue::from_str(content_type).unwrap());
    response
}

/// 役に当てる例の答え（`forecast_harness.FakeRemote.spec_for` と `handle`）。
fn answer(script: &Value, role: &str, body: Option<&Value>) -> Response {
    let spec = if role == "fx" {
        script.get("fx")
    } else if let Some(metal) = role.strip_prefix("news:") {
        script.get("news").and_then(|news| news.get(metal))
    } else if let Some(kind) = role.strip_prefix("groq:") {
        let groq = script.get("groq");
        let refuse = groq
            .and_then(|groq| groq.get("reject_json_mode"))
            .is_some_and(|flag| flag.as_bool() == Some(true));
        if refuse && body.is_some_and(|body| body.get("response_format").is_some()) {
            let refusal = json!({"error": {"message": "response_format is not supported", "type": "invalid_request_error"}});
            return reply(400, "application/json", refusal.to_string().into_bytes());
        }
        groq.and_then(|groq| groq.get(kind))
    } else {
        None
    };
    let Some(spec) = spec.filter(|spec| !spec.is_null()) else {
        return reply(404, "text/plain", b"not scripted".to_vec());
    };
    if let Some(content) = spec.get("content") {
        let model = body
            .and_then(|body| body.get("model"))
            .cloned()
            .unwrap_or(Value::Null);
        let finish = spec
            .get("finish_reason")
            .cloned()
            .unwrap_or_else(|| json!("stop"));
        let completion = json!({
            "id": "chatcmpl-fixture",
            "object": "chat.completion",
            "created": 1_764_432_000,
            "model": model,
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": content},
                "finish_reason": finish,
                "logprobs": null,
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
        });
        return reply(200, "application/json", completion.to_string().into_bytes());
    }
    let status = spec.get("status").and_then(Value::as_u64).unwrap_or(200);
    let content_type = spec
        .get("content_type")
        .and_then(Value::as_str)
        .unwrap_or("application/octet-stream");
    let body = spec["body"].as_str().unwrap().as_bytes().to_vec();
    reply(status, content_type, body)
}

/// 偽の受け口の係（控えてから答える）。
async fn handle(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let raw = axum::body::to_bytes(body, 1 << 24)
        .await
        .unwrap_or_default();
    let target = parts.uri.path_and_query().map_or_else(
        || parts.uri.path().to_string(),
        |pq| pq.as_str().to_string(),
    );
    let is_groq = target.starts_with("/groq/");
    let json_body: Option<Value> = if is_groq && !raw.is_empty() {
        serde_json::from_slice(&raw).ok()
    } else {
        None
    };
    let header = |name: &str| {
        parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    let role = role_of(&target, json_body.as_ref());
    let record = json!({
        "role": role,
        "method": parts.method.as_str(),
        "target": target,
        "user_agent": if is_groq { None } else { header("user-agent") },
        "authorization": if is_groq { header("authorization") } else { None },
        "content_type": if is_groq { header("content-type") } else { None },
        "json": json_body,
    });
    shared
        .records
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(record);
    let script = shared
        .script
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    answer(&script, &role, json_body.as_ref())
}

/// 金属 → 小数の辞書（例の値。`float(値)`）。
pub fn float_map(value: Option<&PyJson>) -> IndexMap<String, f64> {
    value
        .and_then(PyJson::as_dict)
        .unwrap_or(&[])
        .iter()
        .map(|(key, item)| (key.clone(), pyjson::py_float(item).unwrap().unwrap()))
        .collect()
}
