//! 投稿の判定と AI の会話が、Workers AI → Groq の順に尋ねることを、テストの中で立てた偽物に当てて確かめる。
//!
//! 偽物は 1 つで両方を受ける。Workers AI の答えは決めた順に返し（尽きたら 500）、Groq はいつも SUSPICIOUS と答える
//! （Workers AI の答えには SUSPICIOUS を使わないので、答えを見ればどちらが答えたか分かる）。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, FixedOffset, TimeZone};
use serde_json::{Value, json};
use sycs_bot::chat::{self, Chats, Role};
use sycs_bot::groq::{Groq, GroqConfig};
use sycs_bot::log_channel::jst;
use sycs_bot::moderation::{self, AssessInput, Moderation, Verdict};
use sycs_bot::security::SpamCheck;
use sycs_bot::workers_ai::{WorkersAi, WorkersAiConfig};
use sycs_core::metrics::Reporter;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";
const MODEL: &str = "@cf/cloudflare/clef-2";
const CHAT_MODEL: &str = "@cf/openai/gpt-oss-120b";

/// Workers AI の答え方。
enum Reply {
    Json(u16, Value),
    Text(&'static str),
    /// 答えない（時間切れになる）。
    Hang,
}

#[derive(Default)]
struct Fake {
    replies: VecDeque<Reply>,
    /// Workers AI に届いたもの（宛先・認証の見出し・本文）。
    asked: Vec<(String, String, Value)>,
    /// Groq に届いた数。
    groq: usize,
}

type Shared = Arc<Mutex<Fake>>;

/// 要求を 1 つ読む（宛先・認証の見出し・本文）。
async fn read_request(sock: &mut TcpStream) -> Option<(String, String, Value)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let head_end = loop {
        let n = sock.read(&mut tmp).await.ok().filter(|n| *n > 0)?;
        buf.extend_from_slice(&tmp[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let header = |name: &str| {
        head.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
        })
    };
    let length: usize = header("content-length")?.parse().ok()?;
    while buf.len() < head_end + length {
        let n = sock.read(&mut tmp).await.ok().filter(|n| *n > 0)?;
        buf.extend_from_slice(&tmp[..n]);
    }
    let path = head.split(' ').nth(1)?.to_string();
    let body = serde_json::from_slice(&buf[head_end..]).ok()?;
    Some((path, header("authorization").unwrap_or_default(), body))
}

async fn serve(mut sock: TcpStream, fake: Shared) {
    let Some((path, auth, body)) = read_request(&mut sock).await else {
        return;
    };
    let (status, text) = if path == "/openai/v1/chat/completions" {
        fake.lock().unwrap().groq += 1;
        let answer = json!({"choices": [{"message": {"content": "SUSPICIOUS"}}]});
        (200, answer.to_string())
    } else {
        let reply = {
            let mut f = fake.lock().unwrap();
            f.asked.push((path, auth, body));
            f.replies.pop_front()
        };
        match reply {
            Some(Reply::Json(status, value)) => (status, value.to_string()),
            Some(Reply::Text(text)) => (200, text.to_string()),
            Some(Reply::Hang) => {
                tokio::time::sleep(Duration::from_secs(30)).await;
                return;
            }
            None => (500, "{}".to_string()),
        }
    };
    let response = format!(
        "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{text}",
        text.len()
    );
    let _ = sock.write_all(response.as_bytes()).await;
}

async fn start(replies: Vec<Reply>) -> (String, Shared) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let fake: Shared = Arc::new(Mutex::new(Fake {
        replies: replies.into(),
        ..Fake::default()
    }));
    let shared = Arc::clone(&fake);
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(serve(sock, Arc::clone(&shared)));
        }
    });
    (base, fake)
}

