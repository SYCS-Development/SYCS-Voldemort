//! 定期の仕事の中身と表。Python の `webapp/app.py` の `collect_daily_snapshot`・`collect_weekly_forecast_cache`・
//! `auto_repair_metalprice_data`・`reconcile_forecast_accuracy_job`・`collect_daily_data`・`_try_db_self_heal`・
//! `_run_startup_jobs`・`_build_scheduler`。計画の 1.1・4.・5.1・6.3。
//!
//! - **仕事の表**（[`scheduled_jobs`]。`_build_scheduler` と同じ 4 本・同じ id・同じ時刻・同じ猶予。どれも
//!   coalesce と max_instances=1）。突き合わせは基準 `scheduler` の `jobs`（本物の `_build_scheduler` が登録したもの）
//!
//!   | id | 時刻（JST） | 猶予 | 中身 |
//!   |---|---|---|---|
//!   | `jst_daily_metal_snapshot_and_forecast` | 0:00 | 3600 秒 | 取り込み → 答え合わせ → 予測 |
//!   | `jst_intraday_forecast_refresh` | `FORECAST_REFRESH_EXTRA_HOURS_JST`（6,12,18）時 `FORECAST_REFRESH_MINUTE_JST`（5）分。空なら無し | 1800 秒 | 予測（必ず作り直す） |
//!   | `jst_daily_top_delta_push_notify` | `PUSH_NOTIFY_HOUR_JST`（11）時 `PUSH_NOTIFY_MINUTE_JST`（0）分 | 7200 秒 | Web Push の日次の配信 |
//!   | `jst_metalprice_auto_repair` | `METAL_AUTO_REPAIR_INTERVAL_MINUTES`（30）分ごと。`METAL_AUTO_REPAIR_ENABLED` が偽なら無し | max(300, 間隔の秒) | 修復 |
//!
//! - **起動時の仕事の順**（[`run_startup_jobs`]）: 取り込み（と答え合わせ・予測）→ 修復 → Web Push の配信（11:00 より
//!   前なら何もしない）→ 起動時のテスト。並べ替えないこと（Python の注のとおり、取り込みより先に配信すると、その日の
//!   ぶんが無い状態で送る）
//! - **DB の誤りでの 1 回の再試行**（[`retry_once`]）: 仕事が DB の誤りで落ち、それが「自己修復で直る見込みのある」
//!   誤りなら、表を揃え直して（Python の `init_db()` と同じく [`crate::schema::ensure`]。`0005` なら読むだけで、空の DB
//!   なら作る）定期の仕事を動かせる版なら 1 回だけやり直す。直らなければその回は諦めてログに残す（次の回に任せる）
//! - **予測を作り直す口**（[`Forecasts`]。W3-6 が差す）と **Web Push を配る口**（[`PushJobs`]。W3-8 が差す）。差して
//!   いないあいだは、その仕事は「まだ無い」とログに出して何もしない
//!
//! 「自己修復で直る見込みのある DB の誤り」（Python の `OperationalError`・`ProgrammingError`）は、Postgres の誤りの番号
//! （SQLSTATE）が 42 で始まるもの（表や列が無い・文の誤り・権限）とした（[`JobError::from_sqlx`]。見立て。Python の
//! SQLAlchemy の asyncpg の写しでは、`ProgrammingError` になるのは `SyntaxOrAccessError`〔42〕で、`OperationalError` に
//! なる asyncpg の誤りは無い。2.0.52 で確かめた。本番の 2.1.9 では確かめていない）。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::PgPool;
use sycs_core::env::Env;
use sycs_web::proxy::python_strip;
use tracing::{error, info, warn};

use crate::app::WebApp;
use crate::dates::iso;
use crate::errors::Crash;
use crate::ingest::{self, PriceSource};
use crate::repair::Repairer;
use crate::scheduler::{
    CronError, CronTrigger, IntervalTrigger, JobFn, JobSpec, Jst, RunFuture, Trigger,
};
use crate::schema;

/// 定期の仕事の失敗（Python の例外の型の名前と `str(exc)`、DB の自己修復で直る見込みがあるか）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobError {
    /// 型の名前（`RuntimeError` など）。
    pub kind: String,
    /// `str(exc)`。
    pub message: String,
    /// Python の `_is_repairable_db_error`（`OperationalError`・`ProgrammingError`）にあたるか。
    pub repairable: bool,
}

impl JobError {
    /// 作る（自己修復の対象にしない）。
    pub fn new(kind: &str, message: impl Into<String>) -> Self {
        Self {
            kind: kind.to_string(),
            message: message.into(),
            repairable: false,
        }
    }

    /// sqlx の失敗から作る。SQLSTATE が 42 で始まる Postgres の誤りだけを、自己修復の対象にする（モジュールの説明）。
    pub fn from_sqlx(error: &sqlx::Error) -> Self {
        let crash = crate::store_pg::crash_of(error);
        let repairable = error
            .as_database_error()
            .and_then(|e| e.code())
            .is_some_and(|code| code.starts_with("42"));
        Self {
            kind: crash.kind,
            message: crash.message,
            repairable,
        }
    }
}

