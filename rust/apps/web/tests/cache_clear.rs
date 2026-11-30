//! 取り込み・修復のあとのキャッシュの消し方（`sycs_webapp::cache::Caches::clear_all`）が、Python の
//! `_clear_response_caches` と同じこと: 4 つの名前空間（history・latest・calculate・forecast）の一次を全部捨て、二次
//! （Valkey）は名前空間ごとに `SCAN 0 MATCH sycs:<名前空間>:* COUNT 256` をカーソルが 0 に戻るまで回して、見つかった鍵を
//! `DEL` する（Python の `services/shared_cache.py` の `clear_namespace`。1 ページ目で止めると消し残る）。
//!
//! RESP を話す偽物の Valkey（このテストの中で立てる。SCAN は 1 回に 2 つずつしか返さない）につないで、届いたコマンドと
//! 残った鍵を見る。ほかの名前空間の鍵（レート制限など）は消さない。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::Utc;
use serde_json::json;
use sycs_webapp::cache::Caches;
use sycs_webapp::clock::{Clock, FixedClock};
use sycs_webapp::shared::SharedCache;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// SCAN が 1 回に返す鍵の数（Python が頼む 256 より小さくして、ページをまたがせる）。
const PAGE: usize = 2;

/// 偽物の Valkey の中身と、届いたコマンド（つないだときの CLIENT などは控えない）。
#[derive(Default)]
struct Store {
    strings: BTreeMap<String, String>,
    /// SCAN の始め（カーソル 0）に一致した鍵の並び（MATCH ごと）。途中で DEL されても、始めにあった鍵は全部返す
    /// （本物の SCAN の約束）。
    scans: BTreeMap<String, Vec<String>>,
    commands: Vec<Vec<String>>,
}

type Shared = Arc<Mutex<Store>>;

/// RESP の要求を 1 つ読む（`*N\r\n$len\r\narg\r\n…`）。切れたら `None`。
async fn read_command<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Option<Vec<String>> {
    let mut line = String::new();
    if reader.read_line(&mut line).await.ok()? == 0 {
        return None;
    }
    let count: usize = line.trim_end().strip_prefix('*')?.parse().ok()?;
    let mut args = Vec::with_capacity(count);
    for _ in 0..count {
        let mut header = String::new();
        reader.read_line(&mut header).await.ok()?;
        let len: usize = header.trim_end().strip_prefix('$')?.parse().ok()?;
        let mut arg = vec![0u8; len + 2];
        reader.read_exact(&mut arg).await.ok()?;
        arg.truncate(len);
        args.push(String::from_utf8(arg).ok()?);
    }
    Some(args)
}

fn bulk(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(format!("${}\r\n", text.len()).as_bytes());
    out.extend_from_slice(text.as_bytes());
    out.extend_from_slice(b"\r\n");
}

/// 1 つのコマンドに答える（SET・SCAN・DEL。ほかは +OK）。SCAN のカーソルは、始めに控えた並びの中の位置。
fn answer(store: &mut Store, args: &[String]) -> Vec<u8> {
    let command = args[0].to_uppercase();
    if !matches!(command.as_str(), "CLIENT" | "HELLO" | "PING" | "SELECT") {
        let mut recorded = args.to_vec();
        recorded[0] = command.clone();
        store.commands.push(recorded);
    }
    let mut out = Vec::new();
    match command.as_str() {
        "SET" => {
            store.strings.insert(args[1].clone(), args[2].clone());
            out.extend_from_slice(b"+OK\r\n");
        }
        "SCAN" => {
            let cursor: usize = args[1].parse().unwrap();
            let pattern = args[3].clone();
            if cursor == 0 {
                let prefix = pattern.trim_end_matches('*');
                let matching: Vec<String> = store
                    .strings
                    .keys()
                    .filter(|key| key.starts_with(prefix))
                    .cloned()
                    .collect();
                store.scans.insert(pattern.clone(), matching);
            }
            let matching = store.scans.get(&pattern).cloned().unwrap_or_default();
            let page: Vec<String> = matching.iter().skip(cursor).take(PAGE).cloned().collect();
            let next = if cursor + PAGE >= matching.len() {
                0
            } else {
                cursor + PAGE
            };
            out.extend_from_slice(b"*2\r\n");
            bulk(&mut out, &next.to_string());
            out.extend_from_slice(format!("*{}\r\n", page.len()).as_bytes());
            for key in &page {
                bulk(&mut out, key);
            }
        }
        "DEL" => {
            let mut removed = 0;
            for key in &args[1..] {
                if store.strings.remove(key).is_some() {
                    removed += 1;
                }
            }
            out.extend_from_slice(format!(":{removed}\r\n").as_bytes());
        }
        _ => out.extend_from_slice(b"+OK\r\n"),
    }
    out
}

