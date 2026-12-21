//! ゲートウェイにつなぐ Bot を 1 つに決める仕組み（`sycs_bot::gateway_leader`）を、本物の Postgres で確かめる。
//! **本物の Discord にはつながない**（つないでよいかの判断までを確かめる）。
//!
//! - 2 つが取り合うと、片方だけが「つないでよい」になり、もう片方は待機（ほかの Bot が持っている）
//! - 前の担当が「下りた」と書いて抜けていれば、待たずに次がつなぐ。書かずに居なくなっていれば、`grace` 待つ
//!   （待つ間はロックを持たない）。同じホスト名・`grace` より古い記録なら待たない
//! - 担当は確かめ続ける（`renewed_at` を書き直す）。ロックの接続が切れても（DB の本体の入れ替わり）、控えが
//!   待っている間に取り直して続ける。ほかがロックを持ち続けて取り直せなければ、`give_up` で下りる。表の持ち主が
//!   替わっていたら、すぐ下りる
//! - 下りるときは「下りた」と書いてからロックを外す（次が待たずに取れる）
//!
//! `SYCS_TEST_DATABASE_URL` が要る。手元の `cargo test` では飛ばし、CI は `--include-ignored` で必ず回す。
//! advisory lock の鍵はデータベースに 1 つなので、テストごとに別の鍵を使う（本番の鍵とも重ねない）。

use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use sycs_bot::gateway_leader::{
    Confirmed, Election, Leadership, Lost, NotYet, Previous, Timing, read_previous,
};
use tokio::time::Instant;

static COUNTER: AtomicU32 = AtomicU32::new(0);
/// テストごとの鍵（本番の鍵 721045501・721045601・721045602・721045701、sycs-core のテストの 731000001/2 と重ならない帯）。
static NEXT_KEY: AtomicI64 = AtomicI64::new(990_000_000);

fn url() -> String {
    std::env::var("SYCS_TEST_DATABASE_URL")
        .expect("SYCS_TEST_DATABASE_URL が無い（CI では必須。手元では Postgres を立てて渡す）")
}

/// テスト 1 本ぶんの、空のスキーマの名前（作っておく）。
async fn new_schema(name: &str) -> String {
    let schema = format!(
        "t_botlead_{}_{}_{}",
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

/// そのスキーマにつないだ束（1 つの Bot のプロセスにあたる。本番の束と同じく 3 本）。
async fn pool_in(schema: &str) -> PgPool {
    let options: PgConnectOptions = url()
        .parse::<PgConnectOptions>()
        .unwrap()
        .options([("search_path", schema)]);
    PgPoolOptions::new()
        .max_connections(3)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(options)
        .await
        .unwrap()
}

/// テストの長さ（本番の 45 秒・10 秒を縮めたもの）。
fn timing(grace_ms: u64, give_up_ms: u64) -> Timing {
    Timing {
        grace: Duration::from_millis(grace_ms),
        give_up: Duration::from_millis(give_up_ms),
        check_interval: Duration::from_millis(200),
        retry_interval: Duration::from_millis(100),
    }
}

/// 控え（担当が居るあいだ、取りに来続ける側）の間合い。取りに来る間隔を、担当の確かめ（0.2 秒）より長くする。
///
/// 控えは取りに来るたびに、ロックを取って前の担当の記録を読んでから離す（DB へ 3 往復）。本番の比（確かめ 10 秒・
/// 取りに来る 5 秒・1 回は数ミリ秒）なら、担当の取り直しがこれに当たることはまずない。0.1 秒ごとにすると、本番の
/// CPU のふり（QEMU）で 1 往復が数十ミリ秒かかる CI では、控えがほとんどの時間ロックを触っていて、担当の取り直しが
/// 当たり続け、本番では起きない形で落ちる（2026-12-21 の main で、2 本が時々落ちた）。
fn waiter_timing(grace_ms: u64, give_up_ms: u64) -> Timing {
    Timing {
        retry_interval: Duration::from_millis(700),
        ..timing(grace_ms, give_up_ms)
    }
}

/// 表の持ち主と、下りたか。
async fn row(pool: &PgPool) -> Option<(String, bool)> {
    sqlx::query_as("SELECT holder, released FROM bot_leader WHERE id = 1")
        .fetch_optional(pool)
        .await
        .unwrap()
}

/// この鍵を持っている接続（Postgres のプロセス番号）。
async fn holders(key: i64) -> Vec<i32> {
    let admin = PgPool::connect(&url()).await.unwrap();
    let pids = holders_on(&admin, key).await;
    admin.close().await;
    pids
}

/// [`holders`] を、開いてある接続の束で見る（何度も見るときに、そのたびにつなぎ直さない。QEMU の上ではつなぐのが遅い）。
async fn holders_on(admin: &PgPool, key: i64) -> Vec<i32> {
    // 鍵はこのテストが数で作ったもの（外から来た文字列は入らない）。32 ビットに収まる鍵は objid に入る。
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted \
         AND classid = 0 AND objid = {key} AND objsubid = 1 \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database())"
    )))
    .fetch_all(admin)
    .await
    .unwrap()
}

