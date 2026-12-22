//! 貴金属の公開サイトの API の Rust 版の入口。Python の `web_main.py`（uvicorn → `webapp.app:app`）を置き換える。
//!
//! - 待ち受け: `WEB_HOST`（既定 0.0.0.0）・`WEB_PORT`（既定 8000。Python の `web_main.py` と同じ）。1 プロセス
//!   （Python の `WEB_WORKERS` は読まない。tokio のスレッドで足りる。計画の 1.1）
//! - ログ: `<SETTINGS_DIR>/logs/web.log` と `web.jsonl`（Python と同じ名前。切り替えの間に Python の Web と同じ置き場を
//!   共有するなら、W3-9 で名前を分けるか片方を止める）
//! - 死活と数: Valkey へ（`VALKEY_URL`。報告の名前は `web-<pid>`、ゲージは一次キャッシュの件数 4 つ。Python と同じ）
//! - 信頼するプロキシ: `TRUSTED_PROXY_CIDRS`（Python と同じ 2 通りの読み方。[`sycs_webapp::config`]）
//!
//! プッシュ通知の VAPID の鍵は `VAPID_*`、無ければ `metal_prices` の表 `web_vapid_key`（表が空なら `VAPID_KEYS_DIR` の
//! ファイルを取り込む。[`sycs_webapp::push::vapid_table`]）。起動のときに 1 回読み、鍵のファイルが読めなければ起動しない
//! （Python と同じ）。表に届かなければ、ファイルの鍵か、通知を無効のままで起動する。
//!
//! 値段の置き場は Postgres の `metal_prices`（`POSTGRES_DSN` か `POSTGRES_*`。[`sycs_webapp::db`]）。つなぐのは最初に
//! 読むとき。背景の処理（[`sycs_webapp::background`]。W3-5）は、待ち受けられてから裏で始める: 表を揃え（版が Alembic の
//! `0005` なら読むだけ。空の DB なら作る。[`sycs_webapp::schema`]）、advisory lock を取れたら起動時の仕事を走らせてから
//! 定期の仕事を動かす。止めるときは、見張り →
//! スケジューラ → ロックの順に止める。本番に出すのは W3-9。
//! 予測の作り直し（為替・ニュース・Groq から材料を集めて計算し、保存する。[`sycs_webapp::forecast`]。W3-6）と、
//! 日次の Web Push の配信と起動時のテスト（`STARTUP_TEST_*`。[`sycs_webapp::webpush`]。W3-8）は、背景の処理の口に差す。
//!
//! `--self-check` を付けると、127.0.0.1 の空いた口で待ち受けて、自分の `/health` に 1 回尋ね、答えを読めたら 0 で終わる
//! （イメージの `cpu-check` の段が、本番の CPU のふりでこれを通す。W3-9）。

use std::process::ExitCode;
use std::sync::Arc;

use sycs_core::env::Env;
use sycs_core::metal::{MetalConfig, MetalPrices};
use sycs_core::metrics::{Reporter, instance_name};
use sycs_web::serve::{self, Listen};
use tracing::{error, info};

use sycs_webapp::app::{self, WebApp};
use sycs_webapp::background::Background;
use sycs_webapp::clock;
use sycs_webapp::config::Config;
use sycs_webapp::db;
use sycs_webapp::forecast::service::WeeklyForecasts;
use sycs_webapp::jobs::{Jobs, JobsConfig};
use sycs_webapp::push::Push;
use sycs_webapp::shared::SharedCache;
use sycs_webapp::store_pg::PgPriceStore;
use sycs_webapp::turnstile::Turnstile;
use sycs_webapp::webpush::{
    OsRandomness, PgDispatchStore, PushSender, StartupTestConfig, WebPushJobs,
};
use sycs_webapp::{APP_NAME, metrics_name};

