//! 貴金属の値段のまとめ取り（`sycs_core::metal::MetalPrices::prices_per_gram`）が、本物の Python の
//! `services/metal_service.py` の `fetch_metal_prices_per_gram` と同じことをすること。
//!
//! 基準は `fixtures/metalprice/expected.json`（generate.py が、偽物の MetalpriceAPI を立てて本物の Python を当てた
//! もの）。ここでも同じ偽物（例ごとに決めた答えを返し、受けた要求を送られてきたまま控える）をテストの中に立て、
//! 例の calls を順に呼んで比べる:
//!
//! - API が受けた要求（場所と問い合わせ。覚えた値段を使ったときは送らない。まとめたときの `,` もそのまま）
//! - 答え: 取れた値段（コードと、Python の `repr` で書いた小数。並びも）か、失敗の種類（price・value・other）と文
//!   （例の `loose_error` は、文が Python の json・aiohttp の文なので種類だけ比べる）

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};
use sycs_core::metal::{MetalConfig, MetalError, MetalPrices};
use sycs_core::python_repr::repr_float;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/metalprice");

/// 偽物の API が返すものと、受けた要求。
#[derive(Default)]
struct Api {
    canned: Map<String, Value>,
    default_rates: Map<String, Value>,
    hits: Vec<String>,
}

type SharedApi = Arc<Mutex<Api>>;

fn read(name: &str) -> Value {
    let path = format!("{DIR}/{name}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{path} が読めません: {e}。基準はリポジトリに固定してある（作り直す道具は無い。docs/CI.ja.md の 3.）"
        )
    });
    serde_json::from_str(&text).unwrap()
}

/// 問い合わせの `currencies` の値（戻したもの。aiohttp の `request.query.get("currencies", "")`）。
fn currencies_of(target: &str) -> String {
    let query = target.split_once('?').map_or("", |(_, query)| query);
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("currencies="))
        .map(|raw| {
            percent_encoding::percent_decode_str(raw)
                .decode_utf8_lossy()
                .into_owned()
        })
        .unwrap_or_default()
}

/// その要求への答え（generate.py の `FakeApi.answer_for` と同じ）を、HTTP の応答にする。
fn reply(api: &Api, currencies: &str) -> Vec<u8> {
    let canned = api.canned.get(currencies).cloned().unwrap_or_else(|| {
        let mut rates = Map::new();
        for code in currencies.split(',') {
            if let Some(rate) = api.default_rates.get(code) {
                rates.insert(format!("JPY{code}"), rate.clone());
            }
        }
        json!({"json": {"success": true, "base": "JPY", "rates": rates}})
    });
    let body = match canned.get("json") {
        Some(value) => value.to_string(),
        None => canned["body"].as_str().unwrap_or("").to_string(),
    };
    let status = canned["status"].as_u64().unwrap_or(200);
    let content_type = canned["type"].as_str().unwrap_or("application/json");
    let mut head = format!("HTTP/1.1 {status} X\r\nConnection: close\r\n");
    if !content_type.is_empty() {
        head.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(body.as_bytes());
    bytes
}

/// 偽物の API を立てる。受けた要求の場所と問い合わせ（`/v1/latest?…`）を、送られてきたまま順に覚える。
async fn start_fake_api(api: SharedApi) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1/latest", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let api = Arc::clone(&api);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf).to_string();
                let target = head.split(' ').nth(1).unwrap_or("").to_string();
                let answer = {
                    let mut api = api.lock().unwrap();
                    let currencies = currencies_of(&target);
                    api.hits.push(target);
                    reply(&api, &currencies)
                };
                let _ = sock.write_all(&answer).await;
            });
        }
    });
    base
}

/// 誰も待ち受けていない口（いったん取って閉じる）。
async fn closed_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{addr}/v1/latest")
}

/// 失敗を、generate.py の `encode_error` の種類（price・value・other）と文にする。
fn error_json(error: &MetalError) -> Value {
    let kind = match error {
        MetalError::Price(_) => "price",
        MetalError::Value(_) => "value",
        MetalError::Other(_) => "other",
    };
    json!({"kind": kind, "message": error.to_string()})
}

/// 例を 1 つ回して、呼んだごとの（頼んだ金属・API が受けた要求・答え）を返す。
async fn run_case(expected: &Value, case: &Value) -> Vec<Value> {
    let api: SharedApi = Arc::default();
    {
        let mut api = api.lock().unwrap();
        api.default_rates = expected["default_rates"].as_object().unwrap().clone();
        api.canned = case["api"].as_object().cloned().unwrap_or_default();
    }
    let served = start_fake_api(Arc::clone(&api)).await;
    let base_url = if case["closed"] == true {
        closed_url().await
    } else {
        served
    };
    let ttl = case["ttl"]
        .as_f64()
        .unwrap_or_else(|| expected["default_ttl_seconds"].as_f64().unwrap());
    let prices = MetalPrices::new(MetalConfig {
        api_key: (case["no_key"] != true)
            .then(|| expected["api_key"].as_str().unwrap().to_string()),
        cache_ttl_seconds: ttl,
        base_url,
        timeout: Duration::from_secs(10),
    });
    let mut calls = Vec::new();
    for codes in case["calls"].as_array().unwrap() {
        let codes: Vec<&str> = codes
            .as_array()
            .unwrap()
            .iter()
            .map(|code| code.as_str().unwrap())
            .collect();
        let start = api.lock().unwrap().hits.len();
        let result = match prices.prices_per_gram(&codes).await {
            Ok(found) => {
                let pairs: Vec<Value> = found
                    .iter()
                    .map(|(code, price)| json!([code, repr_float(*price)]))
                    .collect();
                json!({"prices": pairs})
            }
            Err(error) => json!({"error": error_json(&error)}),
        };
        let hits = api.lock().unwrap().hits[start..].to_vec();
        calls.push(json!({"codes": codes, "hits": hits, "result": result}));
    }
    calls
}

/// Python の 1 回ぶんを、比べる形にする（失敗の型の名前は比べない。`loose_error` なら文も比べない）。
fn comparable(call: &Value, loose: bool) -> Value {
    let mut call = call.clone();
    if let Some(error) = call["result"]
        .get_mut("error")
        .and_then(Value::as_object_mut)
    {
        error.remove("type");
        if loose {
            error.remove("message");
        }
    }
    call
}

#[tokio::test]
async fn batches_match_python() {
    let cases = read("cases.json");
    let expected = read("expected.json");
    let wanted = expected["cases"].as_array().unwrap();
    let cases = cases["cases"].as_array().unwrap();
    assert_eq!(cases.len(), wanted.len(), "基準と例の数が違う");
    let mut wrong = Vec::new();
    for (case, want) in cases.iter().zip(wanted) {
        assert_eq!(case["name"], want["name"], "基準の並びが例の文書と違う");
        let loose = case["loose_error"] == true;
        let got: Vec<Value> = run_case(&expected, case)
            .await
            .iter()
            .map(|call| comparable(call, loose))
            .collect();
        let python: Vec<Value> = want["calls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|call| comparable(call, loose))
            .collect();
        if got != python {
            wrong.push(format!(
                "{}\n  py {}\n  rs {}",
                case["name"],
                Value::Array(python),
                Value::Array(got)
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} 例が Python と違う:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
