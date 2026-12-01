//! ログを受け渡しの DB の表 `app_log` へ送る仕組み（`sycs_core::log_db`）を本物の Postgres で確かめる（どれも `#[ignore]`。
//! CI は Postgres 16 を立てて `--include-ignored` で必ず回す。`SYCS_TEST_DATABASE_URL` が要る）。
//!
//! - 背景の書き手が、書き手を始める前に列へ溜まっていた行も含めて、まとめて（500 行ずつ）表へ足す。並び（同じ時刻なら
//!   入れた順）と列の中身がそのまま残る。入れ口が落ちたら、残りを足して終わる
//! - 手入れが、今日と明日の区分けを作り（その日の行を DEFAULT の区分けから移す）、期限を過ぎた日の区分けを落とし、
//!   DEFAULT の区分けの期限を過ぎた行を消す。2 回目は何もしない
//!
//! テスト同士がぶつからないよう、テストごとに別のスキーマを使う（表の名前は本番と同じで、スキーマだけ違う）。

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use chrono::{Days, NaiveDate};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use sycs_core::log_db::{self, LogRow, Maintained, Queue};

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn url() -> String {
    std::env::var("SYCS_TEST_DATABASE_URL")
        .expect("SYCS_TEST_DATABASE_URL が無い（CI では必須。手元では Postgres を立てて渡す）")
}

