//! ステータス欄の書き換え（op 3）が、本物の serenity のシャードの係を通って、discord.py と同じ文字のままゲートウェイに
//! 届くこと（B12）。
//!
//! 偽物のゲートウェイ（`support::start_fake_gateway`）に本物の serenity の Client をつなぎ、READY まで進めてから、
//! Bot と同じ口（[`status::current_shard`] → [`status::update_once`]）でステータスを送る。偽物が受けた op 3 の枠を、
//! 基準で確かめた文字（[`status::presence_payload`]。discord.py が送るもの。`status_golden.rs`）と比べる。
//! 本物の Discord には出ない。

mod support;

use std::sync::Arc;
use std::time::Duration;

use serenity::all::{ClientBuilder, Context, EventHandler, GatewayIntents, Ready};
use serenity::async_trait;
use sycs_bot::status::{self, Gauges, Step};
use sycs_core::python_error::Crash;
use tokio::sync::Notify;

const BOT_ID: &str = "1350672236612288633";

/// READY が来たら鳴らす。
struct ReadySignal(Arc<Notify>);

#[async_trait]
impl EventHandler for ReadySignal {
    async fn ready(&self, _ctx: Context, _ready: Ready) {
        self.0.notify_one();
    }
}

/// 決まった値を返す測り手（CPU 1.0%・メモリ 2.0%）。
struct Fixed;

impl Gauges for Fixed {
    fn cpu_percent(&mut self) -> Result<f64, Crash> {
        Ok(1.0)
    }

    fn memory_percent(&mut self) -> Result<f64, Crash> {
        Ok(2.0)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_status_reaches_the_gateway_as_discord_py_sends_it() {
    let gateway = support::start_fake_gateway(BOT_ID).await;
    let ready = Arc::new(Notify::new());
    let http = support::http_to(&gateway.http_base);
    let mut client = ClientBuilder::new_with_http(http, GatewayIntents::empty())
        .event_handler(ReadySignal(Arc::clone(&ready)))
        .await
        .expect("Client を作れない");
    let manager = Arc::clone(&client.shard_manager);
    tokio::spawn(async move {
        let _ = client.start().await;
    });
    tokio::time::timeout(Duration::from_secs(30), ready.notified())
        .await
        .expect("偽物のゲートウェイで READY まで進まない");

    // READY のあとは、シャードの係が管理役に載っていて、つながっている（送れる）。
    let shard = status::current_shard(Arc::clone(&manager))
        .await
        .expect("シャードの係が管理役に無い");
    // heartbeat の応答はまだ無い（discord.py の inf と同じく N/A になる）。
    assert_eq!(shard.latency, None);
    let text = "Ping: N/A | CPU: 1.0% | MEM: 2.0%";
    let mut last = None;
    assert_eq!(
        status::update_once(Some(&shard), &mut Fixed, &mut last),
        Step::Sent(text.to_string())
    );
    let sent = gateway.frames_with_op(3, Duration::from_secs(10)).await;
    assert_eq!(sent, vec![status::presence_payload(text)]);

    // 同じ文字は送り直さない（ゲートウェイに 2 つ目の op 3 が来ない）。
    assert_eq!(
        status::update_once(Some(&shard), &mut Fixed, &mut last),
        Step::Same(text.to_string())
    );
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(gateway.frames_with_op(3, Duration::ZERO).await.len(), 1);
}