impl From<Crash> for JobError {
    fn from(crash: Crash) -> Self {
        Self::new(&crash.kind, crash.message)
    }
}

impl std::fmt::Display for JobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for JobError {}

/// 口が返す future。
pub type JobFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, JobError>> + Send + 'a>>;

/// 予測を作り直す口（W3-6 が差す。Python の `webapp/forecast_service.py`・`forecast_accuracy_service.py`）。
pub trait Forecasts: Send + Sync {
    /// `load_stored_weekly_forecast(session, days=days)`（保存済みの予測。無ければ `None`）。
    fn load_stored(&self, days: u32) -> JobFuture<'_, Option<Value>>;

    /// `refresh_weekly_forecast_cache(session, horizon_days=horizon_days)`（作り直して保存する）。
    fn refresh(&self, horizon_days: u32) -> JobFuture<'_, ()>;

    /// `reconcile_forecast_accuracy_job` の中身（答え合わせと、その数のログ。再試行は呼ぶ側がする）。
    fn reconcile(&self) -> JobFuture<'_, ()>;
}

/// Web Push を配る口（W3-8 が差す。Python の `dispatch_top_delta_notification`・`_run_startup_test_jobs`）。
pub trait PushJobs: Send + Sync {
    /// 日次の配信（`enforce_schedule_time` が真なら、配る時刻より前は何もしない）。
    fn dispatch_top_delta(&self, enforce_schedule_time: bool) -> JobFuture<'_, ()>;

    /// 起動時のテスト（`STARTUP_TEST_*`。0 時の仕事を走らせるときは `duties` を使う）。
    fn startup_tests<'a>(&'a self, duties: &'a dyn Duties) -> DutyFuture<'a, ()>;
}

/// 仕事の中身の future。
pub type DutyFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// スケジューラと起動時に走らせる仕事の中身（本物は [`Jobs`]。起動の順と担当の入れ替わりのテストは記録係を差す）。
pub trait Duties: Send + Sync {
    /// `collect_daily_data`（取り込み → 答え合わせ → 予測）。
    fn collect_daily_data(
        &self,
        force_snapshot_refresh: bool,
        force_forecast_refresh: bool,
    ) -> DutyFuture<'_, ()>;

    /// `collect_weekly_forecast_cache`（予測。`force_refresh` が偽なら、今日のぶんがあれば作らない）。
    fn collect_weekly_forecast_cache(&self, force_refresh: bool) -> DutyFuture<'_, ()>;

    /// `auto_repair_metalprice_data`（修復）。
    fn auto_repair_metalprice_data(&self, force_forecast_refresh: bool) -> DutyFuture<'_, ()>;

    /// `dispatch_top_delta_notification`（失敗は呼ぶ側がログに残す。Python は例外がそのまま出る）。
    fn dispatch_top_delta_notification(
        &self,
        enforce_schedule_time: bool,
    ) -> DutyFuture<'_, Result<(), JobError>>;

    /// `_run_startup_test_jobs`。
    fn run_startup_test_jobs(&self) -> DutyFuture<'_, ()>;
}

/// 予測の作り直しの時刻の式が読めない（Python は `_build_scheduler` で `ValueError`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobsConfigError(pub String);

impl std::fmt::Display for JobsConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "FORECAST_REFRESH_EXTRA_HOURS_JST が読めません（{}）",
            self.0
        )
    }
}

impl std::error::Error for JobsConfigError {}

/// 定期の仕事の設定。名前・既定・上下限は Python（`webapp/app.py`・`webapp/repair_service.py`）と同じ。
#[derive(Clone, Debug, PartialEq)]
pub struct JobsConfig {
    /// `WEB_SCHEDULER_ENABLED`（既定 真）。偽ならロックも取りに行かない。
    pub scheduler_enabled: bool,
    /// `METAL_AUTO_REPAIR_ENABLED`（既定 真）。
    pub auto_repair_enabled: bool,
    /// `METAL_AUTO_REPAIR_INTERVAL_MINUTES`（既定 30・下限 5）。
    pub auto_repair_interval_minutes: i64,
    /// `METAL_AUTO_REPAIR_FORCE_FORECAST_REFRESH`（既定 偽）。
    pub auto_repair_force_forecast_refresh: bool,
    /// `METAL_REPAIR_RETRY_COOLDOWN_HOURS`（既定 6・下限 1）。
    pub repair_cooldown_hours: i64,
    /// `FORECAST_REFRESH_EXTRA_HOURS_JST`（未設定なら `6,12,18`。`,` で分けて前後の空白を落とし、空を除いた並び）。
    pub forecast_refresh_extra_hours: Vec<String>,
    /// `FORECAST_REFRESH_MINUTE_JST`（既定 5・0〜59）。
    pub forecast_refresh_minute: i64,
    /// 予測の作り直しの時刻（`forecast_refresh_extra_hours` が空なら無し）。
    pub forecast_refresh: Option<CronTrigger>,
    /// `PUSH_NOTIFY_HOUR_JST`（既定 11・0〜23）。
    pub push_notify_hour: i64,
    /// `PUSH_NOTIFY_MINUTE_JST`（既定 0・0〜59）。
    pub push_notify_minute: i64,
    /// `WEB_SCHEDULER_LOCK_CHECK_SECONDS`（既定 60・下限 5）。ロックの見張りの間隔。
    pub lock_check_seconds: u64,
}

