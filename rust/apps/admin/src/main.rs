//! 管理画面の Rust 版の入口。Python の `admin_main.py`（uvicorn で `webapp_admin.app:app`）を置き換える。
//!
//! - 待ち受け: `ADMIN_HOST`（既定 0.0.0.0）・`ADMIN_PORT`（既定 5001。Python と同じ）
//! - ログ: `<SETTINGS_DIR>/logs/admin.log` と `admin.jsonl`（Python と同じ名前）
//! - セッションの秘密鍵: `ADMIN_FLASK_SECRET_KEY`、無ければ `user_state_audit` の表 `admin_session_secret`（表が空なら
//!   `<SETTINGS_DIR>/.admin_session_secret` を取り込む。表に届かなければファイルか、その場限り。
//!   `sycs_admin::secret::resolve_shared`）
//! - `user_state_audit` の Postgres: `USER_STATE_POSTGRES_*`・`POSTGRES_*`（Python と同じ順。つなぐのは最初に
//!   使うとき）。束の大きさは `USER_STATE_DB_POOL_*`・`DB_POOL_*`（`sycs_admin::db`）。利用者の状態（A4）が読む
//! - 死活と数: Valkey へ（`VALKEY_URL`。`hb:admin:<台>`・`c:*`）
//! - 信頼するプロキシ: `TRUSTED_PROXY_CIDRS`（Python と同じ読み方）
//! - `ADMIN_WORKERS` は読まない（1 プロセスで動く。Python も 1 固定で使っている）
//! - テンプレート: `ADMIN_TEMPLATES_DIR`（既定 `webapp_admin/templates`）と `ADMIN_STATIC_DIR`（既定
//!   `webapp_admin/static`）。読めなければ起動で止まる（`sycs_admin::templates`）
//! - Discord のログイン: `DISCORD_CLIENT_ID`・`DISCORD_CLIENT_SECRET`・`DISCORD_REDIRECT_URI`・`DISCORD_BOT_TOKEN`・
//!   `DISCORD_OAUTH_PROMPT`・`ADMIN_GUILDS_MAX_AGE_SECONDS`（Python と同じ読み方。`sycs_admin::auth`）
//! - 設定の置き場: Bot と同じ Postgres（`USER_STATE_POSTGRES_*`・`POSTGRES_*`。`SETTINGS_PG_POLL_SECONDS`・
//!   `SETTINGS_LOAD_TIMEOUT_SECONDS`・`SETTINGS_LOCK_TIMEOUT_SECONDS`）。起動では待たず、裏で読めるまで繰り返す
//!   （`sycs_admin::apps::store`）。設定パネルの声は `TTS_BASE_URL`（Style-Bert-VITS2）・`TTS_VOICES`、DJAudio の既定は `DJAUDIO_*`
//!
//! - 開発者パネル（A8）: `DJAUDIO_CACHE_DIR`（キャッシュの一覧・削除・掃除。Bot と同じボリューム）・`<SETTINGS_DIR>/logs`
//!   （ログの読み出し）・`DEV_USER_ID`。Bot への依頼は `user_state_audit` の `dev_signal` 表へ置く（`sycs_admin::dev`）
//! - 開発者パネルの外へ出るもの（A9）: P2P地震情報（`https://api.p2pquake.net/v2/history`）・Google News の RSS・
//!   記事のページと Google の転送用ページ（`NEWS_PROXY`・`NEWS_TRUSTED_DOMAINS_ADD`・`NEWS_TRUSTED_DOMAINS_REMOVE`。
//!   Bot と同じ読み方。概要は媒体が書いた説明で、Groq は使わない）（`sycs_admin::dev::remote`）
//!
//! - 監視（A7）: `/admin/api/metrics`・`/admin/api/incidents`・`/metrics`（`METRICS_PATH`・`METRICS_ALLOWED_CIDRS`・
//!   `METRICS_STALE_AFTER_SECONDS`・`METRICS_FORGET_AFTER_SECONDS`・`BACKUP_STATUS_FILE`。Valkey は `VALKEY_URL`・`VALKEY_TIMEOUT_SECONDS`・
//!   `VALKEY_BREAKER_COOLDOWN_SECONDS`）と、監視の巡回（`ADMIN_MONITOR_INTERVAL_SECONDS`・`ADMIN_DOWNTIME_GRACE_SECONDS`・
//!   `ADMIN_*_ALERT_PERCENT`・`ADMIN_MONITOR_ALERT_COOLDOWN_SECONDS`・`ADMIN_TPS_TARGET`）。どれも Python と同じ読み方
//!   （`sycs_admin::monitor`）。`METRICS_PATH` が `/` で始まらなければ起動しない（Python も起動しない）
//! - 監視の控え（心拍・インシデント・バックアップの結果）と巡回の担当: 受け渡しの DB（`RUNTIME_POSTGRES_DB`。既定
//!   `sycs_runtime`。ユーザー名などは `POSTGRES_*`。`sycs_core::db::runtime_pool`）。巡回は担当の 1 台だけが回す
//!   （`sycs_admin::monitor::runtime`・`sycs_admin::monitor::watch`）。`BACKUP_ALERT_STALE_HOURS`（既定 26）
//!
//! 公開トップの Bot のサーバー数は、
//! Discord が 0 か失敗のとき設定のあるサーバーの数を出す（設定の置き場から数える。A5）。
//!
//! `--self-check` を付けると、127.0.0.1 の空いた口で待ち受けて、自分の旧 URL（`/admin/users/state`）に Cookie 無しで
//! 1 回尋ね、ログイン画面への 303 を読めたら 0 で終わる（イメージの `cpu-check` の段が、本番の CPU のふりでこれを通す）。

