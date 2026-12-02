//! SYCS-Voldemort の Discord Bot（serenity）。discord.py の Bot（`main.py`）を置き換える。
//!
//! 移行中は機能を 1 つずつ移す（順番は移行トラッカー）。今あるのは骨組みだけ。
//!
//! - ログ: `<SETTINGS_DIR>/logs/<BOT_PROCESS_NAME>.log` と `.jsonl`（Python と同じ形）
//! - 死活と数値: Valkey へ（管理画面の `/metrics` に `sycs_up{app="<BOT_PROCESS_NAME>"}` が出る）
//! - ギルドごとの設定: Postgres から読み、変更は通知で受け取る。起動時に保存済みの null を落とす
//! - 管理画面からの依頼: 30 秒ごとに取り出す（表が無ければ最初に作る。知らない用途は警告して捨てる）
//! - ゲートウェイにつなぐのは 1 つだけ: つなぐ前に `sycs_runtime` で担当を決める（[`sycs_bot::gateway_leader`]）
//!
//! 起動の順番には意味がある。**設定を読めるまで Discord にはつながない。** つないでから
//! 設定が空だと、セキュリティの機能が全部切れたように振る舞い、誰も気づかない。設定を読めたら、
//! **担当になれるまで Discord にはつながない**（Bot を 2 つ動かしても、同じイベントを二重に扱わない）。

use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serenity::Client;
use serenity::all::ShardManager;
use songbird::SerenityInit;
use sqlx::postgres::PgPoolOptions;
use sycs_core::env::Env;
use sycs_core::metrics::{Reporter, instance_name};
use sycs_core::settings::{CacheOptions, SettingsCache};
use tokio::sync::watch;
use tracing::{error, info, warn};

use sycs_bot::config::{self, BotConfig};
use sycs_bot::gateway_leader::{self, BOT_GATEWAY_LOCK_KEY, Election, Lost, Timing};
use sycs_bot::handler::{AppState, Handler};

/// 担当を確かめられなくなって止まるとき、シャードを閉じるのを待つ上限。次の担当がつなぐまでの余り
/// （[`gateway_leader::SHUTDOWN_MARGIN`]）に収める。
const LOST_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// 担当を確かめられなくなって止まるとき、シャードを閉じたあと、Discord との接続が終わるのを待つ上限。
const LOST_CLIENT_TIMEOUT: Duration = Duration::from_secs(2);
/// 止めるとき、表に「下りた」と書いてロックを外すのを待つ上限（docker stop は合図から 10 秒で殺す）。
const RELEASE_TIMEOUT: Duration = Duration::from_secs(3);

/// Discord との接続が、どう終わったか。
enum Ended {
    /// 接続が終わった（止める合図で閉じた・誤りで終わった〔誤りの文〕）。
    Gateway(Result<(), String>),
    /// 担当を確かめられなくなった。
    Lost(Lost),
}

