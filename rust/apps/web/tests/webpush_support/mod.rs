//! W3-8 の 2 つの基準のテスト（`webpush_golden`・`push_dispatch_pg_golden`）が使うもの。基準の道具の
//! `fixtures/fake_push_service.py` の写し。
//!
//! - 偽物の Push サービス（127.0.0.1 の空いた口で受け、届いた要求〔メソッド・場所と問い合わせ・見出し・本文〕を控え、
//!   決めた状態を返す。見出しの名前は小文字にし、名前の順に並べる〔同じ名前の中は届いた順〕）
//! - テスト用の鍵の読み方（RFC 8291 の 5. の例の鍵・RFC 6979 の A.2.5 の鍵。本番では使わない）
//! - `{"$repeat": [[文字, 回数], …]}` を開く

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use p256::SecretKey;
use serde_json::Value;
use sycs_webapp::push::pybase64::{pyvapid_b64urldecode, urlsafe_b64decode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// 答えを決めていない要求への状態（道具と同じ 201）。
pub const DEFAULT_STATUS: u16 = 201;

/// 偽物に届いた要求。
#[derive(Clone, Debug)]
pub struct Received {
    /// メソッド。
    pub method: String,
    /// 場所と問い合わせ（送られてきたまま）。
    pub target: String,
    /// 見出し（名前は小文字、名前の順）。
    pub headers: Vec<(String, String)>,
    /// 本文。
    pub body: Vec<u8>,
}

impl Received {
    /// その名前の最初の見出し。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Default)]
struct State {
    replies: HashMap<String, (u16, String)>,
    received: Vec<Received>,
}

/// 偽物の Push サービス。
pub struct FakePushService {
    /// `http://127.0.0.1:<口>`。
    pub base: String,
    /// `127.0.0.1:<口>`。
    pub authority: String,
    state: Arc<Mutex<State>>,
}

impl FakePushService {
    /// 127.0.0.1 の空いた口で待ち受ける。
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let authority = listener.local_addr().unwrap().to_string();
        let state: Arc<Mutex<State>> = Arc::default();
        let shared = Arc::clone(&state);
        tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                let state = Arc::clone(&shared);
                tokio::spawn(async move { serve(socket, state).await });
            }
        });
        Self {
            base: format!("http://{authority}"),
            authority,
            state,
        }
    }

    /// 答えを決める（道具の `replies`: 場所ごとに、数なら状態だけ、辞書なら status と body。`*` は場所の無いとき）。
    pub fn set_replies(&self, replies: &Value) {
        let mut state = self.state.lock().unwrap();
        state.replies.clear();
        if let Some(map) = replies.as_object() {
            for (path, reply) in map {
                state.replies.insert(path.clone(), reply_of(reply));
            }
        }
    }

    /// 控えた要求を渡して、控えを空にする。
    pub fn take(&self) -> Vec<Received> {
        std::mem::take(&mut self.state.lock().unwrap().received)
    }

    /// 口の番号を `$port` にする（道具の `mark`）。
    pub fn mark(&self, text: &str) -> String {
        text.replace(&self.authority, "127.0.0.1:$port")
    }
}

/// 答え 1 つ（数か `{"status", "body"}`）。
pub fn reply_of(reply: &Value) -> (u16, String) {
    match reply {
        Value::Object(map) => (
            map.get("status")
                .and_then(Value::as_u64)
                .map_or(DEFAULT_STATUS, |status| u16::try_from(status).unwrap()),
            map.get("body")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ),
        other => (
            other
                .as_u64()
                .map_or(DEFAULT_STATUS, |status| u16::try_from(status).unwrap()),
            String::new(),
        ),
    }
}

/// 要求を 1 つ受けて答える（本文まで読んでから。答えたら閉じる）。
async fn serve(mut socket: TcpStream, state: Arc<Mutex<State>>) {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        if let Some(at) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break at + 4;
        }
        match socket.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next().unwrap_or("").split(' ');
    let method = request_line.next().unwrap_or("").to_string();
    let target = request_line.next().unwrap_or("").to_string();
    let mut headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    headers.sort_by(|a, b| a.0.cmp(&b.0));
    let length: usize = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    while buffer.len() < head_end + length {
        match socket.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
        }
    }
    let body = buffer[head_end..head_end + length].to_vec();
    let path = target.split('?').next().unwrap_or("").to_string();
    let (status, text) = {
        let mut state = state.lock().unwrap();
        let reply = state
            .replies
            .get(&path)
            .or_else(|| state.replies.get("*"))
            .cloned()
            .unwrap_or((DEFAULT_STATUS, String::new()));
        state.received.push(Received {
            method,
            target,
            headers,
            body,
        });
        reply
    };
    let answer = format!(
        "HTTP/1.1 {status} Fake\r\nConnection: close\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\n\r\n{text}",
        text.len()
    );
    let _ = socket.write_all(answer.as_bytes()).await;
    let _ = socket.shutdown().await;
}

/// 誰も待ち受けていない口の `http://127.0.0.1:<口>`（いったん取って閉じる）。
pub async fn closed_base() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{address}")
}

/// base64url（`=` が無くてもよい）を読む。
pub fn b64url(text: &str) -> Vec<u8> {
    pyvapid_b64urldecode(text.as_bytes()).unwrap()
}

/// pywebpush が購読の鍵を読む読み方（`_repad` してから urlsafe_b64decode）。
pub fn pywebpush_key_bytes(text: &str) -> Vec<u8> {
    let mut padded = text.as_bytes().to_vec();
    padded.extend_from_slice(&b"===="[..text.len() % 4]);
    urlsafe_b64decode(&padded).unwrap()
}

/// base64url の 32 バイトの秘密の値から鍵を作る（テスト用の鍵）。
pub fn secret_from_b64url(text: &str) -> SecretKey {
    SecretKey::from_slice(&b64url(text)).unwrap()
}

/// 16 進の秘密の値から鍵を作る（テスト用の鍵）。
pub fn secret_from_hex(hex: &str) -> SecretKey {
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect();
    SecretKey::from_slice(&bytes).unwrap()
}

/// `{"$repeat": [[文字, 回数], …]}` をつないだ文字にする（文字はそのまま）。
pub fn expand(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Object(map) if map.len() == 1 && map.contains_key("$repeat") => map["$repeat"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| {
                let count = usize::try_from(pair[1].as_u64().unwrap()).unwrap();
                pair[0].as_str().unwrap().repeat(count)
            })
            .collect(),
        other => panic!("文字か $repeat を書く（{other}）"),
    }
}

/// 基準のファイルを読む。
pub fn read(dir: &str, name: &str) -> Value {
    let path = format!("{dir}/{name}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{path} が読めません: {e}。基準はリポジトリに固定してある（作り直す道具は無い。docs/CI.ja.md の 3.）"
        )
    });
    serde_json::from_str(&text).unwrap()
}
