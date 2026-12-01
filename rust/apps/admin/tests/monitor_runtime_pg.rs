//! 管理画面の監視の控えを、受け渡しの DB（`sycs_runtime`）の表に置く仕組み（`sycs_admin::monitor::runtime`・
//! `sycs_admin::monitor::watch::Patrol`）を、本物の Postgres で確かめる。
//!
//! - 最初の取り込みは 1 回だけ（2 回目は何もしない）。順を保ち、同じ `id` の行は入れず、ファイルは書き換えない
//! - 表から作った答え（一覧・SLA）は、ファイルから読んだ答えと同じ。要求の 5xx も、背景の書き手が表へ書く
//! - 表は最後の 2000 行だけを持つ（取り込みでも、足していっても）
//! - 巡回は担当（advisory lock を取った台）だけが回し、担当が降りると、ほかの台が引き継ぐ
//! - バックアップの結果は、表に行があれば表
//! - 表に届かなければファイルを読む（これは Postgres が要らないので、手元でも回る）
//!
//! `SYCS_TEST_DATABASE_URL` が要るものは `#[ignore]`。CI は Postgres 16 を立てて `--include-ignored` で必ず回す。
//! テスト同士がぶつからないよう、テストごとに別のスキーマを使う（表の名前は、本番と同じでスキーマだけ違う）。
//! 担当の鍵は本番の鍵（721045601）ではなく、このテストだけの値（advisory lock の鍵はデータベースに 1 つなので）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use sycs_admin::app::{AdminApp, Config, Deps, OsRandom};
use sycs_admin::errors::PlainPages;
use sycs_admin::metrics::{INCIDENT_MAX_LINES, INCIDENTS_FILE, Snapshot};
use sycs_admin::monitor::dashboard;
use sycs_admin::monitor::host::ProcFs;
use sycs_admin::monitor::prometheus::{BackupSource, backup_series};
use sycs_admin::monitor::runtime::{self, RuntimeStore};
use sycs_admin::monitor::valkey::Unconfigured;
use sycs_admin::monitor::watch::{self, Patrol};
use sycs_admin::monitor::{Monitor, Settings};
use sycs_core::metrics::Reporter;
use sycs_web::proxy::{DEFAULT_TRUSTED_PROXIES, TrustedHosts};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// 担当のテストの鍵（`sycs_core` のテストの 731000001・731000002 とも別）。
const LEADER_TEST_KEY: i64 = 731_000_011;

fn url() -> String {
    std::env::var("SYCS_TEST_DATABASE_URL")
        .expect("SYCS_TEST_DATABASE_URL が無い（CI では必須。手元では Postgres を立てて渡す）")
}

/// テスト 1 本ぶんの空のスキーマを作り、そこを見る接続の設定を返す。
async fn isolated_schema(name: &str) -> PgConnectOptions {
    let url = url();
    let schema = format!(
        "t_admruntime_{}_{}_{}",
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
    url.parse::<PgConnectOptions>()
        .unwrap()
        .options([("search_path", schema.as_str())])
}

/// 1 つのプロセスのつもりの、接続の束（本番の束と同じく小さい）。
async fn pool_for(options: &PgConnectOptions) -> PgPool {
    PgPoolOptions::new()
        .max_connections(3)
        .connect_with(options.clone())
        .await
        .unwrap()
}

async fn store(name: &str) -> RuntimeStore {
    let options = isolated_schema(name).await;
    RuntimeStore::new(pool_for(&options).await)
}

/// 誰も待ち受けていない口を指す束（届かない Postgres）。
fn unreachable_pool() -> PgPool {
    PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(300))
        .connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none")
        .unwrap()
}

/// 例のインシデントの 1 行（Python と同じ鍵の順。停止なら始まりと終わりを持つ）。
fn incident(id: &str, kind: &str, created: f64, span: Option<(f64, f64)>) -> String {
    let (start, end) = span.map_or(("null".to_string(), "null".to_string()), |(s, e)| {
        (format!("{s:?}"), format!("{e:?}"))
    });
    format!(
        "{{\"id\":\"{id}\",\"kind\":\"{kind}\",\"severity\":\"critical\",\"title\":\"例 {id}\",\
         \"message\":\"例の文\",\"created_epoch\":{created:?},\"created_at\":\"x\",\"start_epoch\":{start},\
         \"start_at\":null,\"end_epoch\":{end},\"end_at\":null,\"duration_seconds\":null,\"metadata\":{{}}}}"
    )
}

