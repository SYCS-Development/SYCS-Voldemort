//! 設定の 2 つの表を作る口（`sycs_core::settings::ensure_tables`。`SettingsCache::start_with` の始めに呼ぶ）が、本物の
//! Python（`services/settings_pg.py`）と同じ表を作り、空の表から始めたときに同じ行・同じ読み書きになり、表のある DB
//! には何も書かないこと。
//!
//! 基準は `fixtures/settings_schema/expected.json`（generate.py が、空の Postgres に本物の `settings_store` の置き場を
//! 立て〔表を作る → settings.json が無いので空から始める → 読む〕、例の queries・rows を流し、例の write を本物の
//! `update_guild_settings` で書いた前後）。ここでは、Bot と同じ順（作る → 読む → 書く → 読み直す）を Rust で回し、
//! 同じ文で読んで比べる。どの列も文字（か null）で読む。
//!
//! - 版の行の取り込み元の文（`imported_from`）は比べない（Python は settings.json のパス、Rust は読まなかったという文。
//!   どちらも入っていることは比べる）
//! - 表も版の行もある DB（いまの本番）: 何も書かない（カタログの行も表の行も、書いたトランザクション〔xmin〕まで
//!   同じ）。排他も取らない
//! - 表はあるが版の行が無い DB: 空から始めた行を入れる（Python と同じ行）
//! - 排他を持ったまま止まった相手がいても、待つのは上限まで（何も作らない）。2 つ同時でも、空から始めるのは 1 回
//!
//! 本物の Postgres が要るので `#[ignore]`（CI は Postgres 16 を立てて `--include-ignored` で必ず回す）。テストごとに
//! 別のスキーマを使う。排他の鍵（`LOCK_KEY`）はデータベースに 1 つなので、鍵を持つテストは短く持つ（書き込みの待ちが
//! 既定の 10 秒のほかのテストは、重なっても待てる）。

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool, Row};
use sycs_core::python_json::{COMPACT, dumps};
use sycs_core::settings::{self, CacheOptions, EMPTY_START_LABEL, LOCK_KEY, SettingsCache};

static COUNTER: AtomicU32 = AtomicU32::new(0);

const DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/settings_schema"
);

/// このスキーマの接続（接続の名前がスキーマの名前）のうち、設定の排他の鍵（`$2`）を待っているものの数。
const WAITERS_SQL: &str = "SELECT count(*) FROM pg_catalog.pg_locks l \
    JOIN pg_catalog.pg_stat_activity a ON a.pid = l.pid \
    WHERE l.locktype = 'advisory' AND NOT l.granted AND l.objsubid = 1 \
    AND ((l.classid::bigint << 32) | l.objid::bigint) = $2 AND a.application_name = $1";

/// カタログに残る印（このスキーマの表・索引・シーケンス・列・制約の行と、その行を書いたトランザクション〔xmin〕）。
const CATALOG_SQL: &str = "SELECT 'class', c.relname::text, c.oid::text, c.xmin::text \
    FROM pg_catalog.pg_class c WHERE c.relnamespace = current_schema()::regnamespace \
    UNION ALL SELECT 'attribute', c.relname::text || '.' || a.attname::text, a.attnum::text, a.xmin::text \
    FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
    WHERE c.relnamespace = current_schema()::regnamespace AND a.attnum > 0 \
    UNION ALL SELECT 'constraint', con.conname::text, con.oid::text, con.xmin::text \
    FROM pg_catalog.pg_constraint con WHERE con.connamespace = current_schema()::regnamespace \
    ORDER BY 1, 2";

/// 表の行の中身と、それを書いたトランザクション（版の行のあとにギルドの行）。
const ROWS_SQL: &str = "SELECT 'state', id::text, version::text, root::text, imported_from, xmin::text \
    FROM bot_settings_state \
    UNION ALL SELECT 'guild', guild_key, data::text, NULL, NULL, xmin::text FROM bot_settings_guild \
    ORDER BY 1 DESC, 2";

