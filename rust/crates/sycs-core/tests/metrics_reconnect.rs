//! メトリクスの報告（[`Reporter`]）が、答えなくなった Valkey の接続を使い続けないこと。
//!
//! Valkey のノードが落ちると、古い TCP 接続には切断の知らせが来ず、ConnectionManager は時間切れでは
//! つなぎ直さない。2026-12-09・12-10 の本番で、Valkey が 1〜2 分で戻ったあとも、管理画面・配信・Web の報告が
//! 約 15 分（カーネルが再送を諦めるまで）時間切れを続けた。ここでは、テストの中で立てた偽物の Valkey
//! （RESP を少しだけ話す）の 1 本目の接続を黙らせて、次の報告が新しい接続で届くことを確かめる。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use sycs_core::metrics::Reporter;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Default)]
struct Fake {
    /// 受けた接続の数。
    accepted: AtomicUsize,
    /// 立てば、1 本目の接続は読むだけで答えない（落ちたノードへの古い接続のまね）。
    mute_first: AtomicBool,
    /// 接続ごとの、答えたコマンドの名前（接続の番号, 名前）。
    answered: Mutex<Vec<(usize, String)>>,
}

/// 溜まった分から、RESP の配列（コマンド）を読めるだけ読む。読んだ分は `buf` から外す。
fn take_commands(buf: &mut Vec<u8>) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    loop {
        let mut pos = 0;
        let line = |pos: &mut usize, buf: &[u8]| -> Option<String> {
            let end = buf[*pos..].windows(2).position(|w| w == b"\r\n")? + *pos;
            let text = String::from_utf8_lossy(&buf[*pos..end]).to_string();
            *pos = end + 2;
            Some(text)
        };
        let Some(head) = line(&mut pos, &buf[..]) else {
            return out;
        };
        let Some(count) = head.strip_prefix('*').and_then(|n| n.parse::<usize>().ok()) else {
            panic!("RESP の配列ではない: {head:?}");
        };
        let mut parts = Vec::new();
        for _ in 0..count {
            let Some(size) = line(&mut pos, &buf[..]) else {
                return out;
            };
            let size: usize = size.trim_start_matches('$').parse().unwrap();
            if buf.len() < pos + size + 2 {
                return out;
            }
            parts.push(String::from_utf8_lossy(&buf[pos..pos + size]).to_string());
            pos += size + 2;
        }
        buf.drain(..pos);
        out.push(parts);
    }
}

fn reply(command: &str) -> &'static [u8] {
    match command.to_ascii_uppercase().as_str() {
        "INCRBY" => b":1\r\n",
        "PING" => b"+PONG\r\n",
        // SET・SETEX・CLIENT（つないだときの名乗り）など。
        _ => b"+OK\r\n",
    }
}

async fn start_fake() -> (String, Arc<Fake>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("redis://{}", listener.local_addr().unwrap());
    let fake = Arc::new(Fake::default());
    let shared = Arc::clone(&fake);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let index = shared.accepted.fetch_add(1, Ordering::SeqCst);
            let fake = Arc::clone(&shared);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    for command in take_commands(&mut buf) {
                        if index == 0 && fake.mute_first.load(Ordering::SeqCst) {
                            // 答えない（接続は開いたまま）。
                            continue;
                        }
                        let name = command.first().cloned().unwrap_or_default();
                        fake.answered
                            .lock()
                            .unwrap()
                            .push((index, name.to_ascii_uppercase()));
                        if sock.write_all(reply(&name)).await.is_err() {
                            return;
                        }
                    }
                }
            });
        }
    });
    (url, fake)
}

/// 答えた心拍（SET）の数。`fresh` なら 2 本目からの接続のぶん、でなければ 1 本目のぶん。
fn heartbeats(fake: &Fake, fresh: bool) -> usize {
    fake.answered
        .lock()
        .unwrap()
        .iter()
        .filter(|(index, name)| (*index > 0) == fresh && name == "SET")
        .count()
}

/// 答えなくなった接続は、1 回の失敗で捨て、次の報告は新しい接続で届く。
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_connection_is_dropped_after_one_failure() {
    let (url, fake) = start_fake().await;
    let reporter = Reporter::new("test", Some(&url)).with_instance("t1");

    reporter.report_once(&[("tasks", 1.0)]).await;
    assert_eq!(fake.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(heartbeats(&fake, false), 1, "1 回目の報告が届いていない");

    // 1 本目を黙らせる（Valkey のノードが落ちて、古い接続に何も返らなくなった）。
    fake.mute_first.store(true, Ordering::SeqCst);
    reporter.report_once(&[("tasks", 1.0)]).await;
    assert_eq!(heartbeats(&fake, false), 1);

    // Valkey は戻っている（新しい接続には答える）。次の報告は、古い接続を使い回さずにつなぎ直して届く。
    reporter.report_once(&[("tasks", 1.0)]).await;
    assert!(
        fake.accepted.load(Ordering::SeqCst) >= 2,
        "時間切れになった接続を使い回した（つなぎ直していない）"
    );
    assert_eq!(
        heartbeats(&fake, true),
        1,
        "つなぎ直したあとの報告が届いていない"
    );
}

/// 黙った接続でも、送れなかったカウンタは捨てずに、つなぎ直した次の報告で送る。
#[tokio::test(flavor = "multi_thread")]
async fn counters_survive_the_reconnect() {
    let (url, fake) = start_fake().await;
    let reporter = Reporter::new("test", Some(&url)).with_instance("t2");
    reporter.report_once(&[]).await;
    fake.mute_first.store(true, Ordering::SeqCst);
    reporter.counters().add("events", &Default::default(), 3);
    reporter.report_once(&[]).await;
    reporter.report_once(&[]).await;
    let increments: Vec<(usize, String)> = fake
        .answered
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, name)| name == "INCRBY")
        .cloned()
        .collect();
    assert_eq!(increments.len(), 1, "{increments:?}");
    assert!(
        increments[0].0 > 0,
        "黙った接続で送ったことになっている: {increments:?}"
    );
}