impl JobsConfig {
    /// 環境変数の引き方から読む（`FORECAST_REFRESH_EXTRA_HOURS_JST` は、Python の `os.getenv(…, "6,12,18")` と同じく
    /// 空と未設定を区別する。空なら日中の作り直しは無し）。
    pub fn from_lookup<F>(lookup: F) -> Result<Self, JobsConfigError>
    where
        F: Fn(&str) -> Option<String> + Clone + Send + Sync + 'static,
    {
        let env = Env::from_fn(lookup.clone());
        let raw_hours =
            lookup("FORECAST_REFRESH_EXTRA_HOURS_JST").unwrap_or_else(|| "6,12,18".to_string());
        let forecast_refresh_extra_hours: Vec<String> = raw_hours
            .split(',')
            .map(python_strip)
            .filter(|hour| !hour.is_empty())
            .map(str::to_string)
            .collect();
        let forecast_refresh_minute = env.int("FORECAST_REFRESH_MINUTE_JST", 5, Some(0), Some(59));
        let forecast_refresh = if forecast_refresh_extra_hours.is_empty() {
            None
        } else {
            let hours = forecast_refresh_extra_hours.join(",");
            Some(
                CronTrigger::new(&hours, &forecast_refresh_minute.to_string())
                    .map_err(|CronError(message)| JobsConfigError(message))?,
            )
        };
        let lock_check = env.int("WEB_SCHEDULER_LOCK_CHECK_SECONDS", 60, Some(5), None);
        Ok(Self {
            scheduler_enabled: env.boolean("WEB_SCHEDULER_ENABLED", true),
            auto_repair_enabled: env.boolean("METAL_AUTO_REPAIR_ENABLED", true),
            auto_repair_interval_minutes: env.int(
                "METAL_AUTO_REPAIR_INTERVAL_MINUTES",
                30,
                Some(5),
                None,
            ),
            auto_repair_force_forecast_refresh: env
                .boolean("METAL_AUTO_REPAIR_FORCE_FORECAST_REFRESH", false),
            repair_cooldown_hours: env.int("METAL_REPAIR_RETRY_COOLDOWN_HOURS", 6, Some(1), None),
            forecast_refresh_extra_hours,
            forecast_refresh_minute,
            forecast_refresh,
            push_notify_hour: env.int("PUSH_NOTIFY_HOUR_JST", 11, Some(0), Some(23)),
            push_notify_minute: env.int("PUSH_NOTIFY_MINUTE_JST", 0, Some(0), Some(59)),
            lock_check_seconds: u64::try_from(lock_check).unwrap_or(60),
        })
    }

    /// このプロセスの環境変数から読む。
    pub fn from_process() -> Result<Self, JobsConfigError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }
}

/// スケジューラに登録する仕事の中身の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    /// `collect_daily_data()`。
    DailyData,
    /// `collect_weekly_forecast_cache(force_refresh=True)`。
    IntradayForecast,
    /// `dispatch_top_delta_notification()`。
    PushNotify,
    /// `auto_repair_metalprice_data(force_forecast_refresh=…)`。
    AutoRepair {
        /// `METAL_AUTO_REPAIR_FORCE_FORECAST_REFRESH`。
        force_forecast_refresh: bool,
    },
}

/// 登録する仕事 1 本（Python の `scheduler.add_job(…)` の引数。中身はまだ結び付けない）。
#[derive(Clone, Debug, PartialEq)]
pub struct ScheduledJob {
    /// `id`。
    pub id: &'static str,
    /// 呼ぶ関数の名前（Python の関数名。基準の表と比べる）。
    pub func: &'static str,
    /// `kwargs`（無ければ null）。
    pub kwargs: Value,
    /// 時刻。
    pub trigger: Trigger,
    /// `misfire_grace_time`。
    pub misfire_grace_seconds: i64,
    /// `coalesce`（4 本とも真）。
    pub coalesce: bool,
    /// `max_instances`（4 本とも 1）。
    pub max_instances: usize,
    /// 中身。
    pub task: Task,
}