/// この鍵を持っている接続を、Postgres 側で切る（切った接続）。担当の DB 接続が落ちたのと同じ。
async fn cut_holder(key: i64) -> Vec<i32> {
    let pids = holders(key).await;
    assert_eq!(pids.len(), 1, "鍵を持つ接続がちょうど 1 つでない: {pids:?}");
    let admin = PgPool::connect(&url()).await.unwrap();
    for pid in &pids {
        let cut: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
            .bind(*pid)
            .fetch_one(&admin)
            .await
            .unwrap();
        assert!(cut, "{pid} を切れない");
    }
    admin.close().await;
    pids
}

/// 切った接続のほかの誰かが、ロックを取るまで待つ（上限 10 秒）。
async fn until_another_holds(key: i64, gone: &[i32]) {
    for _ in 0..100 {
        if holders(key).await.iter().any(|pid| !gone.contains(pid)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("10 秒待っても、ほかの誰もロックを取らない");
}

/// 取れるまで取りに行き、取りに行き始めてからかかった時間と担当を返す（上限 `limit`）。
async fn win_within(election: &Election, limit: Duration) -> (Duration, Leadership) {
    let begun = Instant::now();
    let deadline = begun + limit;
    loop {
        match election.try_once().await {
            Ok(leadership) => return (begun.elapsed(), leadership),
            Err(NotYet::Unreachable(e)) => panic!("DB に届かない: {e}"),
            Err(_) => {}
        }
        assert!(
            Instant::now() < deadline,
            "{limit:?} のうちに担当になれない"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// 2 つが取り合うと、片方だけがつないでよくなり、もう片方は待機になる。表には先に取った方が書かれる。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn only_one_of_two_may_connect() {
    let schema = new_schema("two").await;
    let key = NEXT_KEY.fetch_add(1, Ordering::SeqCst);
    let a = Election::new(
        pool_in(&schema).await,
        key,
        "bot-a".into(),
        timing(30_000, 20_000),
    );
    let b = Election::new(
        pool_in(&schema).await,
        key,
        "bot-b".into(),
        timing(30_000, 20_000),
    );
    let (first, second) = tokio::join!(a.try_once(), b.try_once());
    let (winner, loser) = match (first, second) {
        (Ok(w), Err(l)) | (Err(l), Ok(w)) => (w, l),
        (Ok(_), Ok(_)) => panic!("2 つともつないでよくなった"),
        (Err(x), Err(y)) => panic!("どちらもつなげない: {x:?} / {y:?}"),
    };
    assert!(matches!(loser, NotYet::Busy), "{loser:?}");
    assert!(winner.holds_lock());
    let checker = pool_in(&schema).await;
    assert_eq!(
        row(&checker).await,
        Some((winner.holder().to_string(), false))
    );
    // 持っている間は、何度取りに行っても待機のまま。
    for election in [&a, &b] {
        if election.holder() != winner.holder() {
            assert!(matches!(election.try_once().await, Err(NotYet::Busy)));
        }
    }
}

/// 前の担当が「下りた」と書いて抜けていれば、grace（30 秒）を待たずに次がつなぐ。下りるときは「下りた」を書いて
/// からロックを外す。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn a_released_holder_lets_the_next_connect_at_once() {
    let schema = new_schema("released").await;
    let key = NEXT_KEY.fetch_add(1, Ordering::SeqCst);
    let a = Election::new(
        pool_in(&schema).await,
        key,
        "bot-a".into(),
        timing(30_000, 20_000),
    );
    let b = Election::new(
        pool_in(&schema).await,
        key,
        "bot-b".into(),
        timing(30_000, 20_000),
    );
    let checker = pool_in(&schema).await;
    let leader_a = a.try_once().await.expect("最初の 1 つは待たずにつなぐ");
    assert!(matches!(b.try_once().await, Err(NotYet::Busy)));
    leader_a.release().await;
    assert_eq!(row(&checker).await, Some(("bot-a".to_string(), true)));
    let (took, leader_b) = win_within(&b, Duration::from_secs(5)).await;
    assert!(
        took < Duration::from_secs(5),
        "下りた担当のあとで待った: {took:?}"
    );
    assert!(leader_b.holds_lock());
    assert_eq!(row(&checker).await, Some(("bot-b".to_string(), false)));
}

/// 前の担当が「下りた」と書かずに居なくなったら（DB 接続が切れた）、次は grace 待ってからつなぐ。待つ間もロックは
/// 持っている。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn an_unreleased_holder_makes_the_next_wait_for_grace() {
    let schema = new_schema("unreleased").await;
    let key = NEXT_KEY.fetch_add(1, Ordering::SeqCst);
    let a = Election::new(
        pool_in(&schema).await,
        key,
        "bot-a".into(),
        timing(5_000, 4_000),
    );
    let b = Election::new(
        pool_in(&schema).await,
        key,
        "bot-b".into(),
        waiter_timing(5_000, 4_000),
    );
    let checker = pool_in(&schema).await;
    let admin = PgPool::connect(&url()).await.unwrap();
    let leader_a = a.try_once().await.expect("最初の 1 つは待たずにつなぐ");
    cut_holder(key).await;
    drop(leader_a);
    let waiting = tokio::spawn(async move {
        let (took, leader_b) = win_within(&b, Duration::from_secs(15)).await;
        (took, leader_b.holder().to_string(), leader_b)
    });
    // b は待つ間、ロックを持ち続けない（取っては前の担当の記録を見て離す。前の担当が取り直せるように）。見るのは
    // 1.5 秒だけ（回数で区切ると、QEMU の上では 1 回が遅く、grace〔5 秒〕を越えて見続けてしまう）。
    let looking = Instant::now();
    let mut free = 0;
    while looking.elapsed() < Duration::from_millis(1_500) {
        if holders_on(&admin, key).await.is_empty() {
            free += 1;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    admin.close().await;
    assert!(free > 0, "待つ間もロックを持ち続けた");
    // grace を待ったかは、b がつなぐまでにかかった時間で見る（見ている間につないでいないか、では見ない。見るのが
    // 遅れると、grace のあとに正しくつないだのを「待たなかった」と取り違える）。
    let (took, holder, _leader_b) = waiting.await.unwrap();
    assert_eq!(holder, "bot-b");
    assert!(
        took >= Duration::from_millis(3_000),
        "下りたと書かずに居なくなった担当のあとで、grace を待たなかった: {took:?}"
    );
    assert_eq!(row(&checker).await, Some(("bot-b".to_string(), false)));
}

/// 前の担当が自分と同じホスト名（同じコンテナ・Pod の前のプロセス）か、記録が grace より古ければ、待たない。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_same_host_or_a_stale_record_does_not_wait() {
    let schema = new_schema("samehost").await;
    let key = NEXT_KEY.fetch_add(1, Ordering::SeqCst);
    let checker = pool_in(&schema).await;
    let first = Election::new(
        pool_in(&schema).await,
        key,
        "pod-0".into(),
        timing(30_000, 20_000),
    );
    let leader = first.try_once().await.unwrap();
    cut_holder(key).await;
    drop(leader);
    // 同じ名前で起こし直した（前のプロセスはもう居ない）。
    let again = Election::new(
        pool_in(&schema).await,
        key,
        "pod-0".into(),
        timing(30_000, 20_000),
    );
    let (took, leader) = win_within(&again, Duration::from_secs(5)).await;
    assert!(
        took < Duration::from_secs(5),
        "同じホスト名で待った: {took:?}"
    );
    cut_holder(key).await;
    drop(leader);
    // 最後の確かめが 1 時間前の記録（もう抜けている）。
    sqlx::query("UPDATE bot_leader SET renewed_at = now() - interval '1 hour' WHERE id = 1")
        .execute(&checker)
        .await
        .unwrap();
    let previous: Previous = read_previous(&checker).await.unwrap().unwrap();
    assert_eq!(previous.holder, "pod-0");
    assert!(!previous.released);
    assert!(previous.since_renewed >= Duration::from_secs(3_500));
    let other = Election::new(
        pool_in(&schema).await,
        key,
        "pod-1".into(),
        timing(30_000, 20_000),
    );
    let (took, _leader) = win_within(&other, Duration::from_secs(5)).await;
    assert!(
        took < Duration::from_secs(5),
        "古い記録のあとで待った: {took:?}"
    );
    assert_eq!(row(&checker).await, Some(("pod-1".to_string(), false)));
}

/// 担当は確かめ続ける（renewed_at を書き直す）。ロックの接続が切れても、ほかが取っていなければ取り直して続ける。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_holder_keeps_confirming_and_survives_a_short_cut() {
    let schema = new_schema("keep").await;
    let key = NEXT_KEY.fetch_add(1, Ordering::SeqCst);
    let checker = pool_in(&schema).await;
    let a = Election::new(
        pool_in(&schema).await,
        key,
        "bot-a".into(),
        timing(10_000, 3_000),
    );
    let mut leader = a.try_once().await.unwrap();
    sqlx::query("UPDATE bot_leader SET renewed_at = now() - interval '1 minute' WHERE id = 1")
        .execute(&checker)
        .await
        .unwrap();
    assert_eq!(leader.confirm().await, Confirmed::Yes);
    let previous = read_previous(&checker).await.unwrap().unwrap();
    assert!(
        previous.since_renewed < Duration::from_secs(10),
        "renewed_at を書き直していない"
    );
    let gone = cut_holder(key).await;
    // 切られた接続が消えるのを待ってから確かめる（消える前だと、まだ生きているように見える）。
    for _ in 0..100 {
        if holders(key).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        holders(key).await.is_empty(),
        "切った接続がロックを持ったまま"
    );
    assert_eq!(leader.confirm().await, Confirmed::Yes);
    assert!(leader.holds_lock());
    let now_holding = holders(key).await;
    assert_eq!(now_holding.len(), 1);
    assert!(!gone.contains(&now_holding[0]), "取り直していない");
    // 見張りは give_up（3 秒）を過ぎても返らない（確かめが通り続ける）。
    assert!(
        tokio::time::timeout(Duration::from_secs(5), leader.watch())
            .await
            .is_err(),
        "確かめが通っているのに下りた"
    );
}

/// ロックの接続が切れ（DB の本体の入れ替わり）、控えの Bot が待っていても、担当はロックを取り直して続ける。控えは
/// 担当の記録（下りたと書いていない・確かめが新しい）を見てロックを離すので、担当が取り直せる。2026-12-21 に本番で、
/// 控えがロックを持ったまま grace を待ち、担当が取り直せずに抜けて、Bot が約 40 秒 Discord から外れた。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_holder_survives_a_failover_while_another_waits() {
    let schema = new_schema("failover").await;
    let key = NEXT_KEY.fetch_add(1, Ordering::SeqCst);
    let checker = pool_in(&schema).await;
    let a = Election::new(
        pool_in(&schema).await,
        key,
        "bot-a".into(),
        timing(10_000, 3_000),
    );
    let b = Election::new(
        pool_in(&schema).await,
        key,
        "bot-b".into(),
        waiter_timing(10_000, 3_000),
    );
    let mut leader_a = a.try_once().await.unwrap();
    // 控えの b は、a が持っている間は待機（取りに来続ける）。
    let waiting = tokio::spawn(async move { b.win().await });
    let gone = cut_holder(key).await;
    // a は give_up（3 秒）を過ぎても下りない（確かめが通り続ける）。
    assert!(
        tokio::time::timeout(Duration::from_secs(5), leader_a.watch())
            .await
            .is_err(),
        "ロックの接続が切れたあと、控えが待っている間に取り直せずに下りた"
    );
    assert!(leader_a.holds_lock());
    let now_holding = holders(key).await;
    assert_eq!(now_holding.len(), 1);
    assert!(!gone.contains(&now_holding[0]), "取り直していない");
    assert!(
        !waiting.is_finished(),
        "担当が続いているのに、控えがつないだ"
    );
    assert_eq!(row(&checker).await, Some(("bot-a".to_string(), false)));
    waiting.abort();
}

/// ロックを失い、ほかがロックを持ち続けて取り直せなければ、担当は give_up で下りる。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_holder_gives_up_when_it_cannot_confirm() {
    let schema = new_schema("giveup").await;
    let key = NEXT_KEY.fetch_add(1, Ordering::SeqCst);
    let a = Election::new(
        pool_in(&schema).await,
        key,
        "bot-a".into(),
        timing(15_000, 2_000),
    );
    let mut leader_a = a.try_once().await.unwrap();
    let gone = cut_holder(key).await;
    // ほかの接続がロックを取り、持ち続ける（a は取り直せない）。
    let other = PgPool::connect(&url()).await.unwrap();
    let mut held = other.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(key)
        .execute(&mut *held)
        .await
        .unwrap();
    until_another_holds(key, &gone).await;
    let started = Instant::now();
    let lost = tokio::time::timeout(Duration::from_secs(8), leader_a.watch())
        .await
        .expect("確かめられないのに下りない");
    assert!(matches!(lost, Lost::Unconfirmed(_)), "{lost:?}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    drop(held);
    other.close().await;
}

/// 表の持ち主が替わっていたら（ほかの Bot が担当になった）、確かめを待たずに下りる。持ち主でない担当は「下りた」と
/// 書かない。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_holder_steps_down_when_the_record_names_another() {
    let schema = new_schema("replaced").await;
    let key = NEXT_KEY.fetch_add(1, Ordering::SeqCst);
    let checker = pool_in(&schema).await;
    let a = Election::new(
        pool_in(&schema).await,
        key,
        "bot-a".into(),
        timing(10_000, 5_000),
    );
    let mut leader = a.try_once().await.unwrap();
    sqlx::query("UPDATE bot_leader SET holder = 'bot-z' WHERE id = 1")
        .execute(&checker)
        .await
        .unwrap();
    assert_eq!(leader.confirm().await, Confirmed::Replaced);
    let lost = tokio::time::timeout(Duration::from_secs(4), leader.watch())
        .await
        .expect("持ち主が替わったのに下りない");
    assert_eq!(lost, Lost::Replaced);
    leader.release().await;
    assert_eq!(row(&checker).await, Some(("bot-z".to_string(), false)));
    assert!(
        holders(key).await.is_empty(),
        "下りたのにロックを持ったまま"
    );
}