/// バックアップの状態の例（`docker/postgres-backup.sh` の write_status と同じ形）。
fn backup_status(result: &str, finished: i64) -> String {
    format!(
        "{{\n  \"result\": \"{result}\",\n  \"finished_at\": \"x\",\n  \"finished_at_epoch\": {finished},\n  \
         \"retention_days\": 14,\n  \"error\": \"\",\n  \"files\": []\n}}"
    )
}

/// 監視の置き場と、バックアップの状態のファイル（置き場の下の backups/status.json）。
fn paths(dir: &Path) -> (PathBuf, PathBuf) {
    (dir.join("monitor"), dir.join("backups").join("status.json"))
}

/// 表の行数（スキーマの中の表）。
async fn count(pool: &PgPool, table: &str) -> i64 {
    // 表の名前はこのテストの定数（外から来た文字列は入らない）。
    sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(pool)
        .await
        .unwrap()
}

/// 表のインシデントが `at_least` 行になるまで待つ（背景の書き手が書く）。
async fn wait_for_lines(store: &RuntimeStore, at_least: usize) -> Vec<String> {
    for _ in 0..100 {
        let lines = store.incident_lines().await.unwrap();
        if lines.len() >= at_least {
            return lines;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("背景の書き手が、インシデントを表へ書かない");
}

/// テストの管理画面（経路は無し。時計は `now`、起きた時刻は `started`。置き場は `dir` の下）。
fn admin(dir: &Path, store: Option<Arc<RuntimeStore>>, now: f64, started: f64) -> AdminApp {
    let (monitor_dir, status_file) = paths(dir);
    let status_text = status_file.to_string_lossy().into_owned();
    let settings = Settings::from_lookup(move |key: &str| {
        (key == "BACKUP_STATUS_FILE").then(|| status_text.clone())
    });
    let config = Config {
        secure_cookies: false,
        trusted: TrustedHosts::parse(DEFAULT_TRUSTED_PROXIES),
        dev_user_id: String::new(),
        monitor_dir,
    };
    let deps = Deps {
        clock: Arc::new(move || now),
        random: Arc::new(OsRandom),
        pages: Arc::new(PlainPages),
        reporter: Arc::new(Reporter::new("test", None)),
    };
    let monitor = Monitor::new(
        settings,
        Arc::new(ProcFs::system()),
        Arc::new(Unconfigured),
        Arc::new(move || now),
    )
    .with_started_at(started);
    let app = AdminApp::new(config, "runtime-test-secret", deps, Vec::new())
        .with_monitor(Arc::new(monitor));
    match store {
        Some(store) => app.with_runtime(store),
        None => app,
    }
}

/// 一覧・全部・SLA が、2 つの文字で同じこと。
fn assert_same_answers(from_table: &str, from_file: &str, now: f64) {
    assert_eq!(
        dashboard::list_incidents(from_table, dashboard::INCIDENT_LIMIT),
        dashboard::list_incidents(from_file, dashboard::INCIDENT_LIMIT),
        "一覧が食い違う"
    );
    let table = dashboard::all_incidents(from_table);
    let file = dashboard::all_incidents(from_file);
    assert_eq!(table, file, "全部の行が食い違う");
    assert_eq!(
        dashboard::month_to_date_sla_percent(&table, now),
        dashboard::month_to_date_sla_percent(&file, now),
        "SLA が食い違う"
    );
}

/// 取り込みは 1 回だけで、順を保ち、同じ id は入れず、ファイルは書き換えないこと。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn files_are_imported_once_in_order() {
    let store = store("once").await;
    let dir = tempfile::tempdir().unwrap();
    let (monitor_dir, status_file) = paths(dir.path());
    std::fs::create_dir_all(&monitor_dir).unwrap();
    std::fs::create_dir_all(status_file.parent().unwrap()).unwrap();
    let first = incident("i1", "http_error", 100.0, None);
    let second = incident("i2", "exception", 200.0, None);
    let again = incident("i1", "downtime", 300.0, Some((250.0, 300.0)));
    let incidents = format!("{first}\nnot json\n\n   \n{second}\n{again}\n");
    std::fs::write(monitor_dir.join(INCIDENTS_FILE), &incidents).unwrap();
    let heartbeat = watch::heartbeat_text(1000.0, 900.0, 7);
    std::fs::write(monitor_dir.join(watch::HEARTBEAT_FILE), &heartbeat).unwrap();
    let status = backup_status("ok", 990);
    std::fs::write(&status_file, &status).unwrap();

    let done = store
        .import_files(&monitor_dir, &status_file)
        .await
        .unwrap();
    assert_eq!(done.len(), 3, "3 つとも取り込む: {done:?}");
    assert_eq!(
        store.incident_lines().await.unwrap(),
        [first.as_str(), "not json", second.as_str()],
        "順を保ち、空白だけの行と、同じ id の 2 回目は入れない"
    );
    assert_eq!(store.heartbeat().await.unwrap(), Some(heartbeat.clone()));
    assert_eq!(store.latest_backup().await.unwrap(), Some(status.clone()));
    assert_eq!(count(store.pool(), "runtime_import").await, 3);

    // 2 回目は何もしない（ファイルが変わっていても）。
    std::fs::write(
        monitor_dir.join(INCIDENTS_FILE),
        format!("{incidents}{}\n", incident("i3", "http_error", 400.0, None)),
    )
    .unwrap();
    assert!(
        store
            .import_files(&monitor_dir, &status_file)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.incident_lines().await.unwrap().len(), 3);
    assert_eq!(count(store.pool(), "backup_run").await, 1);

    // 取り込みのあとに足した行は、取り込んだ行のうしろ。同じ id は入れない。
    let later = incident("i4", "http_error", 500.0, None);
    store.append_incident(&later).await.unwrap();
    store.append_incident(&first).await.unwrap();
    assert_eq!(
        store.incident_lines().await.unwrap(),
        [first.as_str(), "not json", second.as_str(), later.as_str()]
    );

    // ファイルは消さない・書き換えない（2 回目の前に書き足した分のまま）。
    assert_eq!(
        std::fs::read_to_string(monitor_dir.join(watch::HEARTBEAT_FILE)).unwrap(),
        heartbeat
    );
    assert_eq!(std::fs::read_to_string(&status_file).unwrap(), status);
    assert!(
        std::fs::read_to_string(monitor_dir.join(INCIDENTS_FILE))
            .unwrap()
            .starts_with(&incidents)
    );
}

/// ファイルが無くても取り込みは済んだことにする（2 回目は無い）。表は空のまま。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn missing_files_are_imported_as_nothing() {
    let store = store("missing").await;
    let dir = tempfile::tempdir().unwrap();
    let (monitor_dir, status_file) = paths(dir.path());
    assert_eq!(
        store
            .import_files(&monitor_dir, &status_file)
            .await
            .unwrap()
            .len(),
        3
    );
    assert!(store.incident_lines().await.unwrap().is_empty());
    assert_eq!(store.heartbeat().await.unwrap(), None);
    assert_eq!(store.latest_backup().await.unwrap(), None);
    assert!(
        store
            .import_files(&monitor_dir, &status_file)
            .await
            .unwrap()
            .is_empty()
    );
}