/// Python の `_build_scheduler()` が登録する仕事（`created` は間隔の仕事の始まり。Python は登録したときの時刻）。
pub fn scheduled_jobs(config: &JobsConfig, created: Jst) -> Vec<ScheduledJob> {
    let job = |id: &'static str,
               func: &'static str,
               kwargs: Value,
               trigger: Trigger,
               misfire_grace_seconds: i64,
               task: Task| ScheduledJob {
        id,
        func,
        kwargs,
        trigger,
        misfire_grace_seconds,
        coalesce: true,
        max_instances: 1,
        task,
    };
    let mut jobs = Vec::new();
    let midnight = CronTrigger::new("0", "0").expect("0 時 0 分は読める");
    jobs.push(job(
        "jst_daily_metal_snapshot_and_forecast",
        "collect_daily_data",
        Value::Null,
        Trigger::Cron(midnight),
        3600,
        Task::DailyData,
    ));
    if let Some(trigger) = &config.forecast_refresh {
        jobs.push(job(
            "jst_intraday_forecast_refresh",
            "collect_weekly_forecast_cache",
            json!({"force_refresh": true}),
            Trigger::Cron(trigger.clone()),
            1800,
            Task::IntradayForecast,
        ));
    }
    let push = CronTrigger::new(
        &config.push_notify_hour.to_string(),
        &config.push_notify_minute.to_string(),
    )
    .expect("0〜23 時と 0〜59 分は読める");
    jobs.push(job(
        "jst_daily_top_delta_push_notify",
        "dispatch_top_delta_notification",
        Value::Null,
        Trigger::Cron(push),
        7200,
        Task::PushNotify,
    ));
    if config.auto_repair_enabled {
        let minutes = config.auto_repair_interval_minutes;
        let force = config.auto_repair_force_forecast_refresh;
        jobs.push(job(
            "jst_metalprice_auto_repair",
            "auto_repair_metalprice_data",
            json!({"force_forecast_refresh": force}),
            Trigger::Interval(IntervalTrigger::minutes(minutes, created)),
            300.max(minutes.saturating_mul(60)),
            Task::AutoRepair {
                force_forecast_refresh: force,
            },
        ));
    }
    jobs
}

/// 仕事の表を、中身を結び付けてスケジューラに渡す形にする。
pub fn job_specs(duties: &Arc<dyn Duties>, jobs: Vec<ScheduledJob>) -> Vec<JobSpec> {
    jobs.into_iter()
        .map(|job| {
            let duties = Arc::clone(duties);
            let task = job.task;
            let id = job.id;
            let run: JobFn = Arc::new(move || -> RunFuture {
                let duties = Arc::clone(&duties);
                Box::pin(async move { run_task(duties.as_ref(), task, id).await })
            });
            JobSpec {
                id: job.id.to_string(),
                trigger: job.trigger,
                misfire_grace_seconds: job.misfire_grace_seconds,
                coalesce: job.coalesce,
                max_instances: job.max_instances,
                run,
            }
        })
        .collect()
}

/// 仕事 1 回ぶん（配信の失敗は、APScheduler の「Job raised an exception」と同じくログに残す）。
async fn run_task(duties: &dyn Duties, task: Task, id: &str) {
    match task {
        Task::DailyData => duties.collect_daily_data(false, false).await,
        Task::IntradayForecast => duties.collect_weekly_forecast_cache(true).await,
        Task::PushNotify => {
            if let Err(e) = duties.dispatch_top_delta_notification(false).await {
                error!("Job \"{id}\" raised an exception（{e}）");
            }
        }
        Task::AutoRepair {
            force_forecast_refresh,
        } => {
            duties
                .auto_repair_metalprice_data(force_forecast_refresh)
                .await
        }
    }
}

/// 起動時の仕事（Python の `_run_startup_jobs`。**並べ替えないこと**。モジュールの説明）。
///
/// Python は配信の例外で起動ごと止まる（lifespan から例外が出る）。Rust はログに残して続ける（11. の 6 で起動時の
/// 仕事は裏で回すと決めたので、止めるものが無い）。
pub async fn run_startup_jobs(duties: &dyn Duties, config: &JobsConfig) {
    duties.collect_daily_data(false, false).await;
    if config.auto_repair_enabled {
        duties
            .auto_repair_metalprice_data(config.auto_repair_force_forecast_refresh)
            .await;
    }
    if let Err(e) = duties.dispatch_top_delta_notification(true).await {
        error!("起動時の Web Push の配信に失敗した（{e}）");
    }
    duties.run_startup_test_jobs().await;
}

/// 仕事を 1 回やり、DB の誤りなら `heal`（自己修復）を試して、直ったら 1 回だけやり直す（Python の
/// `for attempt in range(2): … if attempt == 0 and await _try_db_self_heal(…): continue`）。諦めたら `failure` を
/// ログに残して `None`。
pub async fn retry_once<T, F, Fut, H, HFut>(failure: &str, attempt: F, heal: H) -> Option<T>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<T, JobError>>,
    H: Fn(JobError) -> HFut,
    HFut: Future<Output = bool>,
{
    for round in 0..2 {
        match attempt().await {
            Ok(value) => return Some(value),
            Err(e) => {
                if round == 0 && heal(e.clone()).await {
                    continue;
                }
                error!("{failure}（{e}）");
                return None;
            }
        }
    }
    None
}

/// Python の真偽の書き方（ログの `force_refresh=True`）。
fn python_bool(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

/// 本物の仕事の中身（Python の `webapp/app.py` の関数）。
pub struct Jobs {
    app: Arc<WebApp>,
    pool: PgPool,
    prices: Arc<dyn PriceSource>,
    forecasts: Option<Arc<dyn Forecasts>>,
    push: Option<Arc<dyn PushJobs>>,
    repairer: Repairer,
    config: JobsConfig,
}

impl std::fmt::Debug for Jobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jobs")
            .field("config", &self.config)
            .field("forecasts", &self.forecasts.is_some())
            .field("push", &self.push.is_some())
            .finish_non_exhaustive()
    }
}

