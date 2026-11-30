//! 公開サイトの API の基準（`fixtures/<名前>/expected.json`。`fixtures/web_harness.py` が本物の Python の Web を
//! starlette の TestClient で叩いて作った）と、Rust の答えを突き合わせる道具。
//!
//! 例ごとに新しい app（キャッシュとレート制限が空。Valkey は使わない）を作り、要求を 1 つずつ [`WebApp::respond`] に
//! 渡して、状態・見出し・本文と、偽物の置き場に届いた呼び出し（関数の名前と引数）を比べる（計画の 8.1）:
//!
//! - 設定は基準の `env` から組む。時計は基準の `now` に止める（単調な時計も止める。1 つの例は窓の 60 秒より十分短い）
//! - 要求: method・target（パスと問い合わせ。Python が実際に送ったもの）・見出し（`host` が無ければ TestClient と同じ
//!   `testserver`）。接続元は基準の `client`（uvicorn が直したあとの値として差し込む）
//! - 見出しは名前の順に並べて、Python の見出しと全部同じ値であること（`allow` は語を並べ直す）。本文はバイトまで
//!   （HEAD は比べない。hyper も本文を送らない）
//! - **圧縮は nginx に任せる**（計画 11. の 4）ので、Python が gzip で返した例は、圧縮しないときの見出し
//!   （`content-encoding` を除き、本文の長さの `content-length` を足したもの）と比べる
//! - 置き場への呼び出しは、Python の道具と同じ形（`{"fn", "args", "kwargs"}`。DB のセッションは `{"$session": true}`）
//!   で控えて比べる
//!
//! 使わない道具があるテストもあるので、未使用の警告は止めてある。
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{Map, Value, json};
use sycs_web::reply::Reply;
use sycs_webapp::app::{Incoming, WebApp};
use sycs_webapp::clock::FixedClock;
use sycs_webapp::config::Config;
use sycs_webapp::errors::Crash;
use sycs_webapp::shared::SharedCache;
use sycs_webapp::store::{History, HistoryPoint, LatestRow, LatestRows, PriceStore, StoreFuture};

/// 例の単調な時計（どの値でもよい。止めておく）。
pub const MONOTONIC: f64 = 1000.5;

/// 基準を読む。
pub fn expected(name: &str) -> Value {
    let path = format!(
        "{}/tests/fixtures/{name}/expected.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "基準が読めません（{path}）: {e}。基準はリポジトリに固定してある（作り直す道具は無い。docs/CI.ja.md の 3.）"
        )
    });
    serde_json::from_str(&text).unwrap()
}

/// 基準の `env` から設定を組む（ほかの環境変数は無いものとする。Python の道具も全部消してから入れる）。
pub fn config(data: &Value) -> Config {
    let env: BTreeMap<String, String> = data["env"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, value)| (key.clone(), value.as_str().unwrap().to_string()))
        .collect();
    Config::from_lookup(move |key| env.get(key).cloned()).unwrap()
}

