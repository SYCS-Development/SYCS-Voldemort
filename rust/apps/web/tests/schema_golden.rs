//! 相場の DB の表を作る口（`sycs_webapp::schema::ensure`。Python を破棄するので、Alembic の代わりに Rust の Web が
//! 表の持ち主になった）が、本物の Alembic（Python の `webapp/db.py` の `init_db`）と同じ表を作り、表のある DB には何も
//! 書かないこと。
//!
//! 基準は `fixtures/schema/expected.json`（generate.py が、空の Postgres に本物の `init_db` で 0001〜0005 を流し、例の
//! 文書の queries〔表・列・索引・制約・シーケンス〕で読んだ形。0002 が作る `user_state_*` は外してある）。ここでは、同じ
//! queries を、Rust の口で表を作った空のスキーマに流して比べる。どの列も文字（か null）で読む。
//!
//! - 空の DB: 作る（形が基準と同じ・版は `0005`）。もう 1 回呼んでも何も変えない
//! - 版が `0005` の DB: 何も書かない（カタログの行も、表の行も、それを書いたトランザクション〔xmin〕まで同じ）。Rust の
//!   形と違うところがあっても直しに行かない。表を作る役の鍵も取らない（ほかの接続が持っていても待たない）
//! - `alembic_version` が無いのに表が一部ある DB: 触らず、定期の仕事を動かさない
//! - 2 つ同時: 片方が鍵を待ってから「もうある」（Python と同じ鍵の advisory lock）
//!
//! 本物の Postgres が要るので `#[ignore]`（CI は Postgres 16 を立てて `--include-ignored` で必ず回す）。テストごとに
//! 別のスキーマを使う（search_path をそのスキーマだけにする）。

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool, Row};
use sycs_core::python_json::{COMPACT, dumps};
use sycs_webapp::db::{EXPECTED_REVISION, startup_schema_check};
use sycs_webapp::schema::{self, Setup};

static COUNTER: AtomicU32 = AtomicU32::new(0);

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/schema");

/// Python の `webapp/db.py` の `DB_MIGRATION_ADVISORY_LOCK_KEY`。Rust の定数ではなく Python の値をそのまま書く（Rust の
/// 鍵が Python とずれたら、ここで分かる）。
const PYTHON_MIGRATION_LOCK_KEY: i64 = 721_045_777;

/// このスキーマの接続（接続の名前がスキーマの名前）のうち、表を作る役の鍵（Python の値）を待っているものの数。
const WAITERS_SQL: &str = "SELECT count(*) FROM pg_catalog.pg_locks l \
    JOIN pg_catalog.pg_stat_activity a ON a.pid = l.pid \
    WHERE l.locktype = 'advisory' AND NOT l.granted AND l.classid = 0 AND l.objid = 721045777 \
    AND l.objsubid = 1 AND a.application_name = $1";

/// カタログに残る印（このスキーマの表・索引・シーケンス・列・制約の行と、その行を書いたトランザクション〔xmin〕）。
/// DDL を 1 つでも流すと変わる（同じ形に作り直しても、oid と xmin が変わる）。
const CATALOG_SQL: &str = "SELECT 'class', c.relname::text, c.oid::text, c.xmin::text \
    FROM pg_catalog.pg_class c WHERE c.relnamespace = current_schema()::regnamespace \
    UNION ALL SELECT 'attribute', c.relname::text || '.' || a.attname::text, a.attnum::text, a.xmin::text \
    FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
    WHERE c.relnamespace = current_schema()::regnamespace AND a.attnum > 0 \
    UNION ALL SELECT 'constraint', con.conname::text, con.oid::text, con.xmin::text \
    FROM pg_catalog.pg_constraint con WHERE con.connamespace = current_schema()::regnamespace \
    ORDER BY 1, 2";

/// 版の行と、それを書いたトランザクション。
const VERSION_ROWS_SQL: &str =
    "SELECT version_num::text, xmin::text FROM alembic_version ORDER BY version_num";

/// 値段の行と、それを書いたトランザクション。
const PRICE_ROWS_SQL: &str =
    "SELECT id::text, metal_key::text, xmin::text FROM metal_price_daily ORDER BY id";

/// 値段を 1 行入れる（表のある DB の中身に見立てる）。
const INSERT_PRICE_SQL: &str = "INSERT INTO metal_price_daily \
    (metal_key, metal_code, snapshot_date, price_per_gram) \
    VALUES ('gold', 'XAU', '2026-11-30', 21345.6789)";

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
        "t_webschema_{}_{}_{}",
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