fn groq(base: &str, groq_key: Option<&str>) -> Arc<Groq> {
    Arc::new(Groq::new(GroqConfig {
        api_key: groq_key.map(str::to_string),
        base_url: base.into(),
        max_concurrent: 3,
        min_interval: 0.0,
        max_retries: 0,
        retry_base_delay: 0.5,
        retry_max_delay: 0.5,
        max_retry_after: 30.0,
        proxy: None,
    }))
}

fn workers_ai(base: &str) -> WorkersAi {
    WorkersAi::new(WorkersAiConfig {
        api_token: "cf-token".into(),
        account_id: ACCOUNT.into(),
        base_url: base.into(),
    })
}

fn moderation(base: &str, groq_key: Option<&str>, reporter: &Arc<Reporter>) -> Moderation {
    let ai = Arc::new(workers_ai(base).with_reporter(Arc::clone(reporter)));
    Moderation::new(groq(base, groq_key), 300.0).with_workers_ai(Some(ai), MODEL)
}

fn reporter() -> Arc<Reporter> {
    Arc::new(Reporter::new("bot", None))
}

/// 新規メンバーの、リンクのある投稿として判定する。
async fn assess(m: &Moderation, text: &str) -> Verdict {
    m.assess(&AssessInput {
        text,
        vt_results: &[],
        spam: &SpamCheck::default(),
        is_new_member: true,
        new_account_days: None,
        links: 1,
        attachments: 0,
        unicode_trick: false,
    })
    .await
}

/// 本物と同じ形の答え（2026-12-22 に受けたもの）。
fn decided(choice: &str, dangerous: f64) -> Reply {
    let rest = (1.0 - dangerous) / 2.0;
    Reply::Json(
        200,
        json!({
            "success": true,
            "errors": [],
            "messages": [],
            "result": {
                "answers": {"verdict": {
                    "type": "choice",
                    "choice": choice,
                    "probabilities": {"DANGEROUS": dangerous, "SUSPICIOUS": rest, "SAFE": rest},
                    "confidence": 0.8,
                }},
                "usage": {"input_tokens": 228, "output_tokens": 0},
            },
        }),
    )
}

fn failed(status: u16, code: i64) -> Reply {
    Reply::Json(
        status,
        json!({"success": false, "errors": [{"code": code, "message": "fake"}], "result": null}),
    )
}

/// 名前・結果（無ければ空）・数。
fn counted(reporter: &Reporter) -> Vec<(String, String, i64)> {
    let mut rows: Vec<_> = reporter
        .counters()
        .drain()
        .into_iter()
        .map(|(name, labels, n)| {
            assert_eq!(
                (labels["app"].as_str(), labels["model"].as_str()),
                ("bot", MODEL)
            );
            (name, labels.get("result").cloned().unwrap_or_default(), n)
        })
        .collect();
    rows.sort();
    rows
}

fn row(name: &str, result: &str, n: i64) -> (String, String, i64) {
    (format!("workers_ai_{name}_total"), result.to_string(), n)
}

/// Workers AI が答えれば、それで決めて Groq には尋ねないこと。同じ投稿は 1 回だけ尋ねること。
#[tokio::test]
async fn workers_ai_answers_first() {
    let (base, fake) = start(vec![decided("DANGEROUS", 0.86), decided("SAFE", 0.01)]).await;
    let reporter = reporter();
    let m = moderation(&base, Some("groq-key"), &reporter);
    assert_eq!(assess(&m, "一つ目").await, Verdict::Dangerous);
    assert_eq!(assess(&m, "一つ目").await, Verdict::Dangerous);
    assert_eq!(assess(&m, "二つ目").await, Verdict::Safe);
    {
        let f = fake.lock().unwrap();
        assert_eq!((f.asked.len(), f.groq), (2, 0));
        let (path, auth, body) = &f.asked[0];
        assert_eq!(
            *path,
            format!("/client/v4/accounts/{ACCOUNT}/ai/run/{MODEL}")
        );
        assert_eq!(auth, "Bearer cf-token");
        let context = moderation::context_block(&SpamCheck::default(), true, None);
        assert_eq!(*body, moderation::decision_body(MODEL, &context, "一つ目"));
    }
    assert_eq!(
        counted(&reporter),
        [row("input_tokens", "", 456), row("requests", "ok", 2)]
    );
}

