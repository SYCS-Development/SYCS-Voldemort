//! 背景の処理を本物の Postgres で確かめる（どれも `#[ignore]`。CI は Postgres 16 を立てて `--include-ignored` で必ず回す）。
//!
//! - advisory lock の見張りと引き継ぎ（`sycs_webapp::background::Duty`）: 2 つの担当が同じ鍵を取り合い、持っている側の
//!   接続を Postgres 側で切ると、もう片方が引き継ぎ（「引き継いだ」）、切れた側はスケジューラを止めて降りる。外すと、
//!   また取れる。Python の振る舞いは tests の `SchedulerLockWatchTests` が固定している（基準にはしない。計画の 8.2）
//! - 起動と終わりの順（`sycs_webapp::background::Background`）: ロックを取れた側だけが起動時の仕事を順に 1 回走らせて
//!   からスケジューラを動かし、取れなかった側は何もしない。取れた側を止めると、もう片方が引き継ぐ（起動時の仕事は
//!   走らせない）
//! - 仕事の中身（`sycs_webapp::jobs::Jobs`）: 取り込みのあとに応答のキャッシュを全部捨てる、今日の行があれば値段を
//!   取りに行かない、予測は今日のぶんがあれば作らない（作ったら予測のキャッシュだけ捨てる）、修復のあとも捨てる。
//!   DB の誤りのうち自己修復の対象になるのは SQLSTATE が 42 のものだけ
//!
//! advisory lock の鍵はデータベースに 1 つなので、鍵を使うテストは [`SERIAL`] で 1 つずつ回す。

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use sycs_core::metal::PricesByCode;
use sycs_webapp::app::WebApp;
use sycs_webapp::background::{Background, Duty, SCHEDULER_ADVISORY_LOCK_KEY, SchedulerFactory};
use sycs_webapp::clock::{self, FixedClock};
use sycs_webapp::config::Config;
use sycs_webapp::db::{self, SchemaCheck};
use sycs_webapp::ingest::{PriceFuture, PriceSource};
use sycs_webapp::jobs::{Duties, DutyFuture, Forecasts, JobError, JobFuture, Jobs, JobsConfig};
use sycs_webapp::scheduler::Scheduler;
use sycs_webapp::schema::{self, Setup};
use sycs_webapp::shared::SharedCache;

static COUNTER: AtomicU32 = AtomicU32::new(0);
/// advisory lock の鍵を使うテストを 1 つずつ回す。
static SERIAL: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

/// この鍵を持っている Postgres の接続（同じデータベースの中で）。
const HOLDER_SQL: &str = "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted \
    AND classid = 0 AND objid = 721045501 AND objsubid = 1 \
    AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";

fn url() -> String {
    std::env::var("SYCS_TEST_DATABASE_URL")
        .expect("SYCS_TEST_DATABASE_URL が無い（CI では必須。手元では Postgres を立てて渡す）")
}

/// テスト 1 本ぶんの、表と版（0005）のあるスキーマにつないだ接続の束（表は、本番の Web と同じ口で作る）。
async fn isolated_pool(name: &str) -> PgPool {
    let pool = empty_pool(name).await;
    assert_eq!(schema::ensure(&pool).await.unwrap(), Setup::Created);
    pool
}

