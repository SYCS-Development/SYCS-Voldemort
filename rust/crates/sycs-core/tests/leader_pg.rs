//! 担当を 1 つに決める仕組み（`sycs_core::leader`）を本物の Postgres で確かめる（どれも `#[ignore]`。CI は Postgres 16 を
//! 立てて `--include-ignored` で必ず回す。`SYCS_TEST_DATABASE_URL` が要る）。
//!
//! - 2 つが同じ鍵を取り合うと、片方だけが持つ。持っている側の接続を Postgres 側で切ると、もう片方が引き継ぎ
//!   （[`Gained::TookOver`]）、切れた側は先に「失った」を受けてから取り直しに行き、取れずに降りる。外すと、また取れる
//! - 持っている側の接続を切っても、ほかに誰もいなければ、同じ側が取り直す（[`Gained::Regained`]）
//!
//! advisory lock の鍵はデータベースに 1 つなので、テストごとに別の鍵を使う（公開サイトの鍵 721045501 とも別。
//! 公開サイトのテスト〔apps/web/tests/background_pg.rs〕は、その鍵を誰も持っていないことを確かめてから始める）。

use std::time::Duration;

use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, PgPool};
use sycs_core::leader::{Gained, Leader, Note, Role, log_note};

/// 取り合いと引き継ぎのテストの鍵。
const CONTEND_KEY: i64 = 731_000_001;
/// 取り直しのテストの鍵。
const REGAIN_KEY: i64 = 731_000_002;

fn url() -> String {
    std::env::var("SYCS_TEST_DATABASE_URL")
        .expect("SYCS_TEST_DATABASE_URL が無い（CI では必須。手元では Postgres を立てて渡す）")
}

/// 1 つのプロセスのつもりの、接続の束。
async fn process_pool() -> PgPool {
    PgPoolOptions::new()
        .max_connections(2)
        .connect(&url())
        .await
        .expect("Postgres につながらない")
}

/// この鍵を持っている Postgres の接続（同じデータベースの中で。鍵は 2^32 より小さいので classid は 0）。
async fn holders(pool: &PgPool, key: i64) -> Vec<i32> {
    // 鍵はこのテストの定数（外から来た文字列は入らない）。
    let sql = format!(
        "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted \
         AND classid = 0 AND objid = {key} AND objsubid = 1 \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database())"
    );
    sqlx::query_scalar(AssertSqlSafe(sql))
        .fetch_all(pool)
        .await
        .unwrap()
}

/// 鍵を持っている接続を Postgres 側で切り、ロックが外れるまで待つ。
async fn cut_the_holder(watcher: &PgPool, key: i64) {
    let pids = holders(watcher, key).await;
    assert_eq!(pids.len(), 1, "{key} を持つ接続が 1 つでない");
    sqlx::query("SELECT pg_terminate_backend($1)")
        .bind(pids[0])
        .execute(watcher)
        .await
        .unwrap();
    for _ in 0..100 {
        if holders(watcher, key).await.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("切った接続のロックが外れない");
}

/// 何が呼ばれたかを、呼ばれた順に控える担当。
#[derive(Default)]
struct Recorder {
    events: Vec<&'static str>,
}

impl Recorder {
    /// 控えたものを出して空にする。切れた接続を閉じるときの知らせ（閉じられたか・失敗したかは、切れ方しだいで
    /// 決まらない）は除く。
    fn take(&mut self) -> Vec<&'static str> {
        std::mem::take(&mut self.events)
            .into_iter()
            .filter(|event| !event.starts_with("close_"))
            .collect()
    }
}

impl Role for Recorder {
    fn on_acquired(&mut self, gained: Gained) {
        self.events.push(match gained {
            Gained::Regained => "regained",
            Gained::TookOver => "took_over",
        });
    }

    fn on_lost(&mut self) {
        self.events.push("lost");
    }

    fn on_note(&mut self, note: Note<'_>) {
        log_note(&note);
        self.events.push(match note {
            Note::AcquireFailed(_) => "acquire_failed",
            Note::TakenByOther => "taken_by_other",
            Note::CloseFailed(_) => "close_failed",
            Note::CloseTimedOut => "close_timed_out",
            Note::UnlockFailed(_) => "unlock_failed",
            Note::AlreadyGone(_) => "already_gone",
        });
    }
}