/// 失敗したら、再試行せずに Groq に尋ねること。次の投稿は、また Workers AI から尋ねること。
#[tokio::test]
async fn a_failure_moves_on_to_groq() {
    let (base, fake) = start(vec![
        failed(500, 1000),
        failed(429, 3040),
        Reply::Text("{"),
        Reply::Json(
            200,
            json!({"success": true, "result": {"response": "SAFE"}}),
        ),
        Reply::Hang,
        decided("SAFE", 0.01),
    ])
    .await;
    let reporter = reporter();
    let m = moderation(&base, Some("groq-key"), &reporter);
    for i in 1..=5 {
        assert_eq!(
            assess(&m, &format!("失敗 {i}")).await,
            Verdict::Suspicious,
            "{i}"
        );
        let f = fake.lock().unwrap();
        assert_eq!((f.asked.len(), f.groq), (i, i));
    }
    assert_eq!(assess(&m, "戻った").await, Verdict::Safe);
    assert_eq!(fake.lock().unwrap().groq, 5);
    // 答えの形が違ったもの（4 つ目）も、呼び出しとしては通っている。
    assert_eq!(
        counted(&reporter),
        [
            row("input_tokens", "", 228),
            row("requests", "error", 3),
            row("requests", "limited", 1),
            row("requests", "ok", 2),
        ]
    );
}

/// 1 日の無料枠を使い切ったら、そのあとは Workers AI に送らず、Groq だけに尋ねること。
#[tokio::test]
async fn a_used_up_day_goes_straight_to_groq() {
    let (base, fake) = start(vec![failed(429, 3036), decided("SAFE", 0.01)]).await;
    let reporter = reporter();
    let m = moderation(&base, Some("groq-key"), &reporter);
    assert_eq!(assess(&m, "使い切った").await, Verdict::Suspicious);
    assert_eq!(assess(&m, "そのあと").await, Verdict::Suspicious);
    let f = fake.lock().unwrap();
    assert_eq!((f.asked.len(), f.groq), (1, 2));
    assert_eq!(
        counted(&reporter),
        [row("requests", "held", 1), row("requests", "limited", 1)]
    );
}

/// Groq の鍵が無くても、Workers AI だけで判定すること。それも失敗したら UNKNOWN。
#[tokio::test]
async fn workers_ai_works_without_a_groq_key() {
    let (base, fake) = start(vec![decided("DANGEROUS", 0.9), failed(500, 1000)]).await;
    let m = moderation(&base, None, &reporter());
    assert_eq!(assess(&m, "一つ目").await, Verdict::Dangerous);
    assert_eq!(assess(&m, "二つ目").await, Verdict::Unknown);
    assert_eq!(fake.lock().unwrap().groq, 0);
}

/// 文章のモデルの、本物と同じ形の答え（2026-12-22 に受けたもの）。
fn written(text: &str) -> Reply {
    Reply::Json(
        200,
        json!({
            "success": true,
            "errors": [],
            "messages": [],
            "result": {
                "object": "chat.completion",
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": text},
                    "finish_reason": "stop",
                }],
                "usage": {"prompt_tokens": 213, "completion_tokens": 41, "total_tokens": 254},
            },
        }),
    )
}

/// 2026-12-22（火）の夜。
fn now() -> DateTime<FixedOffset> {
    jst().with_ymd_and_hms(2026, 12, 22, 20, 50, 0).unwrap()
}