/// 表から作った答え（一覧・全部の行・SLA）が、ファイルから読んだ答えと同じこと。要求の 5xx は、ファイルと表の両方に
/// 入る（表へは背景の書き手が書く）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn answers_from_the_table_match_the_file() {
    let store = Arc::new(store("answers").await);
    let dir = tempfile::tempdir().unwrap();
    let (monitor_dir, status_file) = paths(dir.path());
    std::fs::create_dir_all(&monitor_dir).unwrap();
    // 2027-01-15（UTC）の月初からの停止と、ほかのインシデント。読めない行・空白の行・行の区切りになる字
    // （U+2028。Python の splitlines は割る）を含む行も混ぜる。
    let now = 1_800_000_000.0;
    let mut lines = Vec::new();
    for i in 0_i32..60 {
        let created = now - 86_400.0 + f64::from(i) * 60.0;
        let line = if i % 7 == 0 {
            incident(
                &format!("d{i}"),
                "downtime",
                created,
                Some((created - 300.0, created)),
            )
        } else {
            incident(&format!("e{i}"), "http_error", created, None)
        };
        lines.push(line);
        if i % 13 == 0 {
            lines.push("{broken".to_string());
            lines.push(String::new());
        }
    }
    lines.push(incident("sep", "exception", now - 10.0, None).replace("例の文", "前\u{2028}後"));
    let text = format!("{}\n", lines.join("\n"));
    let file = monitor_dir.join(INCIDENTS_FILE);
    std::fs::write(&file, &text).unwrap();
    store
        .import_files(&monitor_dir, &status_file)
        .await
        .unwrap();

    let from_table = runtime::incidents_text(Some(store.as_ref()), &dir.path().join("nowhere"))
        .await
        .unwrap()
        .expect("表に行がある");
    let from_file = runtime::incidents_text(None, &file).await.unwrap().unwrap();
    assert_same_answers(&from_table, &from_file, now);
    assert!(
        dashboard::month_to_date_sla_percent(&dashboard::all_incidents(&from_table), now) < 100.0
    );

    // 要求の 5xx（受けた台が書く）。ファイルにはその場で、表には背景の書き手が書く。
    let before = store.incident_lines().await.unwrap().len();
    let app = admin(dir.path(), Some(Arc::clone(&store)), now, now - 100.0);
    let snapshot = Snapshot {
        method: "GET".to_string(),
        path: "/admin/x".to_string(),
        remote_addr: "203.0.113.5".to_string(),
    };
    app.metrics().record_response(503, &snapshot);
    let lines = wait_for_lines(&store, before + 1).await;
    let written = std::fs::read_to_string(&file).unwrap();
    assert_eq!(
        lines.last().map(String::as_str),
        written.lines().next_back(),
        "表とファイルに同じ行"
    );
    let from_table = runtime::incidents_text(app.runtime(), &file)
        .await
        .unwrap()
        .unwrap();
    assert_same_answers(&from_table, &written, now);
}