/// 基準の `now` に止めた時計。
pub fn clock(data: &Value) -> FixedClock {
    let now = DateTime::parse_from_rfc3339(data["now"].as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    FixedClock {
        now,
        monotonic: MONOTONIC,
    }
}

/// 例の印（`$date`・`$decimal`）を読んだ文字（日付と Decimal は文字のまま持つ）。
fn marked(value: &Value, mark: &str) -> Option<String> {
    value.get(mark).and_then(Value::as_str).map(str::to_string)
}

/// `YYYY-MM-DD` の日付。
fn day(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
}

/// 例の service の 1 つの関数の答え（書いていなければ、呼ばれたときに止める印の誤り。`{"$raise": 型, "message": 文}`
/// ならその例外。ほかは `read` で読む）。
fn answer<T>(service: &Value, name: &str, read: impl Fn(&Value) -> T) -> Result<T, Crash> {
    match service.get(name) {
        None => Err(Crash::new(
            "NotInTheCase",
            format!("例に書いていない {name}"),
        )),
        Some(spec) if spec.get("$raise").is_some() => Err(Crash::new(
            spec["$raise"].as_str().unwrap(),
            spec["message"].as_str().unwrap_or_default(),
        )),
        Some(spec) => Ok(read(spec)),
    }
}

/// 偽物の値段の置き場。例の service の `load_latest_rows`・`load_history`・`load_earliest_snapshot_date` を返し、
/// 呼ばれた関数と引数を控える。
pub struct FakePrices {
    rows: Result<LatestRows, Crash>,
    history: Result<History, Crash>,
    earliest: Result<Option<NaiveDate>, Crash>,
    calls: Mutex<Vec<Value>>,
}

impl FakePrices {
    /// 例の service から作る（`load_latest_rows` は `{"金属": {"$row": {...}}}`、`load_history` は
    /// `{"金属": [{"date", "price_per_gram", "delta_from_previous"}]}`、`load_earliest_snapshot_date` は
    /// `{"$date": …}` か null）。
    pub fn from_service(service: &Value) -> Self {
        let rows: Result<LatestRows, Crash> = answer(service, "load_latest_rows", |spec| {
            spec.as_object()
                .unwrap()
                .iter()
                .map(|(metal, row)| (metal.clone(), latest_row(&row["$row"])))
                .collect()
        });
        let history = answer(service, "load_history", history_of);
        let earliest = answer(service, "load_earliest_snapshot_date", |spec| {
            marked(spec, "$date").map(|date| day(&date))
        });
        Self {
            rows,
            history,
            earliest,
            calls: Mutex::new(Vec::new()),
        }
    }

    /// 控えた呼び出しを、Python の道具と同じ形で取り出す。
    pub fn take_calls(&self) -> Vec<Value> {
        std::mem::take(&mut *self.calls.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// 控えた呼び出しの、関数の名前だけを取り出す。
    pub fn take(&self) -> Vec<String> {
        self.take_calls()
            .iter()
            .map(|call| call["fn"].as_str().unwrap().to_string())
            .collect()
    }

    /// 呼び出しを控える（1 つ目の引数は DB のセッション）。
    fn record(&self, name: &str, mut args: Vec<Value>, kwargs: Value) {
        args.insert(0, json!({"$session": true}));
        let call = json!({"fn": name, "args": args, "kwargs": kwargs});
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call);
    }
}

fn latest_row(row: &Value) -> LatestRow {
    let date = marked(&row["snapshot_date"], "$date").unwrap();
    LatestRow {
        snapshot_date: day(&date),
        price_per_gram: marked(&row["price_per_gram"], "$decimal").unwrap(),
        delta_from_previous: marked(&row["delta_from_previous"], "$decimal"),
    }
}

/// 例の `load_history`（金属ごとの日次。値段は小数点つきの数で書く。本物の `load_history` も float を返す）。
fn history_of(spec: &Value) -> History {
    let read_point = |point: &Value| HistoryPoint {
        date: day(point["date"].as_str().unwrap()),
        price_per_gram: point["price_per_gram"].as_f64().unwrap(),
        delta_from_previous: point["delta_from_previous"].as_f64(),
    };
    spec.as_object()
        .unwrap()
        .iter()
        .map(|(metal, points)| {
            let points = points.as_array().unwrap().iter().map(read_point).collect();
            (metal.clone(), points)
        })
        .collect()
}

impl PriceStore for FakePrices {
    fn load_latest_rows(&self) -> StoreFuture<'_, LatestRows> {
        self.record("load_latest_rows", Vec::new(), json!({}));
        let rows = self.rows.clone();
        Box::pin(async move { rows })
    }

    fn load_history(&self, days: i64, end_date: NaiveDate) -> StoreFuture<'_, History> {
        let end = json!({"$date": end_date.format("%Y-%m-%d").to_string()});
        self.record("load_history", vec![json!(days)], json!({"end_date": end}));
        let history = self.history.clone();
        Box::pin(async move { history })
    }

    fn load_earliest_snapshot_date(&self) -> StoreFuture<'_, Option<NaiveDate>> {
        self.record("load_earliest_snapshot_date", Vec::new(), json!({}));
        let earliest = self.earliest.clone();
        Box::pin(async move { earliest })
    }
}

