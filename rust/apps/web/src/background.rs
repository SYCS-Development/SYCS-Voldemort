//! 背景の処理の担当（advisory lock・見張り・引き継ぎ）と、起動と終わりの順。Python の `webapp/app.py` の
//! `lifespan`・`_SchedulerDuty`・`_try_acquire_scheduler_lock`・`_release_scheduler_lock`・`_scheduler_lock_alive`・
//! `_discard_scheduler_lock_conn`・`_watch_scheduler_lock`。計画の 1.1 と 10.。
//!
//! 定期の仕事を受け持つのは、Postgres の session の advisory lock（鍵 [`SCHEDULER_ADVISORY_LOCK_KEY`]。Python と同じ鍵）を
//! 取れたプロセスだけ。切り替えの間に Python の Web と Rust の Web が同時に動いても、定期の仕事は片方だけになる
//! （MetalpriceAPI の無料枠〔月 100 回〕を倍に使わない）。取った接続を持ち続けている間だけ、ロックが効く。
//!
//! 起動（[`Background::start`]。要求は待たずに受ける。11. の 6）:
//!
//! 1. `WEB_SCHEDULER_ENABLED` が偽なら、表を揃える（下の 2.）だけ。定期の仕事は持たず、ロックも取りに行かない
//!    （Python の lifespan も、`init_db()` は `WEB_SCHEDULER_ENABLED` に関係なく呼ぶ）
//! 2. 表を揃える（[`crate::db::startup_schema_check`]。空の DB なら `0005` の形の表を作る。`0005` でなく、作ることも
//!    できなければ、見張りの間隔で確かめ直す。Python は移行が流せなければ起動しない）
//! 3. ロックを取りに行く。取れたら起動時の仕事（[`crate::jobs::run_startup_jobs`]）を走らせてからスケジューラを
//!    動かす。取れなければ何もしない
//! 4. 見張り（`WEB_SCHEDULER_LOCK_CHECK_SECONDS` ごと。[`Duty::check`]）: 持っているなら接続が生きているか
//!    （`SELECT 1`）を確かめ、切れていたら**先にスケジューラを止め**、接続を束へ返さずに閉じて取り直す。持って
//!    いなければ取りに行く（引き継ぎ）。取り直した・引き継いだときは起動時の仕事を走らせない
//!
//! 終わり（[`Background::shutdown`]）: 見張りを止める → スケジューラを止める（走っている仕事も止まる）→ ロックを外す。
//!
//! Python と変えたところ:
//!
//! - 起動のときにロックを取りに行けなくても（DB が落ちている）、Web は止めない（見張りが取りに行き続ける）
//! - ロックを持つ接続の `SELECT 1` に 30 秒の上限を付けた（Python は待ち続ける。答えない接続を生きているとみなすと、
//!   Postgres 側でロックが外れて他が引き継いだあとも、こちらが担当を名乗り続ける）
//! - ロックを取れなかった接続と、外した接続は、束へ返さずに閉じる（Python は返す。外したあとなので害は無いが、
//!   外せなかったときに、ロックを抱えたまま別の要求に使い回されないように）
//! - 止めるとき、走りかけの見張りの確かめも止める（Python は見張りのタスクごと cancel するので、同じ）

use std::sync::Arc;
use std::time::Duration;

use sqlx::pool::PoolConnection;
use sqlx::{PgPool, Postgres};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{debug, error, info, warn};

use crate::clock::Clock;
use crate::db;
use crate::jobs::{Duties, JobsConfig, job_specs, run_startup_jobs, scheduled_jobs};
use crate::scheduler::{Scheduler, now_jst};

/// 定期の仕事を受け持つ advisory lock の鍵。Python の `SCHEDULER_ADVISORY_LOCK_KEY`。
pub const SCHEDULER_ADVISORY_LOCK_KEY: i64 = 721_045_501;