/// このスキーマにある表・索引・シーケンスの名前。
const RELATIONS_SQL: &str = "SELECT c.relname::text FROM pg_catalog.pg_class c \
    WHERE c.relnamespace = current_schema()::regnamespace ORDER BY c.relname";

fn url() -> String {
    std::env::var("SYCS_TEST_DATABASE_URL")
        .expect("SYCS_TEST_DATABASE_URL が無い（CI では必須。手元では Postgres を立てて渡す）")
}

fn read(name: &str) -> Value {
    let path = format!("{DIR}/{name}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{path} が読めません: {e}。基準はリポジトリに固定してある（作り直す道具は無い。docs/CI.ja.md の 3.）"
        )
    });
    serde_json::from_str(&text).unwrap()
}

/// 空のスキーマを作り、その名前を返す（テストごとに別の名前）。
async fn fresh_schema(name: &str) -> String {
    let schema = format!(
        "t_settings_schema_{}_{}_{}",
        name,
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    );
    let admin = PgPool::connect(&url())
        .await
        .expect("Postgres につながらない");
    // スキーマ名はこのテストが英数字だけで作ったもの（外から来た文字列は入らない）。
    sqlx::query(AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    schema
}

/// そのスキーマだけを見る接続の束（接続の名前もスキーマの名前にする。鍵を待つ接続を見分けるため）。
async fn schema_pool(schema: &str) -> PgPool {
    let options: PgConnectOptions = url()
        .parse::<PgConnectOptions>()
        .unwrap()
        .options([("search_path", schema)])
        .application_name(schema);
    PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .unwrap()
}

/// LISTEN を張らない動かし方（ほかのテストの通知で読み直さない）。書き込みの待ちは既定（10 秒）。
fn quiet() -> CacheOptions {
    CacheOptions {
        listen: false,
        ..CacheOptions::new(Duration::from_secs(3600))
    }
}

/// 文を流し、どの列も文字（か null）として読んだ行の並び（基準と同じ書き方）。
async fn text_rows(pool: &PgPool, sql: &str) -> Value {
    let rows = sqlx::query(AssertSqlSafe(sql.to_string()))
        .fetch_all(pool)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    let rows = rows
        .iter()
        .map(|row| {
            let cells = (0..row.len()).map(|i| {
                row.try_get::<Option<String>, _>(i)
                    .unwrap_or_else(|e| panic!("{sql} の {i} 列目: {e}"))
                    .map_or(Value::Null, Value::String)
            });
            Value::Array(cells.collect())
        })
        .collect();
    Value::Array(rows)
}

/// DB の印（カタログの行と、表の行。どれも、書いたトランザクションまで）。
async fn fingerprint(pool: &PgPool) -> Value {
    let catalog = text_rows(pool, CATALOG_SQL).await;
    let rows = text_rows(pool, ROWS_SQL).await;
    json!({"catalog": catalog, "rows": rows})
}

/// 例の文書の文（`rows` の `state`・`guilds`）を流し、基準の書き方で返す。
async fn named_rows(pool: &PgPool, document: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for (name, sql) in document["rows"].as_object().unwrap() {
        out.insert(name.clone(), text_rows(pool, sql.as_str().unwrap()).await);
    }
    Value::Object(out)
}

/// 別の接続で、設定の排他の鍵をセッションの間持つ（Python の書き込みが止まったのに見立てる）。
async fn hold() -> PgConnection {
    let mut holder = PgConnection::connect(&url()).await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(LOCK_KEY)
        .execute(&mut holder)
        .await
        .unwrap();
    holder
}

/// 持っていた鍵を外して、接続を閉じる。
async fn release(mut holder: PgConnection) {
    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(LOCK_KEY)
        .execute(&mut holder)
        .await
        .unwrap();
    holder.close().await.unwrap();
}

/// 表を作り（本番と同じ文）、版の行とギルドの行を入れる（Python が作って使ってきた本番に見立てる）。
async fn seeded(pool: &PgPool) {
    for ddl in settings::DDL {
        sqlx::query(*ddl).execute(pool).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO bot_settings_state (id, version, root, imported_from, imported_at) \
         VALUES (1, 7, '{\"schema\": \"v1\"}', '/app/data/settings.json', '2026-11-28T00:00:00Z')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO bot_settings_guild (guild_key, data) VALUES ('111', '{\"n\": 1}')")
        .execute(pool)
        .await
        .unwrap();
}

/// 空の DB で、Bot と同じ順（作る → 読む → 書く → 読み直す）を回すと、Python と同じ表・同じ最初の行・同じ書いたあと
/// の行になること。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn an_empty_database_starts_like_python() {
    let cases = read("cases.json");
    let expected = read("expected.json");
    for key in ["queries", "rows", "write"] {
        assert_eq!(
            expected[key], cases[key],
            "基準が例の文書と違う（{key}）。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
        );
    }
    let pool = schema_pool(&fresh_schema("start").await).await;
    let cache = SettingsCache::start_with(pool.clone(), quiet())
        .await
        .unwrap();

    let mut wrong = Vec::new();
    let mut differ = |what: &str, python: &Value, rust: &Value| {
        if python != rust {
            wrong.push(format!(
                "{what}:\n    Python {}\n    Rust   {}",
                dumps(python, COMPACT),
                dumps(rust, COMPACT)
            ));
        }
    };
    for (name, sql) in expected["queries"].as_object().unwrap() {
        let rust = text_rows(&pool, sql.as_str().unwrap()).await;
        differ(
            &format!("表の形の {name}"),
            &expected["shape"][name.as_str()],
            &rust,
        );
    }
    differ(
        "空から始めた行",
        &expected["started"],
        &named_rows(&pool, &cases).await,
    );
    let first = cache.snapshot();
    let first = json!({"version": first.version, "root": first.root, "guilds": first.guilds});
    differ("最初に読んだ設定", &expected["started_snapshot"], &first);

    // Python の update_guild_settings と同じ書き方（無ければ空から作り、updates の鍵を上書きでまぜる）。
    let guild_id = cases["write"]["guild_id"].as_str().unwrap().to_string();
    let updates = cases["write"]["updates"].as_object().unwrap().clone();
    cache
        .transact(move |data| {
            let guild = data.guilds.entry(guild_id).or_insert_with(|| json!({}));
            if !guild.is_object() {
                *guild = json!({});
            }
            if let Some(guild) = guild.as_object_mut() {
                guild.extend(updates);
            }
        })
        .await
        .unwrap();
    differ(
        "書いたあとの行",
        &expected["written"],
        &named_rows(&pool, &cases).await,
    );
    differ(
        "書いたあとの版",
        &expected["written_version"],
        &json!(cache.version()),
    );
    assert!(
        wrong.is_empty(),
        "Python と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );

    // 読み直す（表から。手元と同じ中身）。
    let reread = settings::load(&pool).await.unwrap();
    assert_eq!(reread, *cache.snapshot());
    // 取り込み元の記録は、どちらも入っている（文は違う。Rust は settings.json を読まない）。
    let label: Option<String> =
        sqlx::query_scalar("SELECT imported_from FROM bot_settings_state WHERE id = 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(label.as_deref(), Some(EMPTY_START_LABEL));
    assert!(
        expected["python_imported_from"]
            .as_str()
            .is_some_and(|label| label.contains("settings.json")),
        "{}",
        expected["python_imported_from"]
    );
}

/// 表も版の行もある DB（Python が作って使ってきた本番に見立てる）には何も書かないこと。排他も取らない（ほかの接続が
/// 持っていても待たない）。読む側は、その版・その中身で始まる。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn an_existing_database_is_left_alone() {
    let pool = schema_pool(&fresh_schema("existing").await).await;
    seeded(&pool).await;
    let before = fingerprint(&pool).await;

    let holder = hold().await;
    let ensured = tokio::time::timeout(
        Duration::from_secs(5),
        settings::ensure_tables(&pool, Duration::from_millis(300)),
    )
    .await
    .expect("表も版の行もあるのに、排他を待った");
    release(holder).await;
    assert!(!ensured.unwrap(), "表も版の行もあるのに、空から始めた");

    let cache = SettingsCache::start_with(pool.clone(), quiet())
        .await
        .unwrap();
    assert_eq!(cache.version(), 7);
    assert_eq!(cache.snapshot().guild(111).unwrap()["n"], 1);
    assert_eq!(fingerprint(&pool).await, before, "表のある DB に何か書いた");
}

/// 表はあるが版の行が無い DB では、Python と同じ空から始めた行を入れること。2 回目は何もしない。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn tables_without_the_state_row_start_empty() {
    let expected = read("expected.json");
    let pool = schema_pool(&fresh_schema("norow").await).await;
    for ddl in settings::DDL {
        sqlx::query(*ddl).execute(&pool).await.unwrap();
    }
    assert!(
        settings::ensure_tables(&pool, Duration::from_secs(10))
            .await
            .unwrap()
    );
    assert_eq!(named_rows(&pool, &expected).await, expected["started"]);
    let before = fingerprint(&pool).await;
    assert!(
        !settings::ensure_tables(&pool, Duration::from_secs(10))
            .await
            .unwrap()
    );
    assert_eq!(fingerprint(&pool).await, before, "2 回目に何か書いた");
}

/// 排他を持ったまま止まった相手がいると、待つのは上限までで、何も作らずに誤りを返すこと（起動を止め続けない）。
/// 排他が空けば作れる。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn a_stuck_holder_makes_the_empty_start_give_up() {
    let pool = schema_pool(&fresh_schema("stuck").await).await;
    let holder = hold().await;
    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        settings::ensure_tables(&pool, Duration::from_millis(300)),
    )
    .await;
    release(holder).await;
    let error = outcome
        .expect("排他を待ち続けた")
        .expect_err("排他を持つ相手がいるのに、表を作った");
    assert_eq!(
        error.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("55P03"),
        "{error}"
    );
    assert_eq!(
        text_rows(&pool, RELATIONS_SQL).await,
        json!([]),
        "待ちきれなかったのに、何か作った"
    );
    assert!(
        settings::ensure_tables(&pool, Duration::from_secs(10))
            .await
            .unwrap()
    );
}