/// テスト 1 本ぶんの、表の 1 つも無いスキーマにつないだ接続の束。
async fn empty_pool(name: &str) -> PgPool {
    let url = url();
    let schema = format!(
        "t_webbg_{}_{}_{}",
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
    let options: PgConnectOptions = url
        .parse::<PgConnectOptions>()
        .unwrap()
        .options([("search_path", schema.as_str())])
        .application_name(&schema);
    PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .unwrap()
}

/// 何も登録しないスケジューラを作るもの（動いているかだけを見る）。
fn empty_scheduler() -> SchedulerFactory {
    Arc::new(|| Scheduler::start(Vec::new(), clock::system()))
}

/// この鍵を持っている接続（無ければ空）。
async fn holders(pool: &PgPool) -> Vec<i32> {
    sqlx::query_scalar(HOLDER_SQL)
        .fetch_all(pool)
        .await
        .unwrap()
}

/// 条件が成り立つまで待つ（上限 `seconds` 秒。成り立ったか）。
async fn eventually<F, Fut>(seconds: u64, mut condition: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..seconds * 10 {
        if condition().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

/// 持っている側の接続が切れたら、もう片方が引き継ぎ、切れた側はスケジューラを止めて降りること。外せばまた取れること。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_lock_is_taken_over_when_the_holder_is_cut() {
    let _serial = SERIAL.lock().await;
    let (pool_a, pool_b) = (isolated_pool("lock_a").await, isolated_pool("lock_b").await);
    let watcher = PgPool::connect(&url()).await.unwrap();
    assert!(
        holders(&watcher).await.is_empty(),
        "前のテストのロックが残っている"
    );
    let mut a = Duty::new(pool_a, empty_scheduler());
    let mut b = Duty::new(pool_b, empty_scheduler());
    assert!(a.try_acquire().await.unwrap());
    a.start_scheduler();
    // 他が持っている間は、取りに行っても何も作らない。
    b.check().await;
    assert!(!b.holds_lock() && !b.scheduler_running());
    // 生きていれば何も変えない。
    a.check().await;
    assert!(a.holds_lock() && a.scheduler_running());
    // a の接続を Postgres 側で切る（ロックは Postgres が外す）。
    let pids = holders(&watcher).await;
    assert_eq!(
        pids.len(),
        1,
        "{SCHEDULER_ADVISORY_LOCK_KEY} を持つ接続が 1 つでない"
    );
    sqlx::query("SELECT pg_terminate_backend($1)")
        .bind(pids[0])
        .execute(&watcher)
        .await
        .unwrap();
    assert!(
        eventually(10, || async { holders(&watcher).await.is_empty() }).await,
        "切った接続のロックが外れない"
    );
    // 持っていなかった側が引き継ぐ。
    b.check().await;
    assert!(b.holds_lock() && b.scheduler_running(), "引き継がない");
    // 切れた側は、先にスケジューラを止め、取り直しに失敗して降りる。
    a.check().await;
    assert!(!a.holds_lock(), "切れた接続のまま担当を名乗っている");
    assert!(!a.scheduler_running(), "降りたのにスケジューラが動いている");
    // 外せば、また取れる。
    b.stop_scheduler();
    b.release().await;
    assert!(
        holders(&watcher).await.is_empty(),
        "外したのにロックが残っている"
    );
    a.check().await;
    assert!(
        a.holds_lock() && a.scheduler_running(),
        "空いたロックを取らない"
    );
    a.stop_scheduler();
    a.release().await;
    assert!(holders(&watcher).await.is_empty());
}

/// 起動時の仕事と定期の仕事の呼ばれ方を控える記録係。
#[derive(Default)]
struct Recorder {
    order: Mutex<Vec<String>>,
}

impl Recorder {
    fn note(&self, label: String) {
        self.order.lock().unwrap().push(label);
    }

    fn order(&self) -> Vec<String> {
        self.order.lock().unwrap().clone()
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
        Box::pin(async { Ok(()) })
    }

    fn run_startup_test_jobs(&self) -> DutyFuture<'_, ()> {
        self.note("startup_tests".to_string());
        Box::pin(async {})
    }
}

/// ロックを取れた側だけが起動時の仕事を順に 1 回走らせてスケジューラを動かし、止めると、もう片方が起動時の仕事を
/// 走らせずに引き継ぐこと。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_background_starts_once_and_hands_over() {
    let _serial = SERIAL.lock().await;
    let (pool_a, pool_b) = (isolated_pool("bg_a").await, isolated_pool("bg_b").await);
    let watcher = PgPool::connect(&url()).await.unwrap();
    assert!(
        holders(&watcher).await.is_empty(),
        "前のテストのロックが残っている"
    );
    let config = JobsConfig {
        lock_check_seconds: 1,
        ..JobsConfig::from_lookup(|_| None).unwrap()
    };
    let first = Arc::new(Recorder::default());
    let second = Arc::new(Recorder::default());
    let a = Background::start(pool_a, first.clone(), config.clone(), clock::system());
    assert!(
        eventually(30, || async { a.status().await == (true, true) }).await,
        "ロックを取ってスケジューラを動かさない"
    );
    let startup = [
        "collect_daily_data(false, false)",
        "auto_repair(false)",
        "dispatch_push(true)",
        "startup_tests",
    ];
    assert_eq!(first.order()[..4], startup, "起動時の仕事の順が違う");
    let b = Background::start(pool_b, second.clone(), config, clock::system());
    // 見張りが 2 回以上回っても、他が持っている間は何もしない。
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(b.status().await, (false, false));
    a.shutdown().await;
    assert!(
        eventually(30, || async { b.status().await == (true, true) }).await,
        "止めた側のロックを引き継がない"
    );
    // 引き継いだ側は起動時の仕事を走らせない（起動時にだけ呼ぶ 2 つが無いこと。定期の仕事の時刻に当たれば、
    // ほかの仕事は呼ばれうる）。
    let order = second.order();
    assert!(
        !order
            .iter()
            .any(|label| label == "startup_tests" || label == "dispatch_push(true)"),
        "引き継いだのに起動時の仕事を走らせた: {order:?}"
    );
    b.shutdown().await;
    assert!(
        holders(&watcher).await.is_empty(),
        "止めたのにロックが残っている"
    );
}