use std::process::ExitCode;
use std::sync::Arc;

use sycs_core::env::Env;
use sycs_core::metrics::Reporter;
use sycs_web::proxy::{DEFAULT_TRUSTED_PROXIES, TrustedHosts};
use sycs_web::serve::{self, Listen};
use tracing::{error, info, warn};

use sycs_admin::APP_NAME;
use sycs_admin::app::{self, AdminApp, Config, Deps, OsRandom};
use sycs_admin::apps::guild_data::PgUserStateEraser;
use sycs_admin::apps::{self, Panels};
use sycs_admin::auth::{DISCORD_API, Discord, DiscordConfig, StoredGuildCount};
use sycs_admin::db;
use sycs_admin::dev::DevPanel;
use sycs_admin::monitor::runtime::RuntimeStore;
use sycs_admin::monitor::{self, Monitor};
use sycs_admin::routes;
use sycs_admin::secret;
use sycs_admin::sql::SqlEditor;
use sycs_admin::templates::{Pages, PagesConfig};
use sycs_admin::users::store::PgUserStates;
use sycs_admin::views::{self, Site};

/// 待ち受けのポートの既定（Python の `ADMIN_PORT` と同じ）。
const DEFAULT_PORT: u16 = 5001;

/// テンプレートを読み、Discord の口を作って、画面の係が使うもの（[`Site`]）にする。読めなければ理由の文。
/// `stored` は公開トップのサーバー数のフォールバック、`panels` は設定パネルが使うもの。
fn load_site(
    discord: DiscordConfig,
    stored: StoredGuildCount,
    panels: Arc<Panels>,
    dev: DevPanel,
) -> Result<(Arc<Pages>, Arc<Site>), String> {
    let pages = Pages::load(&PagesConfig::from_env()).map_err(|e| e.to_string())?;
    let pages = Arc::new(pages);
    let discord =
        Discord::new(discord, DISCORD_API).map_err(|e| format!("Discord の口を作れません: {e}"))?;
    let site = Site::new(
        Arc::clone(&pages),
        Arc::new(discord),
        stored,
        views::os_state_token(),
    )
    .with_panels(panels)
    .with_dev(Arc::new(dev));
    Ok((pages, Arc::new(site)))
}

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("--self-check") {
        return self_check().await;
    }
    let env = Env::from_process();
    let log_dir = sycs_web::log_dir(&env);
    if let Err(e) = sycs_core::log::init(&log_dir, APP_NAME) {
        eprintln!("ログの置き場を開けません（{}）: {e}", log_dir.display());
        return ExitCode::FAILURE;
    }
    // ログを受け渡しの DB の表（app_log）へも送る（ファイルにも書き続ける）。日ごとの区分けの作成と、期限
    // （LOG_DB_RETENTION_DAYS）を過ぎた日の削除は、管理画面の担当 1 台が 1 日 1 回（sycs_core::log_db）。
    let log_db = sycs_core::log_db::attach_from_env(&env);
    let _log_maintenance = log_db
        .clone()
        .map(|pool| sycs_core::log_db::spawn_maintenance(pool, &env));
    let settings_dir = env.path("SETTINGS_DIR", "/app/data");
    let raw_secret = match std::env::var_os(secret::SECRET_ENV) {
        None => None,
        Some(value) => match value.into_string() {
            Ok(value) => Some(value),
            Err(_) => {
                error!(
                    "{} が UTF-8 ではありません（起動をやめます）",
                    secret::SECRET_ENV
                );
                return ExitCode::FAILURE;
            }
        },
    };
    let pool = match db::connect_lazy(&env) {
        Ok(pool) => pool,
        Err(e) => {
            error!("データベースの接続先が読めません（起動をやめます）: {e}");
            return ExitCode::FAILURE;
        }
    };
    // 監視の控えと巡回の担当の置き場（つなぐのは最初に使うとき。起動のときに届かなくても待たない）。
    let runtime_pool = match sycs_core::db::runtime_pool(&env) {
        Ok(pool) => pool,
        Err(e) => {
            error!(
                "受け渡しの DB（RUNTIME_POSTGRES_DB）の接続先が読めません（起動をやめます）: {e}"
            );
            return ExitCode::FAILURE;
        }
    };
    // 秘密鍵は user_state_audit の表に置く（何台並べても同じ鍵。表に届かなければファイルか、その場限り）。
    let resolved = match secret::resolve_shared(
        raw_secret.as_deref(),
        &settings_dir,
        &pool,
        secret::Retry::STARTUP,
        || secret::token_hex(32),
    )
    .await
    {
        Ok(resolved) => resolved,
        Err(e) => {
            error!("管理画面を起動できません（止まります）: {e}");
            return ExitCode::FAILURE;
        }
    };
    let metrics_path =
        monitor::prometheus::metrics_path(std::env::var("METRICS_PATH").ok().as_deref());
    if !metrics_path.starts_with('/') {
        error!("METRICS_PATH は / で始めてください（いまは {metrics_path:?}。起動をやめます）");
        return ExitCode::FAILURE;
    }
    if env.int("ADMIN_WORKERS", 1, Some(1), None) > 1 {
        warn!("ADMIN_WORKERS は Rust の管理画面では使いません（1 プロセスで動きます）");
    }
    let listen = Listen::from_env(&env, "ADMIN_HOST", "ADMIN_PORT", DEFAULT_PORT);
    // 利用者の状態の読み出し（A4）と、サーバーのデータの削除で消すもの（A6）は、同じ束と同じ「表を作ったか」を使う。
    let users = Arc::new(PgUserStates::new(pool.clone()));
    let eraser = Arc::new(PgUserStateEraser::new(pool.clone(), Arc::clone(&users)));
    let config = Config::from_env(&env);
    info!(
        "管理画面を起動します: {}:{} 秘密鍵={:?} 監視の置き場={} 信頼するプロキシ={}（X-Forwarded-For をここからだけ受け取る）",
        listen.host,
        listen.port,
        resolved.origin,
        config.monitor_dir.display(),
        config.trusted.setting()
    );
    let discord = DiscordConfig::from_process();
    let set = |value: &str| {
        if value.is_empty() {
            "無し"
        } else {
            "設定あり"
        }
    };
    info!(
        "Discord のログイン: client_id={} 戻り先={} client_secret={} Bot のトークン={}（サーバーの一覧は {} 秒覚える）",
        discord.client_id,
        discord.redirect_uri,
        set(&discord.client_secret),
        set(&discord.bot_token),
        discord.guilds_max_age
    );
    let settings = Arc::new(apps::store::from_env(&env));
    let stored = apps::stored_guild_count(&settings);
    let panels = match Panels::from_env(&env, settings) {
        Ok(panels) => Arc::new(panels.with_user_state_eraser(eraser)),
        Err(e) => {
            error!("読み上げの API の口を作れません（起動をやめます）: {e}");
            return ExitCode::FAILURE;
        }
    };
    let dev = DevPanel::from_env(&env, pool).with_log_db(log_db);
    // DJAudio の新しいリンクは受け渡しの DB の表にある（一覧・1 件削除。期限切れの掃除は Bot に依頼する）。
    let dev = dev.with_djaudio_store(sycs_core::db::djaudio::Store::new(runtime_pool.clone()));
    let (pages, site) = match load_site(discord, stored, panels, dev) {
        Ok(loaded) => loaded,
        Err(e) => {
            error!("管理画面を起動できません（止まります）: {e}");
            return ExitCode::FAILURE;
        }
    };
    let reporter = Arc::new(Reporter::from_env(APP_NAME, &env));
    sycs_web::metrics::spawn_reporter(
        Arc::clone(&reporter),
        sycs_web::metrics::report_interval(&env),
    );
    let deps = Deps {
        clock: app::system_clock(),
        random: Arc::new(OsRandom),
        pages,
        reporter,
    };
    let admin = AdminApp::new(
        config,
        &resolved.secret,
        deps,
        routes::default_routes(&site),
    );
    let admin = admin.with_monitor(Arc::new(Monitor::from_env(&env, app::system_clock())));
    let admin = admin.with_runtime(Arc::new(RuntimeStore::new(runtime_pool)));
    let admin = admin.with_sql(SqlEditor::from_env(|key| std::env::var(key).ok()));
    let state = Arc::new(admin.with_users(users));
    // 監視の巡回（担当になったら起動のときの処理〔最初の取り込み・停止の記録・心拍〕、そのあと間隔ごと）。Python は
    // app を作るときにスレッドで始める。
    let _watch = monitor::watch::spawn(Arc::clone(&state));
    let listener = match listen.bind().await {
        Ok(listener) => listener,
        Err(e) => {
            error!(
                "{}:{} で待ち受けられません（起動をやめます）: {e}",
                listen.host, listen.port
            );
            return ExitCode::FAILURE;
        }
    };
    match serve::serve(listener, app::router(state), serve::shutdown_signal()).await {
        Ok(()) => {
            info!("管理画面を止めました");
            ExitCode::SUCCESS
        }
        Err(e) => {
            error!("管理画面の待ち受けが途中で終わりました（止まります）: {e}");
            ExitCode::FAILURE
        }
    }
}