/// 空の DB に 2 つ（Bot と管理画面）が同時に起動しても、空から始めるのは片方だけで、もう片方は排他を待ってから
/// 「もうある」になること。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn two_starts_at_once_start_once() {
    let schema = fresh_schema("race").await;
    let (a, b) = (schema_pool(&schema).await, schema_pool(&schema).await);
    // 先に鍵を持っておき、2 つが同じところで待つようにする。
    let holder = hold().await;
    let first = tokio::spawn({
        let a = a.clone();
        async move { settings::ensure_tables(&a, Duration::from_secs(30)).await }
    });
    let second = tokio::spawn({
        let b = b.clone();
        async move { settings::ensure_tables(&b, Duration::from_secs(30)).await }
    });
    let started = Instant::now();
    loop {
        let waiting: i64 = sqlx::query_scalar(WAITERS_SQL)
            .bind(&schema)
            .bind(LOCK_KEY)
            .fetch_one(&a)
            .await
            .unwrap();
        if waiting == 2 {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "2 つとも設定の排他を待たない（待っているのは {waiting} 本）"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    release(holder).await;
    let got = [
        first.await.unwrap().unwrap(),
        second.await.unwrap().unwrap(),
    ];
    assert_eq!(
        got.iter().filter(|started| **started).count(),
        1,
        "空から始めたのが 1 つでない: {got:?}"
    );
    let states = text_rows(&a, "SELECT id::text, version::text FROM bot_settings_state").await;
    assert_eq!(states, json!([["1", "1"]]));
}