async fn serve_connection(stream: tokio::net::TcpStream, store: Shared) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    while let Some(args) = read_command(&mut reader).await {
        let out = answer(
            &mut store.lock().unwrap_or_else(PoisonError::into_inner),
            &args,
        );
        if write_half.write_all(&out).await.is_err() {
            return;
        }
    }
}

/// 偽物の Valkey を立て、つなぎ先の URL を返す。
async fn fake_valkey(store: Shared) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve_connection(stream, Arc::clone(&store)));
        }
    });
    format!("redis://{addr}/0")
}

const NAMESPACES: [&str; 4] = ["web:history", "web:latest", "web:calculate", "web:forecast"];

/// 4 つの名前空間の鍵を、ページをまたいで全部消し、ほかの鍵は残すこと。一次も全部捨てること。
#[tokio::test]
async fn clearing_deletes_every_page_of_the_four_namespaces() {
    let store: Shared = Arc::default();
    {
        let mut store = store.lock().unwrap();
        for namespace in NAMESPACES {
            for n in 0..5 {
                store
                    .strings
                    .insert(format!("sycs:{namespace}:key{n}"), "{}".to_string());
            }
        }
        for other in [
            "sycs:web:other:x",
            "sycs:ratelimit:api:default:198.51.100.7",
            "other:web:latest:x",
        ] {
            store.strings.insert(other.to_string(), "{}".to_string());
        }
    }
    let url = fake_valkey(Arc::clone(&store)).await;
    let shared = Arc::new(SharedCache::new(
        &url,
        Duration::from_secs(2),
        Duration::from_secs(30),
    ));
    let clock: Arc<dyn Clock> = Arc::new(FixedClock {
        now: Utc::now(),
        monotonic: 100.0,
    });
    let caches = Caches::new(20, 1800, &shared, &clock);
    for cache in [
        &caches.history,
        &caches.latest,
        &caches.calculate,
        &caches.forecast,
    ] {
        cache.set("local", json!(1), None).await;
    }
    store.lock().unwrap().commands.clear();
    caches.clear_all().await;

    for cache in [
        &caches.history,
        &caches.latest,
        &caches.calculate,
        &caches.forecast,
    ] {
        assert!(cache.is_empty(), "{} の一次が残っている", cache.namespace());
    }
    let left: Vec<String> = store.lock().unwrap().strings.keys().cloned().collect();
    assert_eq!(
        left,
        [
            "other:web:latest:x",
            "sycs:ratelimit:api:default:198.51.100.7",
            "sycs:web:other:x"
        ],
        "消し残りがあるか、消してはいけない鍵を消した"
    );
    let commands = store.lock().unwrap().commands.clone();
    // 名前空間ごとに、カーソル 0 から始め、返されたカーソルで続け、0 が返ったら止める（鍵 6 つ〔一次から書いた
    // 1 つ＋5 つ〕は 2 つずつで 3 ページ）。
    let scans: Vec<(String, String)> = commands
        .iter()
        .filter(|args| args[0] == "SCAN")
        .map(|args| {
            assert_eq!(
                args[2..],
                [
                    "MATCH".to_string(),
                    args[3].clone(),
                    "COUNT".to_string(),
                    "256".to_string()
                ]
            );
            (args[3].clone(), args[1].clone())
        })
        .collect();
    let mut wanted = Vec::new();
    for namespace in NAMESPACES {
        for cursor in ["0", "2", "4"] {
            wanted.push((format!("sycs:{namespace}:*"), cursor.to_string()));
        }
    }
    assert_eq!(scans, wanted);
    let deleted: usize = commands
        .iter()
        .filter(|args| args[0] == "DEL")
        .map(|args| args.len() - 1)
        .sum();
    assert_eq!(deleted, 24);
}