/// ロックを取りに行く（`pg_try_advisory_lock`。待たない）。
const TRY_LOCK_SQL: &str = "SELECT pg_try_advisory_lock($1)";
/// ロックを外す。
const UNLOCK_SQL: &str = "SELECT pg_advisory_unlock($1)";
/// 接続が生きているか。
const ALIVE_SQL: &str = "SELECT 1";
/// `SELECT 1` を待つ上限（モジュールの説明の「変えたところ」）。
const ALIVE_TIMEOUT: Duration = Duration::from_secs(30);
/// 接続を閉じるのを待つ上限（切れた接続で待ち続けない）。
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// スケジューラを作って動かすもの（Python の `_build_scheduler()` と `start()`）。
pub type SchedulerFactory = Arc<dyn Fn() -> Scheduler + Send + Sync>;

/// ロックを取りに行く（Python の `_try_acquire_scheduler_lock`）。取れたらその接続（持ち続ける）、取れなければ `None`。
///
/// 取った接続は、どこで落としても束へ返さずに閉じる（`close_on_drop`。ロックを抱えたまま別の要求に使い回されない）。
pub async fn try_acquire_lock(
    pool: &PgPool,
) -> Result<Option<PoolConnection<Postgres>>, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    conn.close_on_drop();
    let acquired: bool = sqlx::query_scalar(TRY_LOCK_SQL)
        .bind(SCHEDULER_ADVISORY_LOCK_KEY)
        .fetch_one(&mut *conn)
        .await?;
    Ok(acquired.then_some(conn))
}

/// 接続を閉じる（束へ返さない。Python の `invalidate()`。閉じられなくても、もう使わない）。
async fn close(conn: PoolConnection<Postgres>) {
    match tokio::time::timeout(CLOSE_TIMEOUT, conn.close()).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => debug!("[WEB] 切れたロック用接続を捨てるときに失敗した（{e}）"),
        Err(_) => debug!("[WEB] 切れたロック用接続を捨てるのに時間がかかりすぎた"),
    }
}

/// このプロセスが定期の仕事の担当かどうかと、担当ならそのスケジューラ（Python の `_SchedulerDuty`）。
pub struct Duty {
    pool: PgPool,
    lock: Option<PoolConnection<Postgres>>,
    scheduler: Option<Scheduler>,
    build: SchedulerFactory,
}

impl std::fmt::Debug for Duty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Duty")
            .field("holds_lock", &self.holds_lock())
            .field("scheduler_running", &self.scheduler_running())
            .finish_non_exhaustive()
    }
}

impl Duty {
    /// 担当ではない状態で作る。
    pub fn new(pool: PgPool, build: SchedulerFactory) -> Self {
        Self {
            pool,
            lock: None,
            scheduler: None,
            build,
        }
    }

    /// ロックを持っているか。
    pub fn holds_lock(&self) -> bool {
        self.lock.is_some()
    }

    /// スケジューラが動いているか。
    pub fn scheduler_running(&self) -> bool {
        self.scheduler.is_some()
    }

    /// ロックを取りに行き、取れたら持つ（取れたか）。
    pub async fn try_acquire(&mut self) -> Result<bool, sqlx::Error> {
        let conn = try_acquire_lock(&self.pool).await?;
        let acquired = conn.is_some();
        if conn.is_some() {
            self.lock = conn;
        }
        Ok(acquired)
    }

    /// 定期の仕事を登録して動かす。
    pub fn start_scheduler(&mut self) {
        self.scheduler = Some((self.build)());
    }

    /// 動いていれば止める（走っている仕事も止める）。
    pub fn stop_scheduler(&mut self) {
        if let Some(scheduler) = self.scheduler.take() {
            scheduler.shutdown();
        }
    }

    /// ロックを持つ接続が、まだ生きているか（Python の `_scheduler_lock_alive`）。
    async fn lock_alive(&mut self) -> bool {
        let Some(conn) = self.lock.as_mut() else {
            return false;
        };
        let alive = sqlx::query(ALIVE_SQL).execute(&mut **conn);
        matches!(tokio::time::timeout(ALIVE_TIMEOUT, alive).await, Ok(Ok(_)))
    }