/// 定期の仕事を持たないプロセス（WEB_SCHEDULER_ENABLED=false）でも、空の DB に表を作ること。ロックは取りに行かず、
/// 仕事も走らせないこと。
///
/// Python の lifespan は、WEB_SCHEDULER_ENABLED に関係なく `init_db()` を呼ぶ。Rust が定期の仕事を持つプロセスでしか
/// 表を揃えないと、定期の仕事を止めた 1 台だけの構成で、空の DB に表ができず、相場の API が全部 500 になる。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn a_web_without_the_scheduler_still_makes_the_tables() {
    let _serial = SERIAL.lock().await;
    let pool = empty_pool("bg_off").await;
    let watcher = PgPool::connect(&url()).await.unwrap();
    assert_eq!(
        db::check_schema(&pool).await.unwrap(),
        SchemaCheck::Missing,
        "始める前から表がある"
    );
    let config = JobsConfig {
        scheduler_enabled: false,
        lock_check_seconds: 1,
        ..JobsConfig::from_lookup(|_| None).unwrap()
    };
    let recorder = Arc::new(Recorder::default());
    let background = Background::start(pool.clone(), recorder.clone(), config, clock::system());
    assert!(
        eventually(30, || async {
            matches!(db::check_schema(&pool).await, Ok(SchemaCheck::Current))
        })
        .await,
        "定期の仕事を止めたプロセスが、空の DB に表を作らない"
    );
    assert_eq!(background.status().await, (false, false));
    assert!(
        holders(&watcher).await.is_empty(),
        "定期の仕事を止めたのに、ロックを取りに行った"
    );
    let order = recorder.order();
    assert!(
        order.is_empty(),
        "定期の仕事を止めたのに、仕事を走らせた: {order:?}"
    );
    background.shutdown().await;
}

/// 決めた値段を返し、呼ばれた回数を数える偽物の値段の API。
struct FixedPrices {
    calls: AtomicUsize,
}

impl PriceSource for FixedPrices {
    fn fetch_prices<'a>(&'a self, _codes: &'a [&'a str]) -> PriceFuture<'a> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let prices: PricesByCode = [("XAU", 10_000.0), ("XAG", 150.0), ("XPT", 5_000.0)]
            .into_iter()
            .map(|(code, price)| (code.to_string(), price))
            .collect();
        Box::pin(async move { Ok(prices) })
    }
}

/// 保存済みの予測を返し、作り直した回数を数える偽物の予測の口。
struct FakeForecasts {
    stored: Mutex<Option<Value>>,
    refreshed: AtomicUsize,
}

impl Forecasts for FakeForecasts {
    fn load_stored(&self, _days: u32) -> JobFuture<'_, Option<Value>> {
        let stored = self.stored.lock().unwrap().clone();
        Box::pin(async move { Ok(stored) })
    }

    fn refresh(&self, _horizon_days: u32) -> JobFuture<'_, ()> {
        self.refreshed.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }

    fn reconcile(&self) -> JobFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// 4 つの応答のキャッシュの一次に 1 件ずつ入れる。
async fn fill(app: &WebApp) {
    let caches = app.caches();
    for cache in [
        &caches.history,
        &caches.latest,
        &caches.calculate,
        &caches.forecast,
    ] {
        cache.set("k", json!(1), None).await;
    }
}

/// 4 つの応答のキャッシュの一次の件数。
fn sizes(app: &WebApp) -> [usize; 4] {
    let caches = app.caches();
    [
        caches.history.len(),
        caches.latest.len(),
        caches.calculate.len(),
        caches.forecast.len(),
    ]
}