impl Jobs {
    /// 作る（予測と Web Push の口は、まだ差していない）。
    pub fn new(
        app: Arc<WebApp>,
        pool: PgPool,
        prices: Arc<dyn PriceSource>,
        config: JobsConfig,
    ) -> Self {
        Self {
            repairer: Repairer::new(config.repair_cooldown_hours),
            app,
            pool,
            prices,
            forecasts: None,
            push: None,
            config,
        }
    }

    /// 予測を作り直す口を差す（W3-6）。
    pub fn with_forecasts(mut self, forecasts: Arc<dyn Forecasts>) -> Self {
        self.forecasts = Some(forecasts);
        self
    }

    /// Web Push を配る口を差す（W3-8）。
    pub fn with_push(mut self, push: Arc<dyn PushJobs>) -> Self {
        self.push = Some(push);
        self
    }

    /// 設定。
    pub fn config(&self) -> &JobsConfig {
        &self.config
    }

    /// Python の `_try_db_self_heal`。直る見込みのある DB の誤りなら、表を揃え直し（Python の `init_db()` と同じく
    /// [`schema::ensure`]。`0005` なら読むだけ）、定期の仕事を動かせる版ならやり直してよい。
    async fn self_heal(&self, context: &str, error: &JobError) -> bool {
        if !error.repairable {
            return false;
        }
        warn!("[WEB] {context} failed with DB error. trying self-heal: {error}");
        match schema::ensure(&self.pool).await {
            Ok(setup) if setup.allows_jobs() => true,
            Ok(other) => {
                error!("[WEB] DB self-heal failed at {context}（表の版: {other:?}）");
                false
            }
            Err(e) => {
                error!("[WEB] DB self-heal failed at {context}（{e}）");
                false
            }
        }
    }

    /// 日次の値段を書く（Python の `collect_daily_snapshot`）。書けたら応答のキャッシュを全部捨てる。
    pub async fn collect_daily_snapshot(&self, force_refresh: bool) {
        let done = retry_once(
            "日次価格スナップショット保存に失敗した。",
            || self.snapshot_once(force_refresh),
            |e| async move { self.self_heal("collect_daily_snapshot", &e).await },
        )
        .await;
        if done.is_some() {
            info!(
                "日次価格スナップショットを保存した。force_refresh={}",
                python_bool(force_refresh)
            );
        }
    }

    async fn snapshot_once(&self, force_refresh: bool) -> Result<(), JobError> {
        let today = self.app.clock().today_jst();
        ingest::store_snapshot(&self.pool, self.prices.as_ref(), today, !force_refresh).await?;
        self.app.caches().clear_all().await;
        Ok(())
    }

    /// 予測を作り直して保存する（Python の `collect_weekly_forecast_cache`）。`force_refresh` が偽で、保存済みの
    /// `as_of_date` が今日（JST）なら作らない。作ったら予測のキャッシュを捨てる。
    pub async fn collect_weekly_forecast_cache(&self, force_refresh: bool) {
        let Some(forecasts) = self.forecasts.as_deref() else {
            info!("予測を作り直す口はまだ無い（W3-6 で入る）。7日予測データの更新は何もしない。");
            return;
        };
        retry_once(
            "7日予測データの更新保存に失敗した。",
            || self.forecast_once(forecasts, force_refresh),
            |e| async move { self.self_heal("collect_weekly_forecast_cache", &e).await },
        )
        .await;
    }

    async fn forecast_once(
        &self,
        forecasts: &dyn Forecasts,
        force_refresh: bool,
    ) -> Result<(), JobError> {
        let today = iso(self.app.clock().today_jst());
        if !force_refresh {
            let existing = forecasts.load_stored(7).await?;
            // Python: `if existing_payload and existing_payload.get("as_of_date") == today_iso`（空の辞書は偽）。
            let current = existing
                .as_ref()
                .and_then(Value::as_object)
                .filter(|payload| !payload.is_empty())
                .and_then(|payload| payload.get("as_of_date"))
                .and_then(Value::as_str)
                == Some(today.as_str());
            if current {
                info!("7日予測データは最新のため更新をスキップした。as_of_date={today}");
                return Ok(());
            }
        }
        forecasts.refresh(7).await?;
        self.app.caches().forecast.clear().await;
        info!(
            "7日予測データを更新し、DBに保存した。force_refresh={}",
            python_bool(force_refresh)
        );
        Ok(())
    }

    /// 修復（Python の `auto_repair_metalprice_data`）。終わったら応答のキャッシュを全部捨て、数をログに残す。
    pub async fn auto_repair_metalprice_data(&self, force_forecast_refresh: bool) {
        retry_once(
            "metalprice自動修復に失敗した。",
            || self.repair_once(force_forecast_refresh),
            |e| async move { self.self_heal("auto_repair_metalprice_data", &e).await },
        )
        .await;
    }