/// テスト 1 本ぶんの空のスキーマを作り、そこを見る束を返す。
async fn isolated_pool(name: &str) -> PgPool {
    let url = url();
    let schema = format!(
        "t_logdb_{}_{}_{}",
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
        .max_connections(4)
        .connect_with(options)
        .await
        .unwrap()
}

fn row(time: &str, line: &str) -> LogRow {
    LogRow {
        time: time.to_string(),
        level: "WARNING",
        level_no: 30,
        category: "tts",
        logger: "sycs_bot::tts".to_string(),
        row: line.to_string(),
    }
}

async fn insert(pool: &PgPool, time: &str, line: &str) {
    let added = log_db::insert_batch(pool, "bot", "bot-test", &[row(time, line)])
        .await
        .unwrap();
    assert_eq!(added, 1);
}

async fn lines_in(pool: &PgPool, table: &str) -> Vec<String> {
    // 表の名前はこのテストの定数か、区分けの名前（日付から作ったもの）。
    let sql = format!("SELECT \"row\" FROM {table} ORDER BY time, id");
    sqlx::query_scalar(AssertSqlSafe(sql))
        .fetch_all(pool)
        .await
        .unwrap()
}

/// 書き手を始める前に溜まっていた 1200 行が、500・500・200 行の 3 回で表へ入り、同じ時刻でも入れた順に並ぶこと。
/// 列の中身（source・instance・レベル・カテゴリ・ロガー・行）がそのまま残ること。入れ口が落ちたら終わること。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_writer_adds_queued_rows_in_batches_in_order() {
    let pool = isolated_pool("writer").await;
    let (queue, inbox) = Queue::bounded(2_000);
    let time = "2026-12-01T09:00:00.000000+09:00";
    for i in 0..1_200 {
        assert!(queue.push(row(time, &format!("{{\"message\": \"{i}\"}}"))));
    }
    let writer = log_db::spawn_writer(pool.clone(), "bot".into(), "bot-7d9f".into(), inbox);
    drop(queue);
    tokio::time::timeout(Duration::from_secs(60), writer)
        .await
        .expect("書き手が終わらない")
        .unwrap();

    let stored: Vec<(String, String, String, i16, String, String, String)> = sqlx::query_as(
        "SELECT source, instance, level, level_no, category, logger, \"row\" \
         FROM app_log ORDER BY time, id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(stored.len(), 1_200);
    for (i, (source, instance, level, level_no, category, logger, line)) in
        stored.iter().enumerate()
    {
        assert_eq!(source, "bot");
        assert_eq!(instance, "bot-7d9f");
        assert_eq!(level, "WARNING");
        assert_eq!(*level_no, 30);
        assert_eq!(category, "tts");
        assert_eq!(logger, "sycs_bot::tts");
        assert_eq!(line, &format!("{{\"message\": \"{i}\"}}"));
    }
    // 1 回の INSERT は 1 つの取引（xmin が同じ）。500 行ずつまとめたなら 3 つ（日の区分けはまだ無いので、全部 DEFAULT の
    // 区分けにある）。
    let batches: i64 = sqlx::query_scalar("SELECT count(DISTINCT xmin::text) FROM app_log_default")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(batches, 3);
    // 開発者パネルの読み方: 新しいほうから数えた行を、古い順に。別の source は混ざらない。
    let recent = log_db::recent_rows(&pool, "bot", 1_000).await.unwrap();
    assert_eq!(recent.len(), 1_000);
    assert_eq!(recent[0], "{\"message\": \"200\"}");
    assert_eq!(recent[999], "{\"message\": \"1199\"}");
    assert!(
        log_db::recent_rows(&pool, "web", 10)
            .await
            .unwrap()
            .is_empty()
    );
    pool.close().await;
}

/// 手入れが、今日と明日の区分けを作り（今日の行を DEFAULT の区分けから移す）、期限を過ぎた日の区分けを落とし、DEFAULT
/// の区分けの期限を過ぎた行を消すこと。期限の境目の日（今日の 30 日前）は残ること。2 回目は何もしないこと。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn maintenance_creates_days_moves_default_rows_and_drops_old_days() {
    let pool = isolated_pool("maintain").await;
    log_db::ensure_schema(&pool).await.unwrap();
    // 2 回目も落ちない（何台が作りに行ってもよい）。
    log_db::ensure_schema(&pool).await.unwrap();
    let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();

    // 区分けが無いうちに書かれた行（DEFAULT の区分けに入る）。
    insert(&pool, "2026-12-01T10:00:00.000000+00:00", "today").await;
    insert(&pool, "2026-10-22T10:00:00.000000+00:00", "old").await;
    insert(&pool, "2026-12-04T10:00:00.000000+00:00", "later").await;
    // 期限を過ぎた日（31 日前）と、期限の境目の日（30 日前）の区分け。
    let old_day = today.checked_sub_days(Days::new(31)).unwrap();
    let kept_day = today.checked_sub_days(Days::new(30)).unwrap();
    assert!(log_db::ensure_partition(&pool, old_day).await.unwrap());
    assert!(log_db::ensure_partition(&pool, kept_day).await.unwrap());
    assert!(!log_db::ensure_partition(&pool, kept_day).await.unwrap());
    insert(&pool, "2026-10-31T12:00:00.000000+00:00", "in an old day").await;
    insert(&pool, "2026-11-01T12:00:00.000000+00:00", "kept").await;

    let done = log_db::maintain(&pool, today, 30).await.unwrap();
    assert_eq!(done.created, ["app_log_p20261201", "app_log_p20261202"]);
    assert_eq!(done.dropped, ["app_log_p20261031"]);
    assert_eq!(done.purged, 1, "DEFAULT の区分けの 10-22 の行");

    assert_eq!(lines_in(&pool, "app_log_p20261201").await, ["today"]);
    assert_eq!(lines_in(&pool, "app_log_default").await, ["later"]);
    assert_eq!(lines_in(&pool, "app_log_p20261101").await, ["kept"]);
    let partitions: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid \
         WHERE i.inhparent = to_regclass('app_log') ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        partitions,
        [
            "app_log_default",
            "app_log_p20261101",
            "app_log_p20261201",
            "app_log_p20261202"
        ]
    );
    // 読み方は区分けをまたいで同じ（落とした日の行は無い）。
    assert_eq!(
        log_db::recent_rows(&pool, "bot", 10).await.unwrap(),
        ["kept", "today", "later"]
    );
    // 区分けを作ったあとも、その日の行は区分けへ入る（DEFAULT の区分けには入らない）。
    insert(&pool, "2026-12-02T01:00:00.000000+00:00", "tomorrow").await;
    assert_eq!(lines_in(&pool, "app_log_p20261202").await, ["tomorrow"]);

    let again = log_db::maintain(&pool, today, 30).await.unwrap();
    assert_eq!(again, Maintained::default());
    pool.close().await;
}
