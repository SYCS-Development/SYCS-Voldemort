//! 同じ仕事を受け持てるプロセスが何台あっても、担当を 1 つに決める（leader の選び方）。Postgres の session の advisory
//! lock を使う。もとは公開サイト（`apps/web` の `background.rs`。Python の `webapp/app.py` の `_SchedulerDuty`・
//! `_try_acquire_scheduler_lock`・`_release_scheduler_lock`・`_scheduler_lock_alive`・`_discard_scheduler_lock_conn`）に
//! あった。同じアプリを何台も動かせる形（k3s で複数のノード）へ移すときに、Bot・管理画面・配信も使えるように、ここへ
//! 外へ出した。**何を受け持つかは知らない。** 鍵と、取れたとき・失ったときにすることを [`Role`] で渡す。
//!
//! 仕組み:
//!
//! - 担当は、鍵（`i64`。仕事ごとに決めて変えない）の advisory lock を `pg_try_advisory_lock` で取れたプロセスだけ
//!   （待たない）。取った接続を持ち続けている間だけ、ロックが効く（接続が切れると Postgres が外す）
//! - 見張り（[`Leader::check`]。呼ぶ側が一定の間隔で呼ぶ）: 持っているなら接続が生きているか（`SELECT 1`。30 秒で
//!   見切る）を確かめる。切れていたら **先に [`Role::on_lost`] を呼び**（ここで仕事を止める）、接続を束へ返さずに
//!   閉じて取り直す。持っていなければ取りに行く（引き継ぎ）。取れたら [`Role::on_acquired`]
//! - 外す（[`Leader::release`]）: `pg_advisory_unlock` して、接続を束へ返さずに閉じる
//!
//! ロックを取りに行った接続・持っていた接続は、どこで落としても束へ返さずに閉じる（`close_on_drop`）。ロックを抱えた
//! まま、別の要求に使い回されないように。
//!
//! 担当の入れ替わりに、仕事が 2 つ同時に走らないこと: 切れたのに気づいたら、取り直しに行く前に仕事を止める（止めずに
//! 取り直しへ進むと、取り直しに失敗した〔＝他が引き継いだ〕ときに 2 つが同時に走る）。ただし、切れてから気づくまで
//! （見張りの間隔）は、切れた側も仕事を続けている。

use std::time::Duration;

use sqlx::pool::PoolConnection;
use sqlx::{PgPool, Postgres};
use tracing::{debug, info, warn};

/// ロックを取りに行く（待たない）。
pub const TRY_LOCK_SQL: &str = "SELECT pg_try_advisory_lock($1)";
/// ロックを外す。
pub const UNLOCK_SQL: &str = "SELECT pg_advisory_unlock($1)";
/// 接続が生きているか。
const ALIVE_SQL: &str = "SELECT 1";
/// `SELECT 1` を待つ上限。答えない接続を生きているとみなすと、Postgres 側でロックが外れて他が引き継いだあとも、
/// こちらが担当を名乗り続ける。
const ALIVE_TIMEOUT: Duration = Duration::from_secs(30);
/// 接続を閉じるのを待つ上限（切れた接続で待ち続けない）。
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// ロックを取りに行く。取れたらその接続（持ち続ける）、取れなければ `None`。
///
/// 取った接続は、どこで落としても束へ返さずに閉じる（`close_on_drop`）。
pub async fn try_lock(
    pool: &PgPool,
    key: i64,
) -> Result<Option<PoolConnection<Postgres>>, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    conn.close_on_drop();
    let acquired: bool = sqlx::query_scalar(TRY_LOCK_SQL)
        .bind(key)
        .fetch_one(&mut *conn)
        .await?;
    Ok(acquired.then_some(conn))
}

/// 見張り（[`Leader::check`]）で担当になったのが、取り直しか引き継ぎか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gained {
    /// 持っていた接続が切れていて、取り直した。
    Regained,
    /// 持っていなかったところから取った（持っていた他のプロセスが離した・起動のときに取れなかった）。
    TookOver,
}