    async fn repair_once(&self, force_forecast_refresh: bool) -> Result<(), JobError> {
        let stats = self
            .repairer
            .repair(
                &self.pool,
                self.prices.as_ref(),
                self.forecasts.as_deref(),
                self.app.clock(),
                force_forecast_refresh,
            )
            .await?;
        self.app.caches().clear_all().await;
        info!(
            "metalprice自動修復を実行した。rows_scanned={} rows_fixed={} code_fixed={} delta_fixed={} \
             missing_today_before={} missing_today_after={} forecast_refreshed={} repair_attempted={} \
             repair_skipped_cooldown={}",
            stats.rows_scanned,
            stats.rows_fixed,
            stats.metal_code_fixed,
            stats.delta_fixed,
            stats.missing_today_before,
            stats.missing_today_after,
            stats.forecast_refreshed,
            stats.missing_data_repair_attempted,
            stats.missing_data_repair_skipped_cooldown
        );
        Ok(())
    }

    /// 予測の答え合わせ（Python の `reconcile_forecast_accuracy_job`）。
    pub async fn reconcile_forecast_accuracy_job(&self) {
        let Some(forecasts) = self.forecasts.as_deref() else {
            info!("予測の答え合わせの口はまだ無い（W3-6 で入る）。何もしない。");
            return;
        };
        retry_once(
            "予測精度の答え合わせに失敗した。",
            || forecasts.reconcile(),
            |e| async move { self.self_heal("reconcile_forecast_accuracy_job", &e).await },
        )
        .await;
    }

    /// 0 時の仕事（Python の `collect_daily_data`。取り込み → 答え合わせ → 予測の順を守る）。
    pub async fn collect_daily_data(
        &self,
        force_snapshot_refresh: bool,
        force_forecast_refresh: bool,
    ) {
        self.collect_daily_snapshot(force_snapshot_refresh).await;
        self.reconcile_forecast_accuracy_job().await;
        self.collect_weekly_forecast_cache(force_forecast_refresh)
            .await;
    }

    /// 日次の Web Push の配信（Python の `dispatch_top_delta_notification`。W3-8 の口に任せる）。
    pub async fn dispatch_top_delta_notification(
        &self,
        enforce_schedule_time: bool,
    ) -> Result<(), JobError> {
        match self.push.as_deref() {
            Some(push) => push.dispatch_top_delta(enforce_schedule_time).await,
            None => {
                info!("Web Push を配る口はまだ無い（W3-8 で入る）。日次の配信は何もしない。");
                Ok(())
            }
        }
    }
}