/// 仕事の中身: 取り込み・予測・修復のあとのキャッシュの捨て方と、取りに行くかどうか。DB の誤りの見分け方。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_jobs_write_and_clear_the_caches() {
    let pool = isolated_pool("jobs").await;
    let now = DateTime::parse_from_rfc3339("2027-01-11T00:00:05+09:00")
        .unwrap()
        .with_timezone(&Utc);
    let app = Arc::new(WebApp::new(
        Config::from_lookup(|_| None).unwrap(),
        Arc::new(FixedClock {
            now,
            monotonic: 100.0,
        }),
        Arc::new(SharedCache::disabled()),
    ));
    let prices = Arc::new(FixedPrices {
        calls: AtomicUsize::new(0),
    });
    let forecasts = Arc::new(FakeForecasts {
        stored: Mutex::new(None),
        refreshed: AtomicUsize::new(0),
    });
    let jobs = Jobs::new(
        Arc::clone(&app),
        pool.clone(),
        prices.clone(),
        JobsConfig::from_lookup(|_| None).unwrap(),
    )
    .with_forecasts(forecasts.clone());

    // 取り込み: 今日（JST）の 3 行を書き、4 つのキャッシュを全部捨てる。
    fill(&app).await;
    jobs.collect_daily_snapshot(false).await;
    let today: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM metal_price_daily WHERE snapshot_date = '2027-01-11'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(today, 3);
    assert_eq!(prices.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        sizes(&app),
        [0, 0, 0, 0],
        "取り込みのあとにキャッシュを捨てていない"
    );
    // 揃っていれば値段を取りに行かない（それでもキャッシュは捨てる。Python と同じ）。強制なら取りに行く。
    fill(&app).await;
    jobs.collect_daily_snapshot(false).await;
    assert_eq!(
        prices.calls.load(Ordering::SeqCst),
        1,
        "揃っているのに取りに行った"
    );
    assert_eq!(sizes(&app), [0, 0, 0, 0]);
    jobs.collect_daily_snapshot(true).await;
    assert_eq!(
        prices.calls.load(Ordering::SeqCst),
        2,
        "強制なのに取りに行かない"
    );

    // 予測: 今日のぶんがあれば作らない（キャッシュも触らない）。古ければ作り、予測のキャッシュだけ捨てる。
    fill(&app).await;
    *forecasts.stored.lock().unwrap() = Some(json!({"as_of_date": "2027-01-11"}));
    jobs.collect_weekly_forecast_cache(false).await;
    assert_eq!(
        forecasts.refreshed.load(Ordering::SeqCst),
        0,
        "今日のぶんがあるのに作り直した"
    );
    assert_eq!(sizes(&app), [1, 1, 1, 1]);
    *forecasts.stored.lock().unwrap() = Some(json!({"as_of_date": "2027-01-10"}));
    jobs.collect_weekly_forecast_cache(false).await;
    assert_eq!(
        forecasts.refreshed.load(Ordering::SeqCst),
        1,
        "古いのに作り直さない"
    );
    assert_eq!(
        sizes(&app),
        [1, 1, 1, 0],
        "予測のキャッシュだけを捨てていない"
    );
    *forecasts.stored.lock().unwrap() = Some(json!({"as_of_date": "2027-01-11"}));
    jobs.collect_weekly_forecast_cache(true).await;
    assert_eq!(
        forecasts.refreshed.load(Ordering::SeqCst),
        2,
        "強制なのに作り直さない"
    );

    // 修復: 終わったら 4 つとも捨てる（予測は今日のぶんと噛み合っていないので作り直す）。
    fill(&app).await;
    *forecasts.stored.lock().unwrap() = None;
    jobs.auto_repair_metalprice_data(false).await;
    assert_eq!(
        sizes(&app),
        [0, 0, 0, 0],
        "修復のあとにキャッシュを捨てていない"
    );
    assert_eq!(forecasts.refreshed.load(Ordering::SeqCst), 3);

    // DB の誤り: 表が無いのは自己修復の対象（42P01）、一意の制約に当たるのは対象でない（23505）。
    let missing = sqlx::query("SELECT * FROM no_such_table")
        .execute(&pool)
        .await
        .unwrap_err();
    assert!(JobError::from_sqlx(&missing).repairable, "{missing}");
    let duplicate = sqlx::query(
        "INSERT INTO metal_price_daily (metal_key, metal_code, snapshot_date, price_per_gram) \
         VALUES ('gold', 'XAU', '2027-01-11', 1)",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(!JobError::from_sqlx(&duplicate).repairable, "{duplicate}");
    // 表が消えると、取り込みは諦めてログに残す（落ちない。キャッシュは捨てない）。
    sqlx::query("DROP TABLE metal_price_daily")
        .execute(&pool)
        .await
        .unwrap();
    fill(&app).await;
    jobs.collect_daily_snapshot(true).await;
    assert_eq!(sizes(&app), [1, 1, 1, 1]);
}