/// 例ごとの app（空のキャッシュと数え、止めた時計、Valkey なし、例の偽物の置き場）。
pub fn app(data: &Value, prices: Arc<FakePrices>) -> Arc<WebApp> {
    let clock = Arc::new(clock(data));
    let app = WebApp::new(config(data), clock, Arc::new(SharedCache::disabled()));
    Arc::new(app.with_prices(prices))
}

/// 文字を latin-1 のバイトにする（基準の見出しは latin-1 で読んだ文字で書いてある）。
pub fn latin1_bytes(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| u8::try_from(u32::from(c)).expect("latin-1 の外の文字"))
        .collect()
}

/// 要求の本文（httpx が実際に送ったバイト）。JSON（`json`）は道具が書いた送った本文（`body`。httpx の JSON の書き方は
/// 版で変わるので、作り直さずにそのまま使う）、文字（`content`）は UTF-8、`content_base64` はそのバイト。
pub fn request_body(request: &Value) -> Bytes {
    if request.get("json").is_some() {
        let sent = request["body"]
            .as_str()
            .expect("json の要求には、送った本文（body）が要る（基準を作った道具が書いた）");
        return Bytes::from(sent.as_bytes().to_vec());
    }
    if let Some(text) = request["content"].as_str() {
        return Bytes::from(text.as_bytes().to_vec());
    }
    if let Some(encoded) = request["content_base64"].as_str() {
        let bytes = sycs_webapp::push::pybase64::b64decode(encoded.as_bytes())
            .expect("content_base64 が base64 として読めない");
        return Bytes::from(bytes);
    }
    Bytes::new()
}

/// 基準に書いた、Python が実際に送った要求を作り直す（本文は [`request_body`]。見出しには、httpx が JSON の本文に
/// 付けた `content-type` も道具が書いてある）。
pub fn incoming(data: &Value, request: &Value) -> Incoming {
    let target = request["target"].as_str().unwrap();
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_string(), Some(query.to_string())),
        None => (target.to_string(), None),
    };
    let mut headers = HeaderMap::new();
    for pair in request["headers"].as_array().unwrap() {
        let name = HeaderName::from_bytes(pair[0].as_str().unwrap().as_bytes()).unwrap();
        let value = HeaderValue::from_bytes(&latin1_bytes(pair[1].as_str().unwrap())).unwrap();
        headers.append(name, value);
    }
    if !headers.contains_key("host") {
        // TestClient は base_url の host を送る。
        let base = data["base_url"].as_str().unwrap();
        let host = base.split_once("://").map_or(base, |(_, rest)| rest);
        headers.insert("host", HeaderValue::from_str(host).unwrap());
    }
    Incoming {
        method: Method::from_bytes(request["method"].as_str().unwrap().as_bytes()).unwrap(),
        path,
        query,
        headers,
        body: request_body(request),
        client: request["client"].as_str().map(str::to_string),
        scheme: "http".to_string(),
    }
}

fn sorted_allow(value: &str) -> String {
    let mut words: Vec<&str> = value.split(',').map(str::trim).collect();
    words.sort_unstable();
    words.join(", ")
}

/// Python の見出し（名前の順）。gzip で返した例は、圧縮しないときの見出しに直す（モジュールの説明）。
fn python_headers(want: &Value) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = want["headers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pair| {
            (
                pair[0].as_str().unwrap().to_string(),
                pair[1].as_str().unwrap().to_string(),
            )
        })
        .collect();
    if headers
        .iter()
        .any(|(name, value)| name == "content-encoding" && value == "gzip")
    {
        let length = want["body"].as_str().unwrap_or_default().len();
        headers.retain(|(name, _)| name != "content-encoding");
        headers.push(("content-length".to_string(), length.to_string()));
        headers.sort_by(|a, b| a.0.cmp(&b.0));
    }
    headers
}