/// 待ち受けのポートの既定（Python の `WEB_PORT` と同じ）。
const DEFAULT_PORT: u16 = 8000;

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
    // ログを受け渡しの DB の表（app_log）へも送る（ファイルにも書き続ける。sycs_core::log_db）。
    let _log_db = sycs_core::log_db::attach_from_env(&env);
    let config = match Config::from_process() {
        Ok(config) => config,
        Err(e) => {
            error!("Web を起動できません（止まります）: {e}");
            return ExitCode::FAILURE;
        }
    };
    let jobs_config = match JobsConfig::from_process() {
        Ok(config) => config,
        Err(e) => {
            error!("Web を起動できません（止まります）: {e}");
            return ExitCode::FAILURE;
        }
    };
    let listen = Listen::from_env(&env, "WEB_HOST", "WEB_PORT", DEFAULT_PORT);
    info!(
        "Web を起動します: {}:{} 信頼するプロキシ: {}（X-Forwarded-For をここからだけ受け取る） 許すホスト: {}",
        listen.host,
        listen.port,
        config.trusted.setting(),
        config.allowed_hosts.patterns().join(",")
    );
    let shared = Arc::new(SharedCache::from_env(&env));
    let pool = match db::connect_lazy(&env) {
        Ok(pool) => pool,
        Err(e) => {
            error!(
                "Postgres の接続先が読めません（POSTGRES_DSN か POSTGRES_*。起動をやめます）: {e}"
            );
            return ExitCode::FAILURE;
        }
    };
    // VAPID の鍵（metal_prices の表。表が空ならファイルを取り込み、どちらも無ければ作る）と購読の表（値段と同じ束）。
    // 鍵のファイルが読めなければ起動しない（Python も lifespan の refresh_vapid_config() が例外を投げて起動しない）。
    // 表に届かなければ、数回やり直してから、ファイルの鍵か通知を無効のままで起動する（ほかの API は止めない）。
    let push = match Push::from_process(pool.clone()).await {
        Ok(push) => push,
        Err(e) => {
            error!("VAPID の鍵を用意できません（起動をやめます）: {e}");
            return ExitCode::FAILURE;
        }
    };
    let app = WebApp::new(config, clock::system(), shared)
        .with_prices(Arc::new(PgPriceStore::new(pool.clone())))
        .with_push(Arc::new(push))
        .with_turnstile(Arc::new(Turnstile::from_env(&env)));
    let app = Arc::new(app);
    // 心拍は hb:web:<台>（台は METRICS_INSTANCE → HOSTNAME → web-<PID>。k8s の Pod はどれも PID が 1）。
    let reporter = Reporter::from_env(APP_NAME, &env);
    let reporter = Arc::new(reporter.with_instance(&instance_name(&env, &metrics_name())));
    let interval = sycs_web::metrics::report_interval(&env);
    let gauges = Arc::clone(&app);
    let counted = Arc::clone(&reporter);
    tokio::spawn(async move {
        reporter
            .report_forever(interval, move || gauges.gauges())
            .await;
    });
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
    // 背景の処理（W3-5）。待ち受けられてから始める（待ち受けられずに終わるときに、起動時の仕事を走らせかけない）。
    // 表を揃えるのは Python の lifespan の init_db の代わり（空の DB にだけ作る。sycs_webapp::schema）。要求は待たずに
    // 受ける（計画 11. の 6）。
    let metal = Arc::new(MetalPrices::new(MetalConfig::from_env(&env)));
    // Web Push の日次の配信と起動時のテスト（W3-8）。送るときの時間切れは Python と同じく付けない（計画 11. の 7）。
    let sender = match PushSender::new(clock::system(), Arc::new(OsRandomness)) {
        Ok(sender) => sender,
        Err(e) => {
            error!("Web Push の送り手を用意できません（起動をやめます）: {e}");
            return ExitCode::FAILURE;
        }
    };
    let webpush = WebPushJobs::new(
        Arc::clone(&app),
        Arc::new(PgDispatchStore::new(pool.clone())),
        Arc::new(sender),
        StartupTestConfig::from_process(),
    );
    // 予測を作り直す口（W3-6）。為替・ニュース・Workers AI・Groq の設定は、Python と同じ名前の環境変数から読む。
    let forecasts = WeeklyForecasts::from_process(pool.clone(), clock::system(), counted);
    let forecasts = Arc::new(forecasts);
    let jobs = Jobs::new(Arc::clone(&app), pool.clone(), metal, jobs_config.clone())
        .with_forecasts(forecasts)
        .with_push(Arc::new(webpush));
    let background = Background::start(pool, Arc::new(jobs), jobs_config, clock::system());
    let served = serve::serve(listener, app::router(app), serve::shutdown_signal()).await;
    // 止める順は Python の lifespan の後始末と同じ（見張り → スケジューラ → ロック）。
    background.shutdown().await;
    match served {
        Ok(()) => {
            info!("Web を止めました");
            ExitCode::SUCCESS
        }
        Err(e) => {
            error!("Web の待ち受けが途中で終わりました（止まります）: {e}");
            ExitCode::FAILURE
        }
    }
}

/// 待ち受けて、自分に 1 回尋ねて、答えを読む（ログは書かない。設定は既定のまま、Valkey にはつながない）。
async fn self_check() -> ExitCode {
    let config = match Config::from_lookup(|_| None) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("Web の確かめ: 既定の設定が読めません: {e}");
            return ExitCode::FAILURE;
        }
    };
    let app = Arc::new(WebApp::new(
        config,
        clock::system(),
        Arc::new(SharedCache::disabled()),
    ));
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", 0)).await {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("Web の確かめ: 待ち受けられません: {e}");
            return ExitCode::FAILURE;
        }
    };
    let addr = match listener.local_addr() {
        Ok(addr) => addr,
        Err(e) => {
            eprintln!("Web の確かめ: 待ち受けの口が分かりません: {e}");
            return ExitCode::FAILURE;
        }
    };
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = serve::serve(listener, app::router(app), async move {
        let _ = stopped.await;
    });
    let client = async move {
        let answer = sycs_web::probe::request(addr, "GET", sycs_web::health::PATH, &[]).await;
        let _ = stop.send(());
        answer
    };
    let (served, answer) = tokio::join!(server, client);
    if let Err(e) = served {
        eprintln!("Web の確かめ: 待ち受けが失敗しました: {e}");
        return ExitCode::FAILURE;
    }
    match answer {
        Ok(answer) if answer.status == 200 && answer.body == sycs_web::health::BODY.as_bytes() => {
            println!(
                "Web の確かめ: 応答を受け取りました（{} {}）",
                answer.status,
                String::from_utf8_lossy(&answer.body)
            );
            ExitCode::SUCCESS
        }
        Ok(answer) => {
            eprintln!(
                "Web の確かめ: 思っていた答えではありません（{} {}）",
                answer.status,
                String::from_utf8_lossy(&answer.body)
            );
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("Web の確かめ: 尋ねられませんでした: {e}");
            ExitCode::FAILURE
        }
    }
}