/// 会話も Workers AI が答えれば Groq には尋ねないこと。返事は履歴に残り、次の問いに付くこと。
#[tokio::test]
async fn a_chat_is_answered_by_workers_ai() {
    let (base, fake) = start(vec![written(" 余に任せよ。\n"), written("水曜日だ。")]).await;
    let reporter = reporter();
    let ai = Arc::new(workers_ai(&base).with_reporter(Arc::clone(&reporter)));
    let chats = Chats::new(groq(&base, Some("groq-key"))).with_workers_ai(Some(ai), CHAT_MODEL);
    assert_eq!(chats.say(1, 2, "助けて", now()).await, "余に任せよ。");
    assert_eq!(chats.say(1, 2, "明日は何曜日？", now()).await, "水曜日だ。");
    let f = fake.lock().unwrap();
    assert_eq!((f.asked.len(), f.groq), (2, 0));
    let (path, auth, body) = &f.asked[1];
    assert_eq!(
        *path,
        format!("/client/v4/accounts/{ACCOUNT}/ai/run/{CHAT_MODEL}")
    );
    assert_eq!(auth, "Bearer cf-token");
    assert_eq!(body["reasoning_effort"], "low");
    let messages = body["messages"].as_array().unwrap();
    let system = messages[0]["content"].as_str().unwrap();
    assert!(system.ends_with("今日は火曜日である。"), "{system}");
    let talk: Vec<&str> = messages[1..]
        .iter()
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    assert_eq!(talk, ["助けて", "余に任せよ。", "明日は何曜日？"]);
    let mut counted: Vec<_> = reporter
        .counters()
        .drain()
        .into_iter()
        .map(|(name, labels, n)| {
            assert_eq!(labels["model"], CHAT_MODEL);
            (name, n)
        })
        .collect();
    counted.sort();
    assert_eq!(
        counted,
        [
            ("workers_ai_input_tokens_total".to_string(), 426),
            ("workers_ai_output_tokens_total".to_string(), 82),
            ("workers_ai_requests_total".to_string(), 2),
        ]
    );
}

/// Workers AI の失敗と空の答えは、Groq に尋ね直すこと。Groq も駄目なら決まった文を返し、履歴には残さないこと。
#[tokio::test]
async fn a_failed_chat_moves_on_to_groq() {
    let (base, fake) = start(vec![failed(500, 1000), written("  ")]).await;
    let ai = Arc::new(workers_ai(&base));
    let chats = Chats::new(groq(&base, Some("groq-key")))
        .with_workers_ai(Some(Arc::clone(&ai)), CHAT_MODEL);
    assert_eq!(chats.say(1, 2, "一つ目", now()).await, "SUSPICIOUS");
    assert_eq!(chats.say(1, 2, "二つ目", now()).await, "SUSPICIOUS");
    {
        let f = fake.lock().unwrap();
        assert_eq!((f.asked.len(), f.groq), (2, 2));
    }
    let chats = Chats::new(groq(&base, None)).with_workers_ai(Some(ai), CHAT_MODEL);
    assert_eq!(chats.say(1, 2, "三つ目", now()).await, chat::FAILED_REPLY);
    let roles: Vec<Role> = chats.history(1, 2).iter().map(|turn| turn.role).collect();
    assert_eq!(roles, [Role::User]);
}

/// 無料枠はアカウントで 1 つなので、判定で使い切ったら会話も送らないこと。
#[tokio::test]
async fn the_daily_quota_is_shared_between_uses() {
    let (base, fake) = start(vec![failed(429, 3036), written("送られない")]).await;
    let ai = Arc::new(workers_ai(&base));
    let groq = groq(&base, Some("groq-key"));
    let m = Moderation::new(Arc::clone(&groq), 300.0).with_workers_ai(Some(Arc::clone(&ai)), MODEL);
    let chats = Chats::new(groq).with_workers_ai(Some(ai), CHAT_MODEL);
    assert_eq!(assess(&m, "使い切った").await, Verdict::Suspicious);
    assert_eq!(chats.say(1, 2, "問い", now()).await, "SUSPICIOUS");
    let f = fake.lock().unwrap();
    assert_eq!((f.asked.len(), f.groq), (1, 2));
}