#[tokio::main]
async fn main() -> ExitCode {
    let env = Env::from_process();
    let (log_dir, process_name) = config::log_target(&env);
    if let Err(e) = sycs_core::log::init(&log_dir, &process_name) {
        eprintln!("ログの置き場を開けません（{}）: {e}", log_dir.display());
        return ExitCode::FAILURE;
    }
    // ログを受け渡しの DB の表（app_log）へも送る（ファイルにも書き続ける。sycs_core::log_db）。
    let _log_db = sycs_core::log_db::attach_from_env(&env);
    let config = match BotConfig::from_env(&env) {
        Ok(config) => config,
        Err(e) => {
            error!("{e}");
            return ExitCode::FAILURE;
        }
    };
    info!(process = %config.process_name, "Bot を起動します");

    // つなぐのは最初に使うとき（connect_lazy）。つながらないことの扱いは下の設定の
    // 読み込みが決める。
    let pool = match PgPoolOptions::new()
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(10))
        .connect_lazy(&sycs_core::db::user_state_url(&env))
    {
        Ok(pool) => pool,
        Err(e) => {
            error!("データベースの接続先が読めません: {e}");
            return ExitCode::FAILURE;
        }
    };
    let Some(settings) = wait_for_settings(&pool, &config).await else {
        error!(
            "設定を {} 秒以内に読み込めませんでした。空の設定では動かないので止まります",
            config.settings_load_timeout.as_secs()
        );
        return ExitCode::FAILURE;
    };

    // ここからは、止める合図（SIGTERM・Ctrl+C）を受けたら行儀よく抜ける（担当を待っている間も）。
    let stop = watch_stop_signal();
    let mut leadership = if config.elects_leader() {
        let runtime = match sycs_core::db::runtime_pool(&env) {
            Ok(pool) => pool,
            Err(e) => {
                error!("受け渡しの DB（sycs_runtime）の接続先が読めません: {e}");
                return ExitCode::FAILURE;
            }
        };
        let election = Election::new(
            runtime,
            BOT_GATEWAY_LOCK_KEY,
            gateway_leader::holder_name(&env),
            Timing::from_grace(config.leader_grace),
        );
        info!(
            holder = %election.holder(),
            "Discord のゲートウェイにつなぐ担当を取りに行きます（取れるまではつなぎません）"
        );
        let mut stopping = stop.clone();
        tokio::select! {
            won = election.win() => Some(won),
            () = stopped(&mut stopping) => {
                info!("止める合図を受けました（Discord にはまだつないでいません）");
                return ExitCode::SUCCESS;
            }
        }
    } else {
        if config.only_guild_id.is_some() {
            info!(
                "BOT_ONLY_GUILD_ID が設定されているので、ゲートウェイにつなぐ担当の決め方には加わりません"
            );
        } else {
            warn!(
                "BOT_LEADER_ELECTION=false: 担当を決めずに Discord へつなぎます（同じトークンの Bot を 2 つ動かすと、両方が同じイベントを扱います）"
            );
        }
        None
    };

    // 保存済みの null を起動時にまとめて落とす（Python の main.py と同じ）。書き換えのたびにも
    // 落としているが、誰も書き換えないギルドには古い null が残り続ける。失敗しても止まらない
    // （次に誰かが書けばそのギルドは揃う。読む側は null を未設定として扱う）。担当を待っている Bot は
    // 書かない（つなぐ Bot だけが書く）。
    match settings.drop_stored_nulls().await {
        Ok(0) => {}
        Ok(n) => info!("設定から null を {n} 件取り除きました"),
        Err(e) => warn!("保存済みの null を取り除けませんでした（このまま続けます）: {e}"),
    }

    // DJAudio の置き場（受け渡しの DB の表。つなぐのは最初に使うとき）。担当の確かめとは別の束。
    let djaudio_store = match sycs_bot::djaudio::store_from_env(&env) {
        Ok(store) => store,
        Err(e) => {
            error!("DJAudio の置き場（sycs_runtime）の接続先が読めません: {e}");
            if let Some(leadership) = leadership {
                release(leadership).await;
            }
            return ExitCode::FAILURE;
        }
    };
    let state = Arc::new(AppState::new(
        config.clone(),
        pool,
        settings,
        // 心拍（hb:bot:<台>）を書くのは、ゲートウェイにつないだ担当だけ（ready のあと。handler.rs）。
        Arc::new(
            Reporter::new(&config.process_name, config.valkey_url.as_deref())
                .with_instance(&instance_name(&env, &config.process_name)),
        ),
        djaudio_store,
    ));
    let mut client = match Client::builder(&config.token, config::intents())
        .event_handler(Handler::new(Arc::clone(&state)))
        .register_songbird_with(Arc::clone(&state.songbird))
        .await
    {
        Ok(client) => client,
        Err(e) => {
            error!("Discord のクライアントを作れません: {e}");
            if let Some(leadership) = leadership {
                release(leadership).await;
            }
            return ExitCode::FAILURE;
        }
    };
    let shard_manager = Arc::clone(&client.shard_manager);
    state.set_shard_manager(Arc::clone(&shard_manager));
    state.voice_out.set_cache(Arc::clone(&client.cache));
    if *stop.borrow() {
        info!("止める合図を受けました（Discord にはまだつないでいません）");
        if let Some(leadership) = leadership {
            release(leadership).await;
        }
        return ExitCode::SUCCESS;
    }
    tokio::spawn(shutdown_on_signal(stop, Arc::clone(&shard_manager)));

    let mut start = std::pin::pin!(client.start());
    let ended = match leadership.as_mut() {
        // 担当なら、つないでいる間ずっと確かめる。確かめられなくなったら、接続が終わるのを待たずに抜ける。
        Some(leadership) => tokio::select! {
            ended = &mut start => Ended::Gateway(ended.map_err(|e| e.to_string())),
            lost = leadership.watch() => Ended::Lost(lost),
        },
        None => Ended::Gateway((&mut start).await.map_err(|e| e.to_string())),
    };
    match ended {
        Ended::Gateway(result) => {
            let code = match result {
                Ok(()) => {
                    info!("Bot を止めました");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    error!("Discord との接続が終わりました: {e}");
                    ExitCode::FAILURE
                }
            };
            // ゲートウェイを閉じてから、表に「下りた」と書いてロックを外す（次の Bot が待たずにつなげる）。
            if let Some(leadership) = leadership {
                release(leadership).await;
            }
            code
        }
        Ended::Lost(lost) => {
            // 次の担当は、こちらの最後の確かめから BOT_LEADER_GRACE_SECONDS 経つとつなぐ。それまでに抜け終わる。
            // 表に「下りた」は書かない（DB に届かない・ほかの Bot が担当になっているかもしれない）。
            // 担当を失うのは DB の瞬断などで起きうる。起こし直されて自分で戻るので WARNING。
            warn!(
                "{lost}。ほかの Bot が引き継いでも二重につながないよう、Discord から抜けて止まります（終了コード {}。compose・k8s が起こし直し、担当を取りに行くところからやり直します）",
                gateway_leader::LOST_EXIT_CODE
            );
            if tokio::time::timeout(LOST_SHUTDOWN_TIMEOUT, shard_manager.shutdown_all())
                .await
                .is_err()
            {
                warn!(
                    "シャードを {} 秒で閉じ終わりませんでした。このまま止まります",
                    LOST_SHUTDOWN_TIMEOUT.as_secs()
                );
            }
            let _ = tokio::time::timeout(LOST_CLIENT_TIMEOUT, &mut start).await;
            ExitCode::from(gateway_leader::LOST_EXIT_CODE)
        }
    }
}