/// 2 つが取り合うと片方だけが持ち、持っている側を切ると、もう片方が引き継ぐこと。切れた側は、先に「失った」を受けて
/// から取り直しに行き、取れずに降りること。外せば、また取れること。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn two_leaders_contend_and_the_other_takes_over_when_the_holder_is_cut() {
    let watcher = PgPool::connect(&url()).await.unwrap();
    assert!(
        holders(&watcher, CONTEND_KEY).await.is_empty(),
        "前のテストのロックが残っている"
    );
    let mut a = Leader::new(process_pool().await, CONTEND_KEY);
    let mut b = Leader::new(process_pool().await, CONTEND_KEY);
    let (mut role_a, mut role_b) = (Recorder::default(), Recorder::default());

    assert!(a.try_acquire().await.unwrap());
    assert_eq!(holders(&watcher, CONTEND_KEY).await.len(), 1);
    // 他が持っている間は、取りに行っても何も呼ばない（降りたのでもない）。取りに行った接続は束へ返さない。
    b.check(&mut role_b).await;
    assert!(!b.holds());
    assert!(role_b.take().is_empty());
    assert!(!b.try_acquire().await.unwrap());
    assert_eq!(holders(&watcher, CONTEND_KEY).await.len(), 1);
    // 生きていれば何も呼ばない。
    a.check(&mut role_a).await;
    assert!(a.holds());
    assert!(role_a.take().is_empty());

    // a の接続を Postgres 側で切る（ロックは Postgres が外す）。
    cut_the_holder(&watcher, CONTEND_KEY).await;
    // 持っていなかった側が引き継ぐ。
    b.check(&mut role_b).await;
    assert!(b.holds(), "引き継がない");
    assert_eq!(role_b.take(), ["took_over"]);
    // 切れた側は、先に「失った」を受け、取り直しに失敗して降りる。
    a.check(&mut role_a).await;
    assert!(!a.holds(), "切れた接続のまま担当を名乗っている");
    assert_eq!(role_a.take(), ["lost", "taken_by_other"]);

    // 外せば、また取れる（外すときは何も知らせない）。
    b.release(&mut role_b).await;
    assert!(!b.holds());
    assert!(role_b.take().is_empty());
    assert!(
        holders(&watcher, CONTEND_KEY).await.is_empty(),
        "外したのにロックが残っている"
    );
    a.check(&mut role_a).await;
    assert!(a.holds(), "空いたロックを取らない");
    assert_eq!(role_a.take(), ["took_over"]);
    a.release(&mut role_a).await;
    assert!(holders(&watcher, CONTEND_KEY).await.is_empty());
}

/// 持っている側の接続を切っても、ほかに誰もいなければ、同じ側が「失った」→「取り直した」の順で担当に戻ること。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_holder_regains_the_lock_when_no_one_else_wants_it() {
    let watcher = PgPool::connect(&url()).await.unwrap();
    assert!(
        holders(&watcher, REGAIN_KEY).await.is_empty(),
        "前のテストのロックが残っている"
    );
    let mut leader = Leader::new(process_pool().await, REGAIN_KEY);
    let mut role = Recorder::default();
    // 持っていなければ、見張りが取りに行く。
    leader.check(&mut role).await;
    assert!(leader.holds());
    assert_eq!(role.take(), ["took_over"]);
    let before = holders(&watcher, REGAIN_KEY).await;
    assert_eq!(before.len(), 1);

    cut_the_holder(&watcher, REGAIN_KEY).await;
    leader.check(&mut role).await;
    assert!(leader.holds(), "取り直さない");
    assert_eq!(role.take(), ["lost", "regained"]);
    // 取り直したのは、別の（新しい）接続。
    let after = holders(&watcher, REGAIN_KEY).await;
    assert_eq!(after.len(), 1);
    assert_ne!(after, before);

    leader.release(&mut role).await;
    assert!(role.take().is_empty());
    assert!(holders(&watcher, REGAIN_KEY).await.is_empty());
}