    /// ロックを持つ接続を、束へ返さずに捨てる（Python の `_discard_scheduler_lock_conn`）。
    async fn discard_lock(&mut self) {
        if let Some(conn) = self.lock.take() {
            close(conn).await;
        }
    }

    /// 持っているなら生きているかを確かめ、持っていないなら取りに行く（Python の `_SchedulerDuty.check`）。
    ///
    /// **持っていたのに接続が切れていたら、先にスケジューラを止める。** 止めずに取り直しへ進むと、取り直しに失敗した
    /// （＝他が引き継いだ）ときに 2 つが同時に日次の仕事を走らせる。取り直した・引き継いだときに起動時の仕事は
    /// 走らせない（担当の入れ替わりのたびに走らせると、同じ日の取得が重なる）。
    pub async fn check(&mut self) {
        let was_holding = if self.lock.is_some() {
            if self.lock_alive().await {
                return;
            }
            warn!(
                "[WEB] スケジューラのロックを持っていた DB 接続が切れていた。スケジューラを止めて取り直す（切れていた間に他のワーカーが引き継いでいる可能性がある）。"
            );
            self.stop_scheduler();
            self.discard_lock().await;
            true
        } else {
            false
        };
        let acquired = match self.try_acquire().await {
            Ok(acquired) => acquired,
            Err(e) => {
                // DB が落ちている間はここへ来る。次の見張りでまた試す。
                warn!("[WEB] スケジューラのロックを取りに行けなかった: {e}");
                return;
            }
        };
        if !acquired {
            if was_holding {
                warn!(
                    "[WEB] スケジューラのロックは他のワーカーが持っている。このワーカーは担当を降りる。"
                );
            }
            return;
        }
        self.start_scheduler();
        warn!(
            "[WEB] スケジューラのロックを{}。定期ジョブの担当になった（起動時ジョブは走らせない）。",
            if was_holding {
                "取り直した"
            } else {
                "引き継いだ"
            }
        );
    }

    /// ロックを外して接続を閉じる（Python の `_release_scheduler_lock`。持っていなければ何もしない。失敗しても外へ
    /// 出さない）。
    pub async fn release(&mut self) {
        let Some(mut conn) = self.lock.take() else {
            return;
        };
        let unlock: Result<bool, sqlx::Error> = sqlx::query_scalar(UNLOCK_SQL)
            .bind(SCHEDULER_ADVISORY_LOCK_KEY)
            .fetch_one(&mut *conn)
            .await;
        match unlock {
            Ok(_) => {}
            Err(sqlx::Error::Database(e)) => {
                error!("[WEB] スケジューラのadvisory lock解放に失敗した。（{e}）");
            }
            // 接続がもう切れていた。session の advisory lock は、セッションが終わった時点で Postgres が外している。
            Err(e) => info!(
                "[WEB] スケジューラのロックを持つ接続は既に切れていた（ロックは Postgres 側で外れている）。（{e}）"
            ),
        }
        close(conn).await;
    }
}

/// 背景の処理（起動時の仕事・スケジューラ・ロックの見張り）。[`Background::shutdown`] で順に止める。
#[derive(Debug)]
pub struct Background {
    duty: Arc<Mutex<Duty>>,
    task: Option<JoinHandle<()>>,
}

