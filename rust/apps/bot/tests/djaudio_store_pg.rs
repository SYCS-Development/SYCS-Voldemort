//! DJAudio の置き場（受け渡しの DB の表）の掃除（[`cleanup_store`]）を、本物の Postgres で確かめる。
//!
//! 期限を過ぎた札を消し、合計が上限を超えたら期限の近いものから消すこと（塊も一緒に消える）。Discord は渡さない
//! （メッセージを消すところは、古い置き場の掃除と同じ関数。`djaudio_cleanup_golden.rs` が確かめる）。
//!
//! `SYCS_TEST_DATABASE_URL` が要るので `#[ignore]`。CI は Postgres 16 を立てて `--include-ignored` で必ず回す。
//! テスト同士がぶつからないよう、テストごとに別のスキーマを使う。

use std::sync::atomic::{AtomicU32, Ordering};

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use sycs_bot::djaudio::{cache, check_size, cleanup_store};
use sycs_core::db::djaudio::{NewEntry, Store};

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn url() -> String {
    std::env::var("SYCS_TEST_DATABASE_URL")
        .expect("SYCS_TEST_DATABASE_URL が無い（CI では必須。手元では Postgres を立てて渡す）")
}

/// テスト 1 本ぶんの空のスキーマを作り、そこを見る置き場（塊は 4 バイト）を返す。
async fn store(name: &str) -> Store {
    let url = url();
    let schema = format!(
        "t_botdjaudio_{}_{}_{}",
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
    let pool = PgPoolOptions::new()
        .max_connections(3)
        .connect_with(options)
        .await
        .unwrap();
    Store::new(pool).with_chunk_size(4)
}

/// 期限切れを消し、合計の上限を超えた分を期限の近いものから消すこと（塊も一緒に）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn expired_and_over_limit_entries_are_removed() {
    let store = store("cleanup").await;
    let now = cache::now_timestamp();
    let tokens: Vec<String> = ["a", "b", "c"].iter().map(|c| c.repeat(32)).collect();
    for (token, expires_at) in tokens.iter().zip([now - 10.0, now + 600.0, now + 1200.0]) {
        let entry = NewEntry {
            token,
            guild_id: "1",
            title: "t",
            source_url: "https://youtu.be/x",
            filename: "t.mp3",
            extension: ".mp3",
            expires_at,
        };
        store
            .insert(&entry, &b"0123456789"[..], 1_000)
            .await
            .unwrap();
    }
    // 期限切れの a を消し、残りの 20 バイトから上限 15 に収まるよう、期限の近い b を消す。
    cleanup_store(&store, 15, None, |_| true).await;
    let left: Vec<String> = store
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.token)
        .collect();
    assert_eq!(left, [tokens[2].clone()]);
    let chunks: i64 = sqlx::query_scalar("SELECT count(*) FROM djaudio_chunk")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(chunks, 3, "消した札の塊が残った");
    // 収まっていれば、何も消さない。
    cleanup_store(&store, 15, None, |_| true).await;
    assert_eq!(store.total_bytes().await.unwrap(), 10);
}

/// 1 ファイルの上限は、ちょうどなら入れ、1 バイトでも超えたら断ること。
#[test]
fn the_file_limit_is_inclusive() {
    assert!(check_size(200, 200).is_ok());
    assert!(matches!(
        check_size(201, 200),
        Err(sycs_bot::djaudio::flow::DownloadError::TooLarge { limit_bytes: 200 })
    ));
}