/// 表は最後の 2000 行だけを持つこと（取り込みでも、足していっても）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_table_keeps_the_last_2000_lines() {
    let store = store("limit").await;
    let dir = tempfile::tempdir().unwrap();
    let (monitor_dir, status_file) = paths(dir.path());
    std::fs::create_dir_all(&monitor_dir).unwrap();
    let all: Vec<String> = (0_i32..2100)
        .map(|i| incident(&format!("n{i}"), "http_error", f64::from(i), None))
        .collect();
    std::fs::write(
        monitor_dir.join(INCIDENTS_FILE),
        format!("{}\n", all.join("\n")),
    )
    .unwrap();
    store
        .import_files(&monitor_dir, &status_file)
        .await
        .unwrap();
    let lines = store.incident_lines().await.unwrap();
    assert_eq!(lines.len(), INCIDENT_MAX_LINES);
    assert_eq!(lines[0], all[100]);
    assert_eq!(lines[INCIDENT_MAX_LINES - 1], all[2099]);

    let more: Vec<String> = (0_i32..5)
        .map(|i| incident(&format!("m{i}"), "http_error", 5000.0 + f64::from(i), None))
        .collect();
    for line in &more {
        store.append_incident(line).await.unwrap();
    }
    let lines = store.incident_lines().await.unwrap();
    assert_eq!(lines.len(), INCIDENT_MAX_LINES);
    assert_eq!(lines[0], all[105]);
    assert_eq!(lines[INCIDENT_MAX_LINES - 5..], more[..]);
}

/// 巡回は担当だけが回すこと。担当が降りると、ほかの台が引き継いで起動のときの処理をする（取り込みはもうしない）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn only_the_leader_patrols() {
    let options = isolated_schema("leader").await;
    let first_store =
        Arc::new(RuntimeStore::new(pool_for(&options).await).with_leader_key(LEADER_TEST_KEY));
    let second_store =
        Arc::new(RuntimeStore::new(pool_for(&options).await).with_leader_key(LEADER_TEST_KEY));
    let first_dir = tempfile::tempdir().unwrap();
    let second_dir = tempfile::tempdir().unwrap();
    let first = admin(
        first_dir.path(),
        Some(Arc::clone(&first_store)),
        10_000.0,
        9_000.0,
    );
    let second = admin(
        second_dir.path(),
        Some(Arc::clone(&second_store)),
        10_050.0,
        9_500.0,
    );
    let mut first_patrol = Patrol::new(&first);
    let mut second_patrol = Patrol::new(&second);
    assert!(!first_patrol.is_active());

    first_patrol.step(&first).await;
    assert!(first_patrol.is_active(), "先に来た台が担当になる");
    let beat = first_store
        .heartbeat()
        .await
        .unwrap()
        .expect("担当が心拍を書く");
    assert_eq!(watch::last_seen_of(&beat), Some(10_000.0));
    assert_eq!(count(first_store.pool(), "runtime_import").await, 3);

    second_patrol.step(&second).await;
    assert!(!second_patrol.is_active(), "2 台目は担当にならない");
    assert_eq!(first_store.heartbeat().await.unwrap(), Some(beat));
    assert!(
        !second
            .config()
            .monitor_dir
            .join(watch::HEARTBEAT_FILE)
            .exists(),
        "担当でない台は心拍を書かない"
    );
    assert!(
        first
            .config()
            .monitor_dir
            .join(watch::HEARTBEAT_FILE)
            .exists()
    );

    first_patrol.release().await;
    assert!(!first_patrol.is_active());
    second_patrol.step(&second).await;
    assert!(second_patrol.is_active(), "降りたら、ほかの台が引き継ぐ");
    let beat = second_store.heartbeat().await.unwrap().unwrap();
    assert_eq!(watch::last_seen_of(&beat), Some(10_050.0));
    assert_eq!(count(second_store.pool(), "runtime_import").await, 3);
    // 空白は 50 秒（猶予 120 秒より短い）なので、停止は書かない。
    assert!(
        !second.config().monitor_dir.join(INCIDENTS_FILE).exists(),
        "引き継ぎで停止を書かない"
    );

    // 1 台目はもう担当になれない。
    first_patrol.step(&first).await;
    assert!(!first_patrol.is_active());
    second_patrol.release().await;
}

