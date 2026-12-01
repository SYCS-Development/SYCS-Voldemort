//! 開発者パネルのログの読み出し（`sycs_admin::dev::logs`）が、受け渡しの DB の表 `app_log` から読んだ行でも、同じ行を
//! 持つ JSONL のファイルと同じ答え（`path` だけが `app_log:<source>`）を返すこと。表に行が無い・表に届かないときは
//! `None`（ファイルを読む）になること。
//!
//! `SYCS_TEST_DATABASE_URL` が要るものは `#[ignore]`。CI は Postgres 16 を立てて `--include-ignored` で必ず回す。
//! テスト同士がぶつからないよう、テストごとに別のスキーマを使う（表の名前は、本番と同じでスキーマだけ違う）。

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use sycs_admin::dev::logs::{self, LogQuery};
use sycs_core::log_db::{self, LogRow};

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn url() -> String {
    std::env::var("SYCS_TEST_DATABASE_URL")
        .expect("SYCS_TEST_DATABASE_URL が無い（CI では必須。手元では Postgres を立てて渡す）")
}

/// テスト 1 本ぶんの空のスキーマを作り、そこを見る束を返す。
async fn isolated_pool(name: &str) -> PgPool {
    let url = url();
    let schema = format!(
        "t_admlogs_{}_{}_{}",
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
    let options = url
        .parse::<PgConnectOptions>()
        .unwrap()
        .options([("search_path", schema.as_str())]);
    PgPoolOptions::new()
        .max_connections(3)
        .connect_with(options)
        .await
        .unwrap()
}

/// レベル・カテゴリ・本文・例外の混ざった JSONL の行（Rust のロガーの書く形）。
fn jsonl_lines() -> Vec<String> {
    let mut lines = Vec::new();
    let levels = ["DEBUG", "INFO", "WARNING", "ERROR", "CRITICAL"];
    let categories = ["bot", "tts", "voice", "discord"];
    for i in 0..300_usize {
        let mut row = json!({
            "time": format!("2026-12-01T09:{:02}:{:02}.000+09:00", i / 60, i % 60),
            "level": levels[i % levels.len()],
            "category": categories[i % categories.len()],
            "logger": format!("sycs_bot::part{}", i % 7),
            "message": format!("メッセージ {i}{}", if i.is_multiple_of(11) { " Hello" } else { "" }),
        });
        if i.is_multiple_of(13) {
            row["exc"] = Value::Null;
        }
        if i.is_multiple_of(17) {
            row["guild_id"] = json!(i);
        }
        lines.push(row.to_string());
    }
    lines
}

fn query(lines: usize, level: &str, category: &str, q: &str) -> LogQuery {
    LogQuery {
        source: "bot".into(),
        lines,
        level: level.into(),
        category: category.into(),
        q: q.into(),
    }
}

fn without_path(mut body: Value) -> Value {
    body.as_object_mut().unwrap().remove("path");
    body
}

/// 表から読んだ行を通した答えが、同じ行のファイルを読んだ答えと同じこと（`path` を除く）。表は古い順に並べ直して
/// 通すこと。別の `source` の行は混ざらないこと。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn rows_from_the_table_give_the_same_answer_as_the_file() {
    let pool = isolated_pool("same").await;
    log_db::ensure_schema(&pool).await.unwrap();
    let lines = jsonl_lines();
    let rows: Vec<LogRow> = lines
        .iter()
        .enumerate()
        .map(|(i, line)| LogRow {
            time: format!("2026-12-01T00:00:00.{i:06}+00:00"),
            level: "INFO",
            level_no: 20,
            category: "bot",
            logger: "sycs_bot".into(),
            row: line.clone(),
        })
        .collect();
    log_db::insert_batch(&pool, "bot", "bot-1", &rows)
        .await
        .unwrap();
    // 別の source の行（混ざらないこと）。
    let other = LogRow {
        row: json!({"level": "ERROR", "category": "web", "message": "web の行"}).to_string(),
        ..rows[0].clone()
    };
    log_db::insert_batch(&pool, "web", "web-1", &[other])
        .await
        .unwrap();

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("bot.jsonl"), lines.join("\n") + "\n").unwrap();
    let raw = logs::db_rows(&pool, "bot").await.expect("表に行がある");
    assert_eq!(
        raw, lines,
        "古い順に並べ直していない・別の source が混ざった"
    );

    for q in [
        query(200, "DEBUG", "", ""),
        query(10, "DEBUG", "", ""),
        query(1000, "WARNING", "", ""),
        query(200, "DEBUG", "tts", ""),
        query(200, "INFO", "voice", "hello"),
        query(200, "DEBUG", "", "none"),
        query(200, "DEBUG", "", "PART3"),
        query(200, "DEBUG", "nothing", ""),
    ] {
        let from_file = logs::read(dir.path(), &q);
        let from_table = logs::read_rows(&q, &raw);
        assert_eq!(from_file["structured"], true, "{q:?}");
        assert_eq!(from_table["path"], "app_log:bot", "{q:?}");
        assert_eq!(without_path(from_table), without_path(from_file), "{q:?}");
    }
    // 行の無い source は None（ファイルを読む）。
    assert_eq!(logs::db_rows(&pool, "cdn").await, None);
    pool.close().await;
}

/// 表がまだ無いときは None（ファイルを読む）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn a_missing_table_falls_back_to_the_file() {
    let pool = isolated_pool("missing").await;
    assert_eq!(logs::db_rows(&pool, "bot").await, None);
    pool.close().await;
}

/// 表に届かないときは、待ち過ぎずに None（ファイルを読む）。Postgres は要らない。
#[tokio::test]
async fn an_unreachable_database_falls_back_to_the_file() {
    let pool = PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(500))
        .connect_lazy("postgresql://fixture:fixture@127.0.0.1:9/fixture")
        .unwrap();
    let started = std::time::Instant::now();
    assert_eq!(logs::db_rows(&pool, "bot").await, None);
    assert!(started.elapsed() < logs::DB_READ_TIMEOUT + Duration::from_secs(2));
}