/// 見張りと外すときに起きた、担当の状態を変えないこと（ログに残すためのもの）。
#[derive(Debug)]
pub enum Note<'a> {
    /// ロックを取りに行けなかった（DB に届かない など）。次の見張りでまた試す。
    AcquireFailed(&'a sqlx::Error),
    /// 持っていた接続が切れていて、取り直せなかった（他のプロセスが持っている）。担当を降りた。
    TakenByOther,
    /// 切れた（外した）接続を閉じるのに失敗した（もう使わない）。
    CloseFailed(&'a sqlx::Error),
    /// 切れた（外した）接続を閉じるのに時間がかかりすぎた（もう使わない）。
    CloseTimedOut,
    /// ロックを外すのに失敗した（DB が誤りを返した）。
    UnlockFailed(&'a dyn sqlx::error::DatabaseError),
    /// ロックを外そうとしたら、接続はもう切れていた（session の advisory lock は、セッションが終わった時点で Postgres
    /// が外している）。
    AlreadyGone(&'a sqlx::Error),
}

/// 担当になったとき・降りたときにすること。[`Leader`] が呼ぶ。
pub trait Role {
    /// 見張りで担当になった（仕事を始める）。起動のときに [`Leader::try_acquire`] で取れたときは呼ばない（そのときに
    /// することは、呼ぶ側が決める）。
    fn on_acquired(&mut self, gained: Gained);

    /// 持っていた接続が切れていた（仕事を止める）。取り直しに行く**前に**呼ぶ。
    fn on_lost(&mut self);

    /// 担当の状態を変えないこと（ログ）。既定は、`sycs_core::leader` の名前で書く。
    fn on_note(&mut self, note: Note<'_>) {
        log_note(&note);
    }
}

/// [`Role::on_note`] の既定（どの仕事のものかを書かない、共通の文）。
pub fn log_note(note: &Note<'_>) {
    match note {
        Note::AcquireFailed(e) => {
            warn!("担当のロックを取りに行けなかった（次の見張りでまた試す）: {e}")
        }
        Note::TakenByOther => {
            info!("担当のロックは他のプロセスが持っている。このプロセスは担当を降りる。")
        }
        Note::CloseFailed(e) => debug!("切れたロック用接続を捨てるときに失敗した（{e}）"),
        Note::CloseTimedOut => debug!("切れたロック用接続を捨てるのに時間がかかりすぎた"),
        Note::UnlockFailed(e) => warn!(
            "担当のロックを外せなかった（接続を閉じるので、ロックは Postgres 側で外れる）: {e}"
        ),
        Note::AlreadyGone(e) => info!(
            "担当のロックを持つ接続は既に切れていた（ロックは Postgres 側で外れている）。（{e}）"
        ),
    }
}

/// 1 つの鍵について、このプロセスが担当か（ロックを持つ接続）。
pub struct Leader {
    pool: PgPool,
    key: i64,
    lock: Option<PoolConnection<Postgres>>,
}

impl std::fmt::Debug for Leader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Leader")
            .field("key", &self.key)
            .field("holds", &self.holds())
            .finish_non_exhaustive()
    }
}

impl Leader {
    /// 担当ではない状態で作る（まだ取りに行かない）。
    pub fn new(pool: PgPool, key: i64) -> Self {
        Self {
            pool,
            key,
            lock: None,
        }
    }

    /// 鍵。
    pub fn key(&self) -> i64 {
        self.key
    }

    /// ロックを持っているか。
    pub fn holds(&self) -> bool {
        self.lock.is_some()
    }

    /// ロックを取りに行き、取れたら持つ（取れたか）。[`Role`] は呼ばない（起動のときに使う）。
    pub async fn try_acquire(&mut self) -> Result<bool, sqlx::Error> {
        let conn = try_lock(&self.pool, self.key).await?;
        let acquired = conn.is_some();
        if conn.is_some() {
            self.lock = conn;
        }
        Ok(acquired)
    }

    /// ロックを持つ接続が、まだ生きているか。
    async fn alive(&mut self) -> bool {
        let Some(conn) = self.lock.as_mut() else {
            return false;
        };
        let alive = sqlx::query(ALIVE_SQL).execute(&mut **conn);
        matches!(tokio::time::timeout(ALIVE_TIMEOUT, alive).await, Ok(Ok(_)))
    }

    /// ロックを持つ接続を、束へ返さずに捨てる。
    async fn discard(&mut self, role: &mut impl Role) {
        if let Some(conn) = self.lock.take() {
            close(conn, role).await;
        }
    }

    /// 持っているなら生きているかを確かめ、持っていないなら取りに行く（モジュールの説明の「見張り」）。
    ///
    /// **持っていたのに接続が切れていたら、取り直しに行く前に [`Role::on_lost`] を呼ぶ。** 担当になったら
    /// [`Role::on_acquired`]。生きていれば何も呼ばない。
    pub async fn check(&mut self, role: &mut impl Role) {
        let was_holding = if self.lock.is_some() {
            if self.alive().await {
                return;
            }
            role.on_lost();
            self.discard(role).await;
            true
        } else {
            false
        };
        let acquired = match self.try_acquire().await {
            Ok(acquired) => acquired,
            Err(e) => {
                // DB が落ちている間はここへ来る。次の見張りでまた試す。
                role.on_note(Note::AcquireFailed(&e));
                return;
            }
        };
        if !acquired {
            if was_holding {
                role.on_note(Note::TakenByOther);
            }
            return;
        }
        role.on_acquired(if was_holding {
            Gained::Regained
        } else {
            Gained::TookOver
        });
    }

    /// ロックを外して接続を閉じる（持っていなければ何もしない。失敗しても外へ出さず、[`Role::on_note`] に渡す）。
    /// 仕事は止めない（止めてから呼ぶこと）。
    pub async fn release(&mut self, role: &mut impl Role) {
        let Some(mut conn) = self.lock.take() else {
            return;
        };
        let unlock: Result<bool, sqlx::Error> = sqlx::query_scalar(UNLOCK_SQL)
            .bind(self.key)
            .fetch_one(&mut *conn)
            .await;
        match unlock {
            Ok(_) => {}
            Err(sqlx::Error::Database(e)) => role.on_note(Note::UnlockFailed(&*e)),
            Err(e) => role.on_note(Note::AlreadyGone(&e)),
        }
        close(conn, role).await;
    }
}

/// 接続を閉じる（束へ返さない。閉じられなくても、もう使わない）。
async fn close(conn: PoolConnection<Postgres>, role: &mut impl Role) {
    match tokio::time::timeout(CLOSE_TIMEOUT, conn.close()).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => role.on_note(Note::CloseFailed(&e)),
        Err(_) => role.on_note(Note::CloseTimedOut),
    }
}