impl Background {
    /// 始める（モジュールの説明の「起動」。要求は待たずに受けるので、ここは待たない）。
    pub fn start(
        pool: PgPool,
        duties: Arc<dyn Duties>,
        config: JobsConfig,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let build: SchedulerFactory = {
            let duties = Arc::clone(&duties);
            let config = config.clone();
            Arc::new(move || {
                // 間隔の仕事の始まりは、スケジューラを作った時刻（Python は `_build_scheduler` で IntervalTrigger を
                // 作った時刻）。
                let created = now_jst(clock.as_ref());
                let specs = job_specs(&duties, scheduled_jobs(&config, created));
                Scheduler::start(specs, Arc::clone(&clock))
            })
        };
        let duty = Arc::new(Mutex::new(Duty::new(pool.clone(), build)));
        let interval = Duration::from_secs(config.lock_check_seconds);
        let task = if config.scheduler_enabled {
            Some(tokio::spawn(run(pool, Arc::clone(&duty), duties, config)))
        } else {
            info!("WEB_SCHEDULER_ENABLED=false: startup jobs and scheduler are disabled");
            // 定期の仕事を持たないプロセスでも、表は揃える（Python の lifespan は、WEB_SCHEDULER_ENABLED に関係なく
            // `init_db()` を呼ぶ）。揃えないと、定期の仕事を止めた 1 台だけの構成で、空の DB に表ができない。
            Some(tokio::spawn(wait_for_schema(pool, interval)))
        };
        Self { duty, task }
    }

    /// いまロックを持っているか・スケジューラが動いているか（テストとログ用）。
    pub async fn status(&self) -> (bool, bool) {
        let duty = self.duty.lock().await;
        (duty.holds_lock(), duty.scheduler_running())
    }

    /// 止める（Python の lifespan の後始末の順: 見張り → スケジューラ → ロック）。
    pub async fn shutdown(mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
        let mut duty = self.duty.lock().await;
        duty.stop_scheduler();
        duty.release().await;
    }
}

/// 表が揃うまで待つ（[`db::startup_schema_check`]。空の DB なら作る。版が違う・読めない間は、`interval` ごとに確かめ
/// 直す）。Python の lifespan の `await init_db()`（定期の仕事を持つかに関係なく、どのプロセスも起動のときに通る）。
async fn wait_for_schema(pool: PgPool, interval: Duration) {
    while !db::startup_schema_check(&pool).await {
        tokio::time::sleep(interval).await;
    }
}

/// 起動から見張りまで（Python の lifespan の前半と `_watch_scheduler_lock`）。
async fn run(pool: PgPool, duty: Arc<Mutex<Duty>>, duties: Arc<dyn Duties>, config: JobsConfig) {
    let interval = Duration::from_secs(config.lock_check_seconds);
    // 表を揃えてから（空の DB なら作る。版が違う・読めない間は、見張りの間隔で確かめ直す）。
    wait_for_schema(pool, interval).await;
    let acquired = {
        let mut duty = duty.lock().await;
        match duty.try_acquire().await {
            Ok(acquired) => acquired,
            Err(e) => {
                warn!("[WEB] スケジューラのロックを取りに行けなかった: {e}");
                false
            }
        }
    };
    if acquired {
        run_startup_jobs(duties.as_ref(), &config).await;
        duty.lock().await.start_scheduler();
        info!("WEB_SCHEDULER_ENABLED=true: background scheduler started (advisory lock acquired)");
    } else {
        info!(
            "WEB_SCHEDULER_ENABLED=true だが他プロセスが定期ジョブのadvisory lockを保持しているため、このワーカーではスケジューラを起動しない。"
        );
    }
    watch(duty, interval).await;
}