/// 担当を下りる（[`gateway_leader::Leadership::release`]。止める合図から殺されるまでの間に収める）。
async fn release(leadership: gateway_leader::Leadership) {
    if tokio::time::timeout(RELEASE_TIMEOUT, leadership.release())
        .await
        .is_err()
    {
        warn!(
            "Bot の担当を {} 秒で下り終わりませんでした（ロックは、このプロセスが終われば Postgres が外す）",
            RELEASE_TIMEOUT.as_secs()
        );
    }
}

/// 設定を読めるまで、間を空けて繰り返す。`settings_load_timeout` を過ぎたら諦める。
async fn wait_for_settings(pool: &sqlx::PgPool, config: &BotConfig) -> Option<Arc<SettingsCache>> {
    let started = Instant::now();
    let mut delay = Duration::from_secs(1);
    loop {
        let options = CacheOptions {
            write_timeout: config.settings_write_timeout,
            ..CacheOptions::new(config.settings_poll_interval)
        };
        match SettingsCache::start_with(pool.clone(), options).await {
            Ok(cache) => return Some(cache),
            Err(e) if started.elapsed() + delay < config.settings_load_timeout => {
                warn!(
                    "設定を読み込めません（{} 秒後にやり直します）: {e}",
                    delay.as_secs()
                );
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(10));
            }
            Err(e) => {
                warn!("設定を読み込めません（やり直す時間が尽きたので、ここでやめます）: {e}");
                return None;
            }
        }
    }
}

/// SIGTERM（docker stop）か Ctrl+C を受けたら真になる合図。
fn watch_stop_signal() -> watch::Receiver<bool> {
    let (sender, receiver) = watch::channel(false);
    tokio::spawn(async move {
        wait_for_signal().await;
        let _ = sender.send(true);
        // 送り手を落とさない（受け手の待ちは、送り手が無くなると誤りで返る）。
        std::future::pending::<()>().await;
    });
    receiver
}

/// 止める合図が来るまで待つ。
async fn stopped(stop: &mut watch::Receiver<bool>) {
    if stop.wait_for(|stopping| *stopping).await.is_err() {
        // 合図を待てない（送り手が無い）。止める合図は来ないものとして待ち続ける。
        std::future::pending::<()>().await;
    }
}

/// SIGTERM か Ctrl+C を待つ。
async fn wait_for_signal() {
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(e) => {
                warn!("SIGTERM を待てません（Ctrl+C だけで止まります）: {e}");
                std::future::pending::<()>().await;
            }
        }
    };
    tokio::select! {
        _ = terminate => info!("SIGTERM を受けました。止めます"),
        _ = tokio::signal::ctrl_c() => info!("Ctrl+C を受けました。止めます"),
    }
}

/// 止める合図を受けたら、Discord から行儀よく抜ける（シャードを閉じると `client.start()` が返り、担当なら
/// そのあと「下りた」と書いてロックを外す）。
///
/// 抜けずに落ちると、Discord 側では Bot がしばらく「オンライン」のまま残り、VC にも
/// 居座ったように見える。
async fn shutdown_on_signal(mut stop: watch::Receiver<bool>, shard_manager: Arc<ShardManager>) {
    stopped(&mut stop).await;
    shard_manager.shutdown_all().await;
}