impl Duties for Jobs {
    fn collect_daily_data(
        &self,
        force_snapshot_refresh: bool,
        force_forecast_refresh: bool,
    ) -> DutyFuture<'_, ()> {
        Box::pin(Jobs::collect_daily_data(
            self,
            force_snapshot_refresh,
            force_forecast_refresh,
        ))
    }

    fn collect_weekly_forecast_cache(&self, force_refresh: bool) -> DutyFuture<'_, ()> {
        Box::pin(Jobs::collect_weekly_forecast_cache(self, force_refresh))
    }

    fn auto_repair_metalprice_data(&self, force_forecast_refresh: bool) -> DutyFuture<'_, ()> {
        Box::pin(Jobs::auto_repair_metalprice_data(
            self,
            force_forecast_refresh,
        ))
    }

    fn dispatch_top_delta_notification(
        &self,
        enforce_schedule_time: bool,
    ) -> DutyFuture<'_, Result<(), JobError>> {
        Box::pin(Jobs::dispatch_top_delta_notification(
            self,
            enforce_schedule_time,
        ))
    }

    fn run_startup_test_jobs(&self) -> DutyFuture<'_, ()> {
        Box::pin(async move {
            // 起動時のテスト（STARTUP_TEST_*）は Web Push の口が持つ（W3-8）。差していなければ何もしない。
            if let Some(push) = self.push.as_deref() {
                push.startup_tests(self).await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;

    fn config(pairs: &[(&str, &str)]) -> Result<JobsConfig, JobsConfigError> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        JobsConfig::from_lookup(move |key| map.get(key).cloned())
    }

    /// 既定と上下限が Python の app.py・repair_service.py と同じこと。日中の作り直しの時刻は、空と未設定を区別する。
    #[test]
    fn the_settings_follow_webapp() {
        let defaults = config(&[]).unwrap();
        assert!(defaults.scheduler_enabled);
        assert!(defaults.auto_repair_enabled);
        assert_eq!(defaults.auto_repair_interval_minutes, 30);
        assert!(!defaults.auto_repair_force_forecast_refresh);
        assert_eq!(defaults.repair_cooldown_hours, 6);
        assert_eq!(defaults.forecast_refresh_extra_hours, ["6", "12", "18"]);
        assert_eq!(defaults.forecast_refresh_minute, 5);
        assert!(defaults.forecast_refresh.is_some());
        assert_eq!(
            (defaults.push_notify_hour, defaults.push_notify_minute),
            (11, 0)
        );
        assert_eq!(defaults.lock_check_seconds, 60);
        let empty = config(&[("FORECAST_REFRESH_EXTRA_HOURS_JST", "")]).unwrap();
        assert!(empty.forecast_refresh_extra_hours.is_empty());
        assert!(empty.forecast_refresh.is_none());
        let clamped = config(&[
            ("FORECAST_REFRESH_EXTRA_HOURS_JST", " 3 ,, 15 "),
            ("FORECAST_REFRESH_MINUTE_JST", "75"),
            ("PUSH_NOTIFY_HOUR_JST", "-1"),
            ("METAL_AUTO_REPAIR_INTERVAL_MINUTES", "1"),
            ("METAL_REPAIR_RETRY_COOLDOWN_HOURS", "0"),
            ("WEB_SCHEDULER_LOCK_CHECK_SECONDS", "1"),
            ("WEB_SCHEDULER_ENABLED", "off"),
        ])
        .unwrap();
        assert_eq!(clamped.forecast_refresh_extra_hours, ["3", "15"]);
        assert_eq!(clamped.forecast_refresh_minute, 59);
        assert_eq!(clamped.push_notify_hour, 0);
        assert_eq!(clamped.auto_repair_interval_minutes, 5);
        assert_eq!(clamped.repair_cooldown_hours, 1);
        assert_eq!(clamped.lock_check_seconds, 5);
        assert!(!clamped.scheduler_enabled);
        assert_eq!(
            config(&[("FORECAST_REFRESH_EXTRA_HOURS_JST", "6,25")]),
            Err(JobsConfigError(
                "Error validating expression '25': the last value (25) is higher than the maximum value (23)"
                    .into()
            ))
        );
        let app = include_str!("../../../../webapp/app.py");
        for line in [
            "env_int(\"FORECAST_REFRESH_MINUTE_JST\", 5, minimum=0, maximum=59)",
            "os.getenv(\"FORECAST_REFRESH_EXTRA_HOURS_JST\", \"6,12,18\").split(\",\") if hour.strip()",
            "env_int(\"PUSH_NOTIFY_HOUR_JST\", 11, minimum=0, maximum=23)",
            "env_int(\"PUSH_NOTIFY_MINUTE_JST\", 0, minimum=0, maximum=59)",
            "read_env_bool(\"WEB_SCHEDULER_ENABLED\", True)",
            "read_env_bool(\"METAL_AUTO_REPAIR_ENABLED\", True)",
            "env_int(\"METAL_AUTO_REPAIR_INTERVAL_MINUTES\", 30, minimum=5)",
            "read_env_bool(\"METAL_AUTO_REPAIR_FORCE_FORECAST_REFRESH\", False)",
            "env_int(\"WEB_SCHEDULER_LOCK_CHECK_SECONDS\", 60, minimum=5)",
            "misfire_grace_time=max(300, METAL_AUTO_REPAIR_INTERVAL_MINUTES * 60),",
        ] {
            assert!(app.contains(line), "{line}");
        }
        let repair = include_str!("../../../../webapp/repair_service.py");
        assert!(repair.contains("env_int(\"METAL_REPAIR_RETRY_COOLDOWN_HOURS\", 6, minimum=1)"));
    }

    /// 起動時の仕事の順を控える記録係。
    #[derive(Default)]
    struct Recorder {
        order: Mutex<Vec<String>>,
        push_fails: bool,
    }

    impl Recorder {
        fn note(&self, label: String) {
            self.order.lock().unwrap().push(label);
        }
    }

    impl Duties for Recorder {
        fn collect_daily_data(&self, snapshot: bool, forecast: bool) -> DutyFuture<'_, ()> {
            self.note(format!("collect_daily_data({snapshot}, {forecast})"));
            Box::pin(async {})
        }

        fn collect_weekly_forecast_cache(&self, force: bool) -> DutyFuture<'_, ()> {
            self.note(format!("collect_weekly_forecast_cache({force})"));
            Box::pin(async {})
        }

        fn auto_repair_metalprice_data(&self, force: bool) -> DutyFuture<'_, ()> {
            self.note(format!("auto_repair({force})"));
            Box::pin(async {})
        }

        fn dispatch_top_delta_notification(
            &self,
            enforce: bool,
        ) -> DutyFuture<'_, Result<(), JobError>> {
            self.note(format!("dispatch_push({enforce})"));
            let fails = self.push_fails;
            Box::pin(async move {
                if fails {
                    Err(JobError::new("RuntimeError", "boom"))
                } else {
                    Ok(())
                }
            })
        }

        fn run_startup_test_jobs(&self) -> DutyFuture<'_, ()> {
            self.note("startup_tests".to_string());
            Box::pin(async {})
        }
    }

    /// 起動時の仕事が、取り込み → 修復 → 配信（時刻を守る）→ 起動時のテスト の順で 1 回ずつ走ること
    /// （Python の LifespanShapeTests の順）。修復を止めていれば修復だけ飛ばし、配信が落ちても続けること。
    #[tokio::test]
    async fn the_startup_jobs_run_in_this_order() {
        let recorder = Recorder::default();
        let mut settings = config(&[("METAL_AUTO_REPAIR_FORCE_FORECAST_REFRESH", "yes")]).unwrap();
        run_startup_jobs(&recorder, &settings).await;
        assert_eq!(
            *recorder.order.lock().unwrap(),
            [
                "collect_daily_data(false, false)",
                "auto_repair(true)",
                "dispatch_push(true)",
                "startup_tests"
            ]
        );
        settings.auto_repair_enabled = false;
        let failing = Recorder {
            push_fails: true,
            ..Recorder::default()
        };
        run_startup_jobs(&failing, &settings).await;
        assert_eq!(
            *failing.order.lock().unwrap(),
            [
                "collect_daily_data(false, false)",
                "dispatch_push(true)",
                "startup_tests"
            ]
        );
        let app = include_str!("../../../../webapp/app.py");
        let order = [
            "    await collect_daily_data()\n    if METAL_AUTO_REPAIR_ENABLED:",
            "await auto_repair_metalprice_data(force_forecast_refresh=METAL_AUTO_REPAIR_FORCE_FORECAST_REFRESH)",
            "await dispatch_top_delta_notification(enforce_schedule_time=True)",
            "    await _run_startup_test_jobs()",
        ];
        let mut last = 0;
        for line in order {
            let at = app
                .find(line)
                .unwrap_or_else(|| panic!("{line:?} が app.py に無い"));
            assert!(at > last, "{line:?} の並びが app.py と違う");
            last = at;
        }
    }

    /// 登録した仕事の中身が、Python の登録と同じ関数を同じ引数で呼ぶこと。
    #[tokio::test]
    async fn every_job_calls_its_function() {
        let recorder = Arc::new(Recorder::default());
        let duties: Arc<dyn Duties> = recorder.clone();
        let created = crate::scheduler::now_jst(crate::clock::system().as_ref());
        let settings = config(&[("METAL_AUTO_REPAIR_FORCE_FORECAST_REFRESH", "1")]).unwrap();
        let specs = job_specs(&duties, scheduled_jobs(&settings, created));
        let ids: Vec<&str> = specs.iter().map(|spec| spec.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "jst_daily_metal_snapshot_and_forecast",
                "jst_intraday_forecast_refresh",
                "jst_daily_top_delta_push_notify",
                "jst_metalprice_auto_repair"
            ]
        );
        for spec in &specs {
            assert!(spec.coalesce && spec.max_instances == 1, "{}", spec.id);
            (spec.run)().await;
        }
        assert_eq!(
            *recorder.order.lock().unwrap(),
            [
                "collect_daily_data(false, false)",
                "collect_weekly_forecast_cache(true)",
                "dispatch_push(false)",
                "auto_repair(true)"
            ]
        );
    }

    /// 1 回の再試行: 直る見込みの無い失敗はやり直さない。直る見込みがあって自己修復が通れば 1 回だけやり直す。
    #[tokio::test]
    async fn a_repairable_failure_is_retried_once() {
        let attempts = Mutex::new(0);
        let heals = Mutex::new(Vec::new());
        let run = |outcomes: Vec<Result<u32, JobError>>, healed: bool| {
            *attempts.lock().unwrap() = 0;
            heals.lock().unwrap().clear();
            let outcomes = Mutex::new(outcomes);
            let attempts = &attempts;
            let heals = &heals;
            async move {
                retry_once(
                    "失敗した。",
                    || {
                        *attempts.lock().unwrap() += 1;
                        let next = outcomes.lock().unwrap().remove(0);
                        async move { next }
                    },
                    |e: JobError| {
                        heals.lock().unwrap().push(e.repairable);
                        async move { healed && e.repairable }
                    },
                )
                .await
            }
        };
        let broken = || JobError {
            repairable: true,
            ..JobError::new("DBAPIError", "relation does not exist")
        };
        assert_eq!(run(vec![Ok(1)], true).await, Some(1));
        assert_eq!(
            (*attempts.lock().unwrap(), heals.lock().unwrap().len()),
            (1, 0)
        );
        assert_eq!(run(vec![Err(broken()), Ok(2)], true).await, Some(2));
        assert_eq!(*attempts.lock().unwrap(), 2);
        assert_eq!(run(vec![Err(broken()), Err(broken())], true).await, None);
        assert_eq!(
            (*attempts.lock().unwrap(), heals.lock().unwrap().len()),
            (2, 1)
        );
        assert_eq!(run(vec![Err(broken()), Ok(3)], false).await, None);
        assert_eq!(*attempts.lock().unwrap(), 1);
        let plain = JobError::new("RuntimeError", "すべての金属価格の取得に失敗した。");
        assert_eq!(run(vec![Err(plain), Ok(4)], true).await, None);
        assert_eq!(*attempts.lock().unwrap(), 1);
        let app = include_str!("../../../../webapp/app.py");
        assert!(app.contains("return isinstance(exc, (OperationalError, ProgrammingError))"));
        assert!(app.contains("if attempt == 0 and await _try_db_self_heal(context=\"collect_daily_snapshot\", exc=e):"));
    }
}