/// 落とされたら、中の仕事も止める。[`watch`] が 1 回の確かめを別の仕事として走らせている（panic を受け止めるため）ので、
/// 見張りを止めただけでは、走りかけの確かめが残る。残った確かめは担当の錠を持ったまま DB を待ち続け（Postgres が
/// 止まっていると、束の待ち時間いっぱい）、[`Background::shutdown`] がその錠を待つことになる。
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// 一定の間隔で [`Duty::check`] を呼び続ける（Python の `_watch_scheduler_lock`）。1 回の確かめが落ちても（panic でも）
/// 見張りは続ける（ここが止まると、ロックを失ったプロセスが担当を名乗り続ける元の状態へ黙って戻る）。
///
/// 見張りが止められたら（[`Background::shutdown`]）、走りかけの確かめも止める（[`AbortOnDrop`]）。確かめは、どこで
/// 止めても担当の状態を壊さない: 取りに行く途中の接続は、束へ返らずに閉じる（[`try_acquire_lock`] の
/// `close_on_drop`）。
async fn watch(duty: Arc<Mutex<Duty>>, interval: Duration) {
    loop {
        tokio::time::sleep(interval).await;
        let duty = Arc::clone(&duty);
        let mut check = AbortOnDrop(tokio::spawn(async move { duty.lock().await.check().await }));
        let checked = (&mut check.0).await;
        if let Err(e) = checked
            && e.is_panic()
        {
            error!("[WEB] スケジューラのロックの見張りで想定外の失敗: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use sqlx::postgres::PgPoolOptions;

    use super::*;

    /// 鍵が Python と同じこと（違うと、切り替えの間に Python と Rust の両方が定期の仕事を走らせる）。
    #[test]
    fn the_lock_key_is_pythons() {
        let app = include_str!("../../../../webapp/app.py");
        assert!(app.contains(&format!(
            "SCHEDULER_ADVISORY_LOCK_KEY = {SCHEDULER_ADVISORY_LOCK_KEY}\n"
        )));
        assert!(app.contains("text(\"SELECT pg_try_advisory_lock(:key)\")"));
        assert!(app.contains("text(\"SELECT pg_advisory_unlock(:key)\")"));
    }

    /// Postgres に届かなくても、見張りは落ちずに「担当ではない」のまま（次の見張りでまた試す）。
    #[tokio::test]
    async fn an_unreachable_database_leaves_the_duty_alone() {
        let pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(500))
            .connect_lazy("postgresql://fixture:fixture@127.0.0.1:9/fixture")
            .unwrap();
        let built = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&built);
        let build: SchedulerFactory = Arc::new(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Scheduler::start(Vec::new(), crate::clock::system())
        });
        let mut duty = Duty::new(pool, build);
        duty.check().await;
        assert!(!duty.holds_lock());
        assert!(!duty.scheduler_running());
        assert_eq!(built.load(std::sync::atomic::Ordering::SeqCst), 0);
        duty.release().await;
    }

    /// 止めるとき、走りかけの見張りの確かめ（DB を待っている）を待たない。
    ///
    /// 誰も待ち受けていない口へつなぐと、sqlx は「Postgres が起動している途中」とみなして、束の待ち時間（ここでは
    /// 60 秒）いっぱい、つなぎ直し続ける。そのあいだ確かめは担当の錠を持っている。止めるのがそれを待つと、
    /// コンテナは止める合図から 10 秒で殺される（docker stop）。
    #[tokio::test]
    async fn shutdown_does_not_wait_for_a_check_in_flight() {
        let pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_secs(60))
            .connect_lazy("postgresql://fixture:fixture@127.0.0.1:9/fixture")
            .unwrap();
        let build: SchedulerFactory = Arc::new(|| -> Scheduler {
            panic!("担当になれないはずの例でスケジューラを作ろうとした")
        });
        let duty = Arc::new(Mutex::new(Duty::new(pool, build)));
        let task = tokio::spawn(watch(Arc::clone(&duty), Duration::from_millis(10)));
        // 確かめが走り出して、担当の錠を持つまで待つ。
        let started = std::time::Instant::now();
        while duty.try_lock().is_ok() {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "見張りの確かめが始まらない"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let background = Background {
            duty: Arc::clone(&duty),
            task: Some(task),
        };
        tokio::time::timeout(Duration::from_secs(5), background.shutdown())
            .await
            .expect("止めるのに 5 秒より長くかかった（走りかけの確かめを待っている）");
        // 確かめは止まっている（錠が空いている）。担当にはなっていない。
        let duty = duty
            .try_lock()
            .expect("止めたあとも、確かめが錠を持っている");
        assert!(!duty.holds_lock());
        assert!(!duty.scheduler_running());
    }
}
