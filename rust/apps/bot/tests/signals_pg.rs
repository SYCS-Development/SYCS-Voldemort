//! 管理画面からの依頼の巡回（`signals`）を、本物の Postgres で確かめる。
//!
//! - 依頼の表（`dev_signal`）が無いデータベースでも、Bot の最初の巡回で表を作り、そのまま取り出すこと（Python の
//!   `claim` の頭の `_ensure_table`）。作るのが管理画面だけだと、空の DB では管理画面に一度触るまで、巡回のたびに
//!   「取り出せませんでした」の警告が出続けた
//! - 取り出した依頼を置かれた順に 1 件ずつ実行し、途中で落ちた（パニックした）依頼があっても次へ進むこと
//!
//! `SYCS_TEST_DATABASE_URL` が要る。手元の `cargo test` では飛ばし、CI は `--include-ignored` で必ず回す。

mod support;

use std::sync::{Arc, Mutex};

use serde_json::json;
use sycs_bot::dev_test_notify::Kind;
use sycs_bot::signals::{self, Ran, Task};

/// 表の有無（このテストのスキーマの中だけ）。
async fn has_table(pool: &sqlx::PgPool) -> bool {
    let found: (bool,) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM pg_tables WHERE tablename = 'dev_signal' AND schemaname = current_schema())",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    found.0
}

/// 表の無いデータベースで、最初の巡回が表を作って取り出し、2 回目からは作らずに取り出すこと。置かれた順に実行し、
/// 落ちた依頼のあとも続けること。取り出した依頼は表から消えること。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_first_round_makes_the_table_and_a_crash_does_not_stop_the_rest() {
    // 設定の表だけがある新しいスキーマ（dev_signal は無い）。
    let pool = support::settings_pool("1", &json!({})).await;
    assert!(!has_table(&pool).await);
    let done: Arc<Mutex<Vec<(Task, String)>>> = Arc::default();
    let seen = Arc::clone(&done);
    let run = move |task: Task, payload: String| {
        let seen = Arc::clone(&seen);
        async move {
            assert!(payload != "boom", "わざと落とす依頼");
            seen.lock().unwrap().push((task, payload));
        }
    };
    let mut ready = false;
    let first = signals::poll_once(&pool, &mut ready, &run).await.unwrap();
    assert!(first.is_empty());
    assert!(ready && has_table(&pool).await, "最初の巡回で表を作る");

    // 管理画面と同じ置き方（sycs_core::signals::write）で 3 件置く。
    sycs_core::signals::write(&pool, "sticky", "boom", false)
        .await
        .unwrap();
    sycs_core::signals::write(&pool, "news_feeds", "ok", false)
        .await
        .unwrap();
    sycs_core::signals::write(&pool, "test_logging", "{\"guild_id\": 1}", true)
        .await
        .unwrap();
    let second = signals::poll_once(&pool, &mut ready, &run).await.unwrap();
    assert_eq!(
        second,
        [
            Some(Ran::Crashed),
            Some(Ran::Completed),
            Some(Ran::Completed)
        ]
    );
    assert_eq!(
        *done.lock().unwrap(),
        [
            (Task::NewsFeeds, "ok".to_string()),
            (
                Task::TestNotify(Kind::Logging),
                "{\"guild_id\": 1}".to_string()
            )
        ]
    );
    let third = signals::poll_once(&pool, &mut ready, &run).await.unwrap();
    assert!(third.is_empty(), "取り出した依頼は表から消えている");
}