/// 待ち受けて、自分に 1 回尋ねて、答えを読む（ログは書かない。監視の置き場は一時ディレクトリ。テンプレートは
/// 本番と同じく読み、Discord の設定は空にする。設定の置き場にはつながない）。
async fn self_check() -> ExitCode {
    let config = Config {
        secure_cookies: false,
        trusted: TrustedHosts::parse(DEFAULT_TRUSTED_PROXIES),
        dev_user_id: String::new(),
        monitor_dir: std::env::temp_dir().join("sycs-admin-self-check"),
    };
    let loaded = load_site(
        DiscordConfig::from_lookup(|_| None),
        views::stored_guilds_not_connected(),
        Arc::new(Panels::unconfigured()),
        DevPanel::unconfigured(),
    );
    let (pages, site) = match loaded {
        Ok(loaded) => loaded,
        Err(e) => {
            eprintln!("管理画面の確かめ: {e}");
            return ExitCode::FAILURE;
        }
    };
    let deps = Deps {
        clock: app::system_clock(),
        random: Arc::new(OsRandom),
        pages,
        reporter: Arc::new(Reporter::new(APP_NAME, None)),
    };
    let state = Arc::new(AdminApp::new(
        config,
        &secret::token_hex(32),
        deps,
        routes::default_routes(&site),
    ));
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", 0)).await {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("管理画面の確かめ: 待ち受けられません: {e}");
            return ExitCode::FAILURE;
        }
    };
    let addr = match listener.local_addr() {
        Ok(addr) => addr,
        Err(e) => {
            eprintln!("管理画面の確かめ: 待ち受けの口が分かりません: {e}");
            return ExitCode::FAILURE;
        }
    };
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = serve::serve(listener, app::router(state), async move {
        let _ = stopped.await;
    });
    let client = async move {
        let answer = sycs_web::probe::request(addr, "GET", "/admin/users/state", &[]).await;
        let _ = stop.send(());
        answer
    };
    let (served, answer) = tokio::join!(server, client);
    if let Err(e) = served {
        eprintln!("管理画面の確かめ: 待ち受けが失敗しました: {e}");
        return ExitCode::FAILURE;
    }
    match answer {
        Ok(answer) if answer.status == 303 && answer.header("location") == Some("/admin/login") => {
            println!(
                "管理画面の確かめ: 応答を受け取りました（{} → /admin/login）",
                answer.status
            );
            ExitCode::SUCCESS
        }
        Ok(answer) => {
            eprintln!(
                "管理画面の確かめ: 思っていた答えではありません（{} {:?}）",
                answer.status,
                answer.header("location")
            );
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("管理画面の確かめ: 尋ねられませんでした: {e}");
            ExitCode::FAILURE
        }
    }
}
