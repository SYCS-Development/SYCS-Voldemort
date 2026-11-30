//! 共有キャッシュとレート制限が、Python の `services/shared_cache.py` と同じ鍵・同じ値の形・同じ手順で Valkey を使うこと。
//!
//! 切り替えの間は Python の Web と Rust の Web が同じ Valkey を使う（計画 10. と 11. の 8）。鍵か値の形が違うと、片方が
//! 書いた最新の値段を片方が読めない・読み違える、レート制限の窓が 2 つに分かれる、という形で食い違う。ここでは RESP を
//! 話す偽物の Valkey（このテストの中で立てる）に Rust の Web をつなぎ、届いたコマンドと書いた値を、Python の書き方
//! （`json.dumps(…, ensure_ascii=False, separators=(",", ":"))`・`SET … EX`・ZSET の 4 つを 1 往復）と比べる。
//! Valkey が落ちているときは、プロセス内のキャッシュと窓だけで同じ答えを返すことも確かめる。

mod support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, Method};
use serde_json::{Value, json};
use sycs_webapp::app::{Incoming, WebApp};
use sycs_webapp::config::Config;
use sycs_webapp::shared::SharedCache;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use support::{FakePrices, MONOTONIC};

/// 偽物の Valkey の中身と、届いたコマンド（つないだときの CLIENT などは控えない）。
#[derive(Default)]
struct Store {
    strings: HashMap<String, String>,
    expires: HashMap<String, String>,
    zsets: HashMap<String, Vec<(f64, String)>>,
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

fn int(out: &mut Vec<u8>, value: usize) {
    out.extend_from_slice(format!(":{value}\r\n").as_bytes());
}

/// redis のスコアの書き方（`-inf`・`+inf`・小数）を読む。
fn score(text: &str) -> f64 {
    match text {
        "-inf" => f64::NEG_INFINITY,
        "+inf" | "inf" => f64::INFINITY,
        other => other.parse().unwrap(),
    }
}

/// 1 つのコマンドに答える（Web が使うものだけ。ほかは +OK）。
fn answer(store: &mut Store, args: &[String]) -> Vec<u8> {
    let command = args[0].to_uppercase();
    if command != "CLIENT" && command != "HELLO" && command != "PING" && command != "SELECT" {
        let mut recorded = args.to_vec();
        recorded[0] = command.clone();
        store.commands.push(recorded);
    }
    let mut out = Vec::new();
    match command.as_str() {
        "GET" => match store.strings.get(&args[1]) {
            Some(value) => bulk(&mut out, value),
            None => out.extend_from_slice(b"$-1\r\n"),
        },
        "SET" => {
            store.strings.insert(args[1].clone(), args[2].clone());
            if args.len() >= 5 && args[3].eq_ignore_ascii_case("EX") {
                store.expires.insert(args[1].clone(), args[4].clone());
            }
            out.extend_from_slice(b"+OK\r\n");
        }
        "ZREMRANGEBYSCORE" => {
            let (low, high) = (score(&args[2]), score(&args[3]));
            let set = store.zsets.entry(args[1].clone()).or_default();
            let before = set.len();
            set.retain(|(s, _)| *s < low || *s > high);
            int(&mut out, before - set.len());
        }
        "ZCARD" => {
            let count = store.zsets.get(&args[1]).map_or(0, Vec::len);
            int(&mut out, count);
        }
        "ZADD" => {
            let set = store.zsets.entry(args[1].clone()).or_default();
            set.retain(|(_, member)| *member != args[3]);
            set.push((score(&args[2]), args[3].clone()));
            int(&mut out, 1);
        }
        "ZREM" => {
            let set = store.zsets.entry(args[1].clone()).or_default();
            let before = set.len();
            set.retain(|(_, member)| *member != args[2]);
            int(&mut out, before - set.len());
        }
        "EXPIRE" => {
            store.expires.insert(args[1].clone(), args[2].clone());
            int(&mut out, 1);
        }
        "SCAN" => {
            // MATCH は「頭が同じ」（`…*`）だけを使う。1 ページで全部返す。
            let prefix = args[3].trim_end_matches('*');
            let mut keys: Vec<String> = store
                .strings
                .keys()
                .chain(store.zsets.keys())
                .filter(|key| key.starts_with(prefix))
                .cloned()
                .collect();
            keys.sort();
            out.extend_from_slice(b"*2\r\n");
            bulk(&mut out, "0");
            out.extend_from_slice(format!("*{}\r\n", keys.len()).as_bytes());
            for key in &keys {
                bulk(&mut out, key);
            }
        }
        "DEL" => {
            let mut removed = 0;
            for key in &args[1..] {
                if store.strings.remove(key).is_some() || store.zsets.remove(key).is_some() {
                    removed += 1;
                }
            }
            int(&mut out, removed);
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

const NOW: &str = "2026-11-28T10:00:00+09:00";
const LATEST_KEY: &str = "sycs:web:latest:latest:2026-11-28";
const BUCKET: &str = "sycs:ratelimit:api:calculate:198.51.100.7";

fn config() -> Config {
    let env: HashMap<&str, &str> = HashMap::from([
        ("ALLOWED_HOSTS", "testserver"),
        ("API_CALCULATE_RATE_LIMIT_PER_MINUTE", "5"),
        ("API_RATE_LIMIT_PER_MINUTE", "8"),
    ]);
    Config::from_lookup(move |key| env.get(key).map(|value| (*value).to_string())).unwrap()
}

fn rows() -> Value {
    json!({"load_latest_rows": {
        "gold": {"$row": {"snapshot_date": {"$date": "2026-11-27"},
                          "price_per_gram": {"$decimal": "21345.6789"},
                          "delta_from_previous": {"$decimal": "-123.4500"}}},
        "silver": {"$row": {"snapshot_date": {"$date": "2026-11-27"},
                            "price_per_gram": {"$decimal": "265.4321"},
                            "delta_from_previous": null}}
    }})
}

fn app(url: &str, service: &Value) -> (Arc<WebApp>, Arc<FakePrices>) {
    let data = json!({"now": NOW});
    let shared = SharedCache::new(url, Duration::from_secs(2), Duration::from_secs(30));
    let prices = Arc::new(FakePrices::from_service(service));
    let app = WebApp::new(config(), Arc::new(support::clock(&data)), Arc::new(shared))
        .with_prices(Arc::clone(&prices) as Arc<dyn sycs_webapp::store::PriceStore>);
    (Arc::new(app), prices)
}

fn calculate(query: &str) -> Incoming {
    let mut headers = HeaderMap::new();
    headers.insert("host", HeaderValue::from_static("testserver"));
    Incoming {
        method: Method::GET,
        path: "/api/prices/calculate".to_string(),
        query: Some(query.to_string()),
        headers,
        body: Bytes::new(),
        client: Some("198.51.100.7".to_string()),
        scheme: "http".to_string(),
    }
}

fn commands(store: &Shared) -> Vec<Vec<String>> {
    store
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .commands
        .clone()
}

/// 1 回の計算で、レート制限の ZSET の 4 つ → 最新の値段の GET・SET → 計算の GET・SET を、Python と同じ鍵と値で送ること。
#[tokio::test]
async fn calculate_uses_the_shared_cache_like_python() {
    let store: Shared = Arc::default();
    let url = fake_valkey(Arc::clone(&store)).await;
    let (app, prices) = app(&url, &rows());
    let reply = app.respond(calculate("metal=gold&grams=10")).await;
    assert_eq!(
        reply.status,
        200,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    assert_eq!(prices.take(), ["load_latest_rows"]);
    let sent = commands(&store);
    let names: Vec<&str> = sent.iter().map(|args| args[0].as_str()).collect();
    assert_eq!(
        names,
        [
            "ZREMRANGEBYSCORE",
            "ZCARD",
            "ZADD",
            "EXPIRE",
            "GET",
            "SET",
            "GET",
            "SET"
        ]
    );
    // レート制限: 窓の外（いま − 60 秒）を落とし、数え、自分を足し、窓＋1 秒の期限。score は Python の repr。
    let cutoff = sycs_core::python_repr::repr_float(MONOTONIC - 60.0);
    let now = sycs_core::python_repr::repr_float(MONOTONIC);
    assert_eq!(
        sent[0],
        [
            "ZREMRANGEBYSCORE".to_string(),
            BUCKET.to_string(),
            "-inf".to_string(),
            cutoff
        ]
    );
    assert_eq!(sent[1], ["ZCARD".to_string(), BUCKET.to_string()]);
    assert_eq!(sent[2][1..3], [BUCKET.to_string(), now.clone()]);
    let member = &sent[2][3];
    let (at, id) = member.split_once(':').unwrap();
    assert_eq!(at, now);
    assert!(
        id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "{member}"
    );
    assert_eq!(
        sent[3],
        ["EXPIRE".to_string(), BUCKET.to_string(), "61".to_string()]
    );
    // 最新の値段: 値段は文字のまま、無い金属は null、鍵は JST の今日。
    assert_eq!(sent[4], ["GET".to_string(), LATEST_KEY.to_string()]);
    assert_eq!(sent[5][1], LATEST_KEY);
    assert_eq!(
        sent[5][2],
        concat!(
            r#"{"gold":{"date":"2026-11-27","price_per_gram":"21345.6789","delta_from_previous":"-123.4500"},"#,
            r#""silver":{"date":"2026-11-27","price_per_gram":"265.4321","delta_from_previous":null},"#,
            r#""platinum":{"date":null,"price_per_gram":null,"delta_from_previous":null}}"#
        )
    );
    assert_eq!(sent[5][3..], ["EX".to_string(), "20".to_string()]);
    // 計算: 鍵は行の日付・金属・グラムの小数 4 桁。値は答えの本文と同じ文字。
    let calculate_key = "sycs:web:calculate:calculate:2026-11-27:gold:10.0000";
    assert_eq!(sent[6], ["GET".to_string(), calculate_key.to_string()]);
    assert_eq!(sent[7][1], calculate_key);
    assert_eq!(sent[7][2].as_bytes(), reply.body.as_slice());
    assert_eq!(sent[7][3..], ["EX".to_string(), "20".to_string()]);
}

/// Python の Web が書いた最新の値段と計算の答えを、そのまま読んで使うこと（置き場は読まない）。
#[tokio::test]
async fn values_written_by_python_are_read() {
    let store: Shared = Arc::default();
    {
        let mut store = store.lock().unwrap();
        store.strings.insert(
            LATEST_KEY.to_string(),
            r#"{"gold":{"date":"2026-11-27","price_per_gram":"100.0000","delta_from_previous":null},"silver":{"date":null,"price_per_gram":null,"delta_from_previous":null},"platinum":{"date":null,"price_per_gram":null,"delta_from_previous":null}}"#.to_string(),
        );
        store.strings.insert(
            "sycs:web:calculate:calculate:2026-11-27:gold:3.0000".to_string(),
            r#"{"metal":"gold","from":"python"}"#.to_string(),
        );
    }
    let url = fake_valkey(Arc::clone(&store)).await;
    let (app, prices) = app(&url, &json!({}));
    let reply = app.respond(calculate("metal=gold&grams=2")).await;
    assert_eq!(
        reply.status,
        200,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(body["price_per_gram"], json!(100.0));
    assert_eq!(body["pure_value"], json!(200));
    assert_eq!(body["by_purity"]["18K"], json!(150));
    let cached = app.respond(calculate("metal=gold&grams=3")).await;
    assert_eq!(cached.body, br#"{"metal":"gold","from":"python"}"#);
    let missing = app.respond(calculate("metal=silver&grams=1")).await;
    assert_eq!(missing.status, 503);
    assert!(
        prices.take().is_empty(),
        "共有キャッシュに値があるのに置き場を読んだ"
    );
}

/// 窓が上限に達していたら 429 にして足した 1 件を ZREM で消し、窓の外の古い印は数えないこと。
#[tokio::test]
async fn the_shared_window_refuses_and_takes_back_its_mark() {
    let store: Shared = Arc::default();
    {
        let mut store = store.lock().unwrap();
        let inside: Vec<(f64, String)> = (0..5)
            .map(|i| (MONOTONIC - 10.0, format!("in{i}")))
            .collect();
        store.zsets.insert(BUCKET.to_string(), inside);
    }
    let url = fake_valkey(Arc::clone(&store)).await;
    let (app, _prices) = app(&url, &rows());
    let refused = app.respond(calculate("metal=gold&grams=1")).await;
    assert_eq!(refused.status, 429);
    assert_eq!(refused.header("retry-after"), Some("60"));
    let sent = commands(&store);
    let last = sent.last().unwrap();
    assert_eq!(last[0], "ZREM");
    assert_eq!(last[2], sent[2][3], "足した印と違う印を消した");
    assert_eq!(store.lock().unwrap().zsets[BUCKET].len(), 5);
    // 窓の外（60 秒より前）の印だけなら、落としてから数えるので通る。
    {
        let mut store = store.lock().unwrap();
        let old: Vec<(f64, String)> = (0..5)
            .map(|i| (MONOTONIC - 61.0, format!("old{i}")))
            .collect();
        store.zsets.insert(BUCKET.to_string(), old);
    }
    let allowed = app.respond(calculate("metal=gold&grams=1")).await;
    assert_eq!(allowed.status, 200);
    assert_eq!(store.lock().unwrap().zsets[BUCKET].len(), 1);
}

/// Valkey に届かなくても、プロセス内のキャッシュと窓で同じ答えを返すこと（2 回目は置き場を読まず、6 回目は 429）。
#[tokio::test]
async fn a_dead_valkey_falls_back_to_the_process() {
    let (app, prices) = app("redis://127.0.0.1:1/0", &rows());
    let mut statuses = Vec::new();
    for _ in 0..6 {
        statuses.push(app.respond(calculate("metal=gold&grams=1")).await.status);
    }
    assert_eq!(statuses, [200, 200, 200, 200, 200, 429]);
    assert_eq!(prices.take(), ["load_latest_rows"]);
}