/// 1 つの答えを Python の答えと比べ、違うところを並べる。
pub fn compare_reply(want: &Value, got: &Reply, head: bool) -> Vec<String> {
    let mut wrong = Vec::new();
    let status = want["status"].as_u64().unwrap();
    if u64::from(got.status) != status {
        wrong.push(format!("状態: Python {status} / Rust {}", got.status));
    }
    let python = python_headers(want);
    let mut rust = got.headers.clone();
    rust.sort_by(|a, b| a.0.cmp(&b.0));
    let rust: Vec<(String, String)> = rust
        .into_iter()
        .map(|(name, value)| {
            let value = if name == "allow" {
                sorted_allow(&value)
            } else {
                value
            };
            (name, value)
        })
        .collect();
    if python != rust {
        wrong.push(format!(
            "見出し:\n    Python {python:?}\n    Rust   {rust:?}"
        ));
    }
    let body = want["body"].as_str().unwrap();
    if !head && got.body != body.as_bytes() {
        wrong.push(format!(
            "本文:\n    Python {body:?}\n    Rust   {:?}",
            String::from_utf8_lossy(&got.body)
        ));
    }
    wrong
}

/// 基準の例を 1 つ残らず回し、違うところを並べる。回した例と要求の数も返す（基準の数と比べるため）。
pub async fn run_document(data: &Value) -> (Vec<String>, usize, usize) {
    let mut wrong = Vec::new();
    let mut cases = 0;
    let mut steps = 0;
    for case in data["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let note = case["note"].as_str().unwrap_or_default();
        let prices = Arc::new(FakePrices::from_service(&case["service"]));
        let app = app(data, Arc::clone(&prices));
        for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
            let request = &step["request"];
            let head = request["method"] == "HEAD";
            let reply = app.respond(incoming(data, request)).await;
            let mut problems = compare_reply(&step["response"], &reply, head);
            let want_calls = Value::Array(step["calls"].as_array().unwrap().clone());
            let got_calls = Value::Array(prices.take_calls());
            if got_calls != want_calls {
                problems.push(format!(
                    "置き場への呼び出し:\n    Python {want_calls}\n    Rust   {got_calls}"
                ));
            }
            for problem in problems {
                wrong.push(format!(
                    "「{name}」の {} 回目（{} {}）{note}\n  {problem}",
                    index + 1,
                    request["method"].as_str().unwrap(),
                    request["target"].as_str().unwrap()
                ));
            }
            steps += 1;
        }
        cases += 1;
    }
    (wrong, cases, steps)
}

/// 違うところが無ければ通す。
pub fn finish(wrong: &[String]) {
    assert!(
        wrong.is_empty(),
        "Python と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// 基準の例の数と要求の数（`steps` の合計）。
pub fn counts(data: &Value) -> (usize, usize) {
    let cases = data["cases"].as_array().unwrap();
    let steps = cases
        .iter()
        .map(|case| case["steps"].as_array().unwrap().len())
        .sum();
    (cases.len(), steps)
}

/// 例の名前（基準の並び）。
pub fn case_names(data: &Value) -> Vec<String> {
    data["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| case["name"].as_str().unwrap().to_string())
        .collect()
}

/// 例の文書（cases.json）の例の名前（並び）。基準と例の文書が同じ例を持つこと（どちらも固定なので、片方だけを
/// 手で直していないか）を確かめる。
pub fn document_names(name: &str) -> Vec<String> {
    let path = format!(
        "{}/tests/fixtures/{name}/cases.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let document: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    document["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| case["name"].as_str().unwrap().to_string())
        .collect()
}

/// 例の service（`Map`）を作る（テストの中で例を書くとき）。
pub fn service(pairs: Vec<(&str, Value)>) -> Value {
    let mut map = Map::new();
    for (key, value) in pairs {
        map.insert(key.to_string(), value);
    }
    Value::Object(map)
}