/// 担当が長く止まっていたら、引き継いだ台が、表の心拍からの空白を停止として書くこと。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn a_long_gap_is_recorded_from_the_table_heartbeat() {
    let store = Arc::new(store("gap").await.with_leader_key(LEADER_TEST_KEY + 1));
    store
        .write_heartbeat(&watch::heartbeat_text(5_000.0, 4_000.0, 1))
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let app = admin(dir.path(), Some(Arc::clone(&store)), 6_000.0, 5_900.0);
    let mut patrol = Patrol::new(&app);
    patrol.step(&app).await;
    assert!(patrol.is_active());
    let lines = wait_for_lines(&store, 1).await;
    let downtime = dashboard::all_incidents(&runtime::join_lines(&lines));
    assert_eq!(downtime.len(), 1);
    assert_eq!(downtime[0]["kind"], "downtime");
    assert_eq!(downtime[0]["start_epoch"], 5_000.0);
    assert_eq!(downtime[0]["end_epoch"], 6_000.0);
    patrol.release().await;
}

/// バックアップの結果は、表に行があれば表の最後の行（古すぎる成功は状態 0）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn backup_rows_are_read_from_the_table() {
    let store = store("backup").await;
    assert_eq!(runtime::latest_backup(Some(&store)).await, None);
    for (result, finished) in [("ok", 1_000), ("error", 2_000), ("ok", 3_000)] {
        // docker/postgres-backup.sh と同じ列に入れる。
        sqlx::query(
            "INSERT INTO backup_run (result, finished_at_epoch, status) VALUES ($1, $2, $3)",
        )
        .bind(result)
        .bind(f64::from(finished))
        .bind(backup_status(result, i64::from(finished)))
        .execute(store.pool())
        .await
        .unwrap();
    }
    let latest = runtime::latest_backup(Some(&store)).await.unwrap();
    assert_eq!(latest, backup_status("ok", 3_000));
    let table = |stale_after| BackupSource::Table {
        status: latest.as_str(),
        stale_after,
    };
    assert_eq!(
        backup_series(table(100.0), 3_050.0),
        (Some(50.0), Some(1.0))
    );
    assert_eq!(backup_series(table(10.0), 3_050.0), (Some(50.0), Some(0.0)));
}

/// 表に届かなければ、ファイルを読む（答えはファイルのまま）。
#[tokio::test]
async fn an_unreachable_table_falls_back_to_the_files() {
    let store = RuntimeStore::new(unreachable_pool());
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(INCIDENTS_FILE);
    let text = format!("{}\n", incident("u1", "http_error", 1.0, None));
    std::fs::write(&file, &text).unwrap();
    assert_eq!(
        runtime::incidents_text(Some(&store), &file).await.unwrap(),
        Some(text)
    );
    assert_eq!(runtime::latest_backup(Some(&store)).await, None);
    std::fs::write(
        dir.path().join(watch::HEARTBEAT_FILE),
        watch::heartbeat_text(42.0, 1.0, 1),
    )
    .unwrap();
    assert_eq!(
        runtime::last_seen(Some(&store), dir.path()).await.unwrap(),
        Some(42.0)
    );
}