#[cfg(test)]
mod tests {
    use sqlx::postgres::PgPoolOptions;

    use super::*;

    /// 何が呼ばれたかを控える担当。
    #[derive(Default)]
    struct Recorder {
        events: Vec<&'static str>,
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

    /// 取り方と外し方が、Web が Python の頃から使っているもの（session の advisory lock）と同じこと。違うと、入れ替えの
    /// 間に古い版と新しい版の両方が担当になる。
    #[test]
    fn the_lock_statements_are_fixed() {
        assert_eq!(TRY_LOCK_SQL, "SELECT pg_try_advisory_lock($1)");
        assert_eq!(UNLOCK_SQL, "SELECT pg_advisory_unlock($1)");
        assert_eq!(ALIVE_SQL, "SELECT 1");
        assert_eq!(ALIVE_TIMEOUT, Duration::from_secs(30));
    }

    /// Postgres に届かなくても、見張りは落ちずに「担当ではない」のまま（取りに行けなかったことだけを知らせ、
    /// 担当になった・降りたは呼ばない）。持っていなければ、外しても何も呼ばない。
    #[tokio::test]
    async fn an_unreachable_database_leaves_the_leader_alone() {
        let pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(500))
            .connect_lazy("postgresql://fixture:fixture@127.0.0.1:9/fixture")
            .unwrap();
        let mut leader = Leader::new(pool, 42);
        let mut role = Recorder::default();
        leader.check(&mut role).await;
        assert!(!leader.holds());
        assert_eq!(leader.key(), 42);
        assert_eq!(role.events, ["acquire_failed"]);
        assert!(leader.try_acquire().await.is_err());
        leader.release(&mut role).await;
        assert_eq!(role.events, ["acquire_failed"]);
    }
}