/// 文を流す。
async fn run(pool: &PgPool, sql: &'static str) {
    sqlx::query(sql).execute(pool).await.unwrap();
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

/// DB の印（カタログの行・版の行・値段の行。どれも、書いたトランザクションまで）。
async fn fingerprint(pool: &PgPool) -> Value {
    let catalog = text_rows(pool, CATALOG_SQL).await;
    let versions = text_rows(pool, VERSION_ROWS_SQL).await;
    let prices = text_rows(pool, PRICE_ROWS_SQL).await;
    json!({"catalog": catalog, "versions": versions, "prices": prices})
}

/// 別の接続で、表を作る役の鍵（Python の値）をセッションの間持つ（Python の `init_db` が移行のあいだ持つのと同じ持ち方）。
async fn hold() -> PgConnection {
    let mut holder = PgConnection::connect(&url()).await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(PYTHON_MIGRATION_LOCK_KEY)
        .execute(&mut holder)
        .await
        .unwrap();
    holder
}

/// 持っていた鍵を外して、接続を閉じる。
async fn release(mut holder: PgConnection) {
    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(PYTHON_MIGRATION_LOCK_KEY)
        .execute(&mut holder)
        .await
        .unwrap();
    holder.close().await.unwrap();
}

/// 名前を並べ替えたもの（比べるため）。
fn sorted(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut names: Vec<String> = names.into_iter().collect();
    names.sort();
    names
}

/// 空の DB に、Alembic の 0001〜0005 を流したあとと同じ表を作ること（列の並び・型・NULL・既定値・主キーと一意の制約の
/// 名前・索引・シーケンスの持ち方まで。外した 2 つの表のほか）。版は `0005` の 1 行。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn an_empty_database_gets_the_alembic_tables() {
    let cases = read("cases.json");
    let expected = read("expected.json");
    for key in ["queries", "version_query"] {
        assert_eq!(
            expected[key], cases[key],
            "基準が例の文書と違う（{key}）。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
        );
    }
    // 外した表は、Rust が作らないと決めた表。Alembic が作った表は、版の印・作る表・作らない表で全部。
    let excluded = cases["excluded"].as_object().unwrap().keys().cloned();
    let not_created = schema::NOT_CREATED.iter().map(|name| name.to_string());
    assert_eq!(sorted(excluded), sorted(not_created));
    assert_eq!(
        json!(sorted(schema::alembic_tables())),
        expected["alembic_tables"],
        "Alembic の作る表が変わった（移行が足された？）。Rust の表の文を合わせること"
    );

    let pool = schema_pool(&fresh_schema("shape").await).await;
    assert_eq!(schema::ensure(&pool).await.unwrap(), Setup::Created);
    let queries = expected["queries"].as_object().unwrap();
    let shape = expected["shape"].as_object().unwrap();
    assert_eq!(
        sorted(queries.keys().cloned()),
        sorted(shape.keys().cloned()),
        "基準の形が、例の文書の queries と揃っていない"
    );
    let mut wrong = Vec::new();
    for (name, sql) in queries {
        let rust = text_rows(&pool, sql.as_str().unwrap()).await;
        let python = &shape[name.as_str()];
        if rust != *python {
            wrong.push(format!(
                "{name}:\n    Python {}\n    Rust   {}",
                dumps(python, COMPACT),
                dumps(&rust, COMPACT)
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "Alembic の作った表と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    let versions = text_rows(&pool, expected["version_query"].as_str().unwrap()).await;
    assert_eq!(versions, expected["alembic_version"]);
    assert_eq!(versions, json!([[EXPECTED_REVISION]]));
}

/// 起動の口（背景の処理が呼ぶもの）で空の DB に作れたら定期の仕事を動かせ、もう 1 回呼んでも何も書かないこと。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn a_second_call_changes_nothing() {
    let pool = schema_pool(&fresh_schema("again").await).await;
    assert!(
        startup_schema_check(&pool).await,
        "空の DB に作ったのに、定期の仕事を動かさない"
    );
    run(&pool, INSERT_PRICE_SQL).await;
    let before = fingerprint(&pool).await;
    assert_eq!(schema::ensure(&pool).await.unwrap(), Setup::Current);
    assert!(startup_schema_check(&pool).await);
    assert_eq!(fingerprint(&pool).await, before, "2 回目に何か書いた");
}

/// 版が `0005` の DB（Alembic が作った本番に見立てる）には何も書かないこと。Rust の形と違うところ（索引が 1 つ無い・
/// 列が 1 つ無い）があっても直しに行かない。表を作る役の鍵をほかの接続が持っていても、待たない（鍵を取らない）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn a_database_at_0005_is_left_alone() {
    let pool = schema_pool(&fresh_schema("existing").await).await;
    let mut conn = pool.acquire().await.unwrap();
    schema::create_on(&mut conn).await.unwrap();
    drop(conn);
    run(&pool, "DROP INDEX ix_metal_price_daily_snapshot_date").await;
    run(
        &pool,
        "ALTER TABLE forecast_accuracy_log DROP COLUMN baseline_error_pct",
    )
    .await;
    run(&pool, INSERT_PRICE_SQL).await;
    let before = fingerprint(&pool).await;

    let holder = hold().await;
    let setup = tokio::time::timeout(Duration::from_secs(5), schema::ensure(&pool))
        .await
        .expect("版が 0005 なのに、表を作る役の鍵を待った");
    assert_eq!(setup.unwrap(), Setup::Current);
    let allowed = tokio::time::timeout(Duration::from_secs(5), startup_schema_check(&pool))
        .await
        .expect("版が 0005 なのに、起動の確かめが鍵を待った");
    assert!(allowed);
    release(holder).await;
    assert_eq!(
        fingerprint(&pool).await,
        before,
        "版が 0005 の DB に何か書いた"
    );
}

/// `alembic_version` が無いのに、Alembic の表が一部ある DB には触らず、定期の仕事を動かさないこと。Rust が作らない表
/// （0002 の `user_state_*`）だけがあっても同じ。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn a_partial_database_is_left_alone() {
    // 値段の表だけがある（Python の create_all の時代の DB に見立てる）。
    let pool = schema_pool(&fresh_schema("partial").await).await;
    for ddl in schema::DDL
        .iter()
        .filter(|ddl| ddl.contains(" metal_price_daily "))
    {
        sqlx::query(*ddl).execute(&pool).await.unwrap();
    }
    run(&pool, INSERT_PRICE_SQL).await;
    let catalog = text_rows(&pool, CATALOG_SQL).await;
    let prices = text_rows(&pool, PRICE_ROWS_SQL).await;
    assert_eq!(
        schema::ensure(&pool).await.unwrap(),
        Setup::Partial(vec!["metal_price_daily".to_string()])
    );
    assert!(!startup_schema_check(&pool).await);
    assert_eq!(
        text_rows(&pool, CATALOG_SQL).await,
        catalog,
        "表が一部ある DB に何か書いた"
    );
    assert_eq!(text_rows(&pool, PRICE_ROWS_SQL).await, prices);

    // Rust が作らない表だけがある。
    let pool = schema_pool(&fresh_schema("partial_user").await).await;
    run(&pool, "CREATE TABLE user_state_event (id INTEGER)").await;
    let before = text_rows(&pool, CATALOG_SQL).await;
    assert_eq!(
        schema::ensure(&pool).await.unwrap(),
        Setup::Partial(vec!["user_state_event".to_string()])
    );
    assert!(!startup_schema_check(&pool).await);
    assert_eq!(
        text_rows(&pool, CATALOG_SQL).await,
        before,
        "表が一部ある DB に何か書いた"
    );
}

/// 空の DB に 2 つの Web が同時に起動しても、表を作るのは片方だけで、もう片方は鍵を待ってから「もうある」と読むこと。
/// 鍵は Python の値（Python の Web の移行とも直列になる）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn two_webs_at_once_make_the_tables_once() {
    let schema = fresh_schema("race").await;
    let (a, b) = (schema_pool(&schema).await, schema_pool(&schema).await);
    // 先に鍵を持っておき、2 つが同じところで待つようにする（Python の Web が移行を流している最中に見立てる）。
    let holder = hold().await;
    let first = tokio::spawn({
        let a = a.clone();
        async move { schema::ensure(&a).await }
    });
    let second = tokio::spawn({
        let b = b.clone();
        async move { schema::ensure(&b).await }
    });
    let started = Instant::now();
    loop {
        let waiting: i64 = sqlx::query_scalar(WAITERS_SQL)
            .bind(&schema)
            .fetch_one(&a)
            .await
            .unwrap();
        if waiting == 2 {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "2 つとも表を作る役の鍵（Python の値）を待たない（待っているのは {waiting} 本）"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    release(holder).await;
    let got = [
        first.await.unwrap().unwrap(),
        second.await.unwrap().unwrap(),
    ];
    assert!(
        got.contains(&Setup::Created) && got.contains(&Setup::Current),
        "片方が作り、もう片方が「もうある」になっていない: {got:?}"
    );
    let versions = text_rows(&a, "SELECT version_num::text FROM alembic_version").await;
    assert_eq!(versions, json!([[EXPECTED_REVISION]]));
}
