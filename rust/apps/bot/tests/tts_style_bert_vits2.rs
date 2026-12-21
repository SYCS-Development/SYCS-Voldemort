//! 読み上げの合成（`sycs_bot::tts::TtsApi`）を、テストの中で立てた偽物の Style-Bert-VITS2 に当てて確かめる。
//!
//! 2026-12-21 に、合成の相手を Mac 専用の「OSX TTS API」から Style-Bert-VITS2（litagin02/Style-Bert-VITS2 の
//! `server_fastapi.py`、版 66de777）に替えた。前の基準（`fixtures/tts/synth_*.json*`。Python が Mac の API を呼んだ
//! ときの要求の本文と音声の場所）は、相手が変わって比べるものが無くなったので消し、ここに書き直した。
//!
//! 偽物の答え方は 66de777 の `server_fastapi.py` と同じ形: `GET /models/info` はモデルの番号 → `model_path`・
//! `style2id` などの辞書、`POST /voice` は問い合わせ（クエリ）の値で合成して `audio/wav` のバイト列そのものを返す
//! （名前・スタイルの違いや長すぎる文は 422）。モデルの名前（amitaro・jvnv-F1-jp・koharune-ami）は、tts-01 に
//! 入れたもの（メンテナンスが 2026-12-21 に確かめた）を借りた。本体は名前を決め打ちしない。
//!
//! 偽物の wav は `RIFF:` のあとに受けた文を付けたもの（どのかたまりが、どの順で鳴ったかを見分けるため）。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use sycs_bot::tts::{TtsApi, TtsOptions, Utterance, voice_choices};
use sycs_bot::tts_voice::{self, BoxFuture, Speaker, VoiceOut};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// 偽物が受けた要求 1 つ。
#[derive(Clone, Debug)]
struct Seen {
    /// 方法（GET・POST）。
    method: String,
    /// 道（問い合わせの前まで）。
    path: String,
    /// 問い合わせの値（受けた順。`+` と `%XX` は戻したもの）。
    query: Vec<(String, String)>,
}

/// 偽物の答え方。
#[derive(Clone)]
struct Script {
    /// `/models/info` の状態と JSON。
    models: (u16, Value),
    /// `/voice` の答え（`None` なら 200 の wav。`Some` なら状態・種類・本文）。
    voice: Option<(u16, &'static str, String)>,
    /// この回（0 から数える）からあとの `/voice` は 500 にする。
    fail_from: Option<usize>,
}

impl Script {
    /// ふつうに答える偽物（モデル 3 つ）。
    fn ok() -> Self {
        Self {
            models: (200, models_info()),
            voice: None,
            fail_from: None,
        }
    }
}

/// 66de777 の `/models/info` と同じ形の答え（tts-01 に入れたモデルのうち 3 つ）。
fn models_info() -> Value {
    json!({
        "0": {
            "config_path": "model_assets/amitaro/config.json",
            "model_path": "model_assets/amitaro/amitaro.safetensors",
            "device": "cuda",
            "spk2id": {"amitaro": 0},
            "id2spk": {"0": "amitaro"},
            "style2id": {"Neutral": 0, "Happy": 1}
        },
        "1": {
            "config_path": "model_assets/jvnv-F1-jp/config.json",
            "model_path": "model_assets/jvnv-F1-jp/jvnv-F1-jp_e160_s14000.safetensors",
            "device": "cuda",
            "spk2id": {"jvnv-F1-jp": 0},
            "id2spk": {"0": "jvnv-F1-jp"},
            "style2id": {"Neutral": 0, "Angry": 1, "Happy": 3, "Sad": 2}
        },
        "2": {
            "config_path": "model_assets/koharune-ami/config.json",
            "model_path": "model_assets/koharune-ami/koharune-ami.safetensors",
            "device": "cuda",
            "spk2id": {"koharune-ami": 0},
            "id2spk": {"0": "koharune-ami"},
            "style2id": {"Neutral": 0}
        }
    })
}

/// 問い合わせの文字を、値の並びに戻す（`+` は空白、`%XX` はバイト）。
fn decode_query(query: &str) -> Vec<(String, String)> {
    let decode = |text: &str| {
        percent_encoding::percent_decode_str(&text.replace('+', " "))
            .decode_utf8_lossy()
            .into_owned()
    };
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(key), decode(value))
        })
        .collect()
}

fn http(status: u16, kind: &str, body: &[u8]) -> Vec<u8> {
    let mut bytes = format!(
        "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

/// 偽物の Style-Bert-VITS2 を立てる。受けた要求は順に覚える。
async fn start_fake(script: Script) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let shared = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let seen = Arc::clone(&shared);
            let script = script.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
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
                let mut first = head.lines().next().unwrap_or("").split(' ');
                let method = first.next().unwrap_or("").to_string();
                let target = first.next().unwrap_or("").to_string();
                let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
                let query = decode_query(query);
                let text = query
                    .iter()
                    .find(|(key, _)| key == "text")
                    .map(|(_, value)| value.clone())
                    .unwrap_or_default();
                // 何回目の /voice か（同時に来ても数え違えないよう、覚えるのと同じ錠の中で数える）。
                let nth_voice = {
                    let mut seen = seen.lock().unwrap();
                    let nth = seen
                        .iter()
                        .filter(|s| s.method == "POST" && s.path == "/voice")
                        .count();
                    seen.push(Seen {
                        method: method.clone(),
                        path: path.to_string(),
                        query,
                    });
                    nth
                };
                let reply = match (method.as_str(), path) {
                    ("GET", "/models/info") => {
                        let (status, body) = &script.models;
                        http(*status, "application/json", body.to_string().as_bytes())
                    }
                    ("POST", "/voice") if script.fail_from.is_some_and(|k| nth_voice >= k) => {
                        http(500, "text/plain", b"Internal Server Error")
                    }
                    ("POST", "/voice") => match &script.voice {
                        Some((status, kind, body)) => http(*status, kind, body.as_bytes()),
                        None => http(200, "audio/wav", format!("RIFF:{text}").as_bytes()),
                    },
                    _ => http(404, "application/json", br#"{"detail":"Not Found"}"#),
                };
                let _ = sock.write_all(&reply).await;
            });
        }
    });
    (base, seen)
}

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect()
}

/// 受けた `/voice` の問い合わせ（受けた順）。
fn voice_queries(seen: &Arc<Mutex<Vec<Seen>>>) -> Vec<Vec<(String, String)>> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|s| s.method == "POST" && s.path == "/voice")
        .map(|s| s.query.clone())
        .collect()
}

/// `/models/info` を取りに来た回数。
fn models_requests(seen: &Arc<Mutex<Vec<Seen>>>) -> usize {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|s| s.method == "GET" && s.path == "/models/info")
        .count()
}

/// 受けた `/voice` の、モデルとスタイル（model_name か `#`model_id と、style）。
fn voices_used(seen: &Arc<Mutex<Vec<Seen>>>) -> Vec<(String, String)> {
    voice_queries(seen)
        .iter()
        .map(|query| {
            let get = |name: &str| {
                query
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.clone())
            };
            let model = get("model_name")
                .or_else(|| get("model_id").map(|id| format!("#{id}")))
                .unwrap_or_default();
            (model, get("style").unwrap_or_default())
        })
        .collect()
}

fn wav_texts(pieces: &[sycs_bot::tts::Synthesized]) -> Vec<String> {
    pieces
        .iter()
        .map(|piece| String::from_utf8_lossy(&piece.audio).into_owned())
        .collect()
}

/// `/voice` に、値を全部問い合わせに付けて POST し（本文は送らない）、答えの wav のバイト列をそのまま受け取ること。
/// 速さは `length = 200 / rate`。モデルの一覧は最初に 1 回だけ取る。
#[tokio::test]
async fn voice_is_posted_with_the_query_and_the_wav_is_kept() {
    let (base, seen) = start_fake(Script::ok()).await;
    // 末尾の `/` は落とす（設定と同じ）。
    let api = TtsApi::new(&format!("{base}/"));
    let done = api
        .synthesize("こんにちは 世界+1", "jvnv-F1-jp/Happy", 100)
        .await;
    assert_eq!(wav_texts(&done), ["RIFF:こんにちは 世界+1"]);
    assert_eq!(
        voice_queries(&seen),
        [pairs(&[
            ("text", "こんにちは 世界+1"),
            ("model_name", "jvnv-F1-jp"),
            ("style", "Happy"),
            ("length", "2.00"),
            ("language", "JP"),
        ])]
    );
    let done = api.synthesize("やあ", "amitaro", 400).await;
    assert_eq!(wav_texts(&done), ["RIFF:やあ"]);
    assert_eq!(
        voice_queries(&seen)[1],
        pairs(&[
            ("text", "やあ"),
            ("model_name", "amitaro"),
            ("style", "Neutral"),
            ("length", "0.50"),
            ("language", "JP"),
        ])
    );
    // 合成のたびにモデルの一覧を取りに行かない。
    assert_eq!(models_requests(&seen), 1);
    let order: Vec<(String, String)> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| (s.method.clone(), s.path.clone()))
        .collect();
    assert_eq!(
        order,
        pairs(&[
            ("GET", "/models/info"),
            ("POST", "/voice"),
            ("POST", "/voice")
        ])
    );
}

/// 声の名前: 「モデル名」は Neutral、「モデル名/スタイル」はそのスタイル。空・知らない声（前の Mac の `Kyoko`）は、
/// エラーにせず既定の声（TTS_DEFAULT_VOICE、無ければ番号 0 のモデルの Neutral）で読む。
#[tokio::test]
async fn unknown_voices_are_read_in_the_default_voice() {
    let (base, seen) = start_fake(Script::ok()).await;
    let api = TtsApi::new(&base);
    for voice in [
        "koharune-ami",
        "amitaro/Happy",
        "Kyoko",
        "",
        "jvnv-F1-jp/Gone",
    ] {
        assert_eq!(api.synthesize("あ", voice, 200).await.len(), 1, "{voice}");
    }
    assert_eq!(
        voices_used(&seen),
        pairs(&[
            ("koharune-ami", "Neutral"),
            ("amitaro", "Happy"),
            ("amitaro", "Neutral"),
            ("amitaro", "Neutral"),
            // モデルはあってスタイルが無ければ、そのモデルの Neutral。
            ("jvnv-F1-jp", "Neutral"),
        ])
    );
    let (base, seen) = start_fake(Script::ok()).await;
    let options = TtsOptions {
        default_voice: Some("koharune-ami".into()),
        ..TtsOptions::default()
    };
    let api = TtsApi::with_options(&base, options);
    for voice in ["Kyoko", "", "amitaro"] {
        assert_eq!(api.synthesize("あ", voice, 200).await.len(), 1, "{voice}");
    }
    assert_eq!(
        voices_used(&seen),
        pairs(&[
            ("koharune-ami", "Neutral"),
            ("koharune-ami", "Neutral"),
            ("amitaro", "Neutral"),
        ])
    );
}

/// TTS_VOICES で絞ると、補完の候補はその中だけになり、外の声は既定の声で読む。
#[tokio::test]
async fn tts_voices_narrow_the_choices_and_the_voices() {
    let (base, seen) = start_fake(Script::ok()).await;
    let options = TtsOptions {
        default_voice: Some("koharune-ami".into()),
        voices: vec!["jvnv-F1-jp/Sad".into(), "koharune-ami".into()],
        ..TtsOptions::default()
    };
    let api = TtsApi::with_options(&base, options);
    assert_eq!(api.fetch_voices().await, ["jvnv-F1-jp/Sad", "koharune-ami"]);
    for voice in ["jvnv-F1-jp/Sad", "jvnv-F1-jp", "amitaro/Happy", "Kyoko"] {
        assert_eq!(api.synthesize("あ", voice, 200).await.len(), 1, "{voice}");
    }
    assert_eq!(
        voices_used(&seen),
        pairs(&[
            ("jvnv-F1-jp", "Sad"),
            ("koharune-ami", "Neutral"),
            ("koharune-ami", "Neutral"),
            ("koharune-ami", "Neutral"),
        ])
    );
}

/// /tts の声の補完は `/models/info` から作る: 「モデル名」と、Neutral 以外のスタイルごとの「モデル名/スタイル」
/// （モデルの番号の順、スタイルは style2id の番号の順）。入っている文字で絞る（大文字小文字は見ない）。
#[tokio::test]
async fn voice_choices_come_from_models_info() {
    let (base, seen) = start_fake(Script::ok()).await;
    let api = TtsApi::new(&base);
    let voices = api.fetch_voices().await;
    assert_eq!(
        voices,
        [
            "amitaro",
            "amitaro/Happy",
            "jvnv-F1-jp",
            "jvnv-F1-jp/Angry",
            "jvnv-F1-jp/Sad",
            "jvnv-F1-jp/Happy",
            "koharune-ami"
        ]
    );
    assert_eq!(
        voice_choices(&voices, "HAPPY"),
        ["amitaro/Happy", "jvnv-F1-jp/Happy"]
    );
    assert_eq!(
        voice_choices(&voices, "ami"),
        ["amitaro", "amitaro/Happy", "koharune-ami"]
    );
    // 打つたびに取りに行かない（覚えた一覧を使う）。
    assert_eq!(api.fetch_voices().await, voices);
    assert_eq!(models_requests(&seen), 1);
}

/// 長い文は TTS_MAX_CHARS 以下のかたまりに分け（文の切れ目で）、前から順に送る。
#[tokio::test]
async fn long_text_is_split_and_sent_in_order() {
    let (base, seen) = start_fake(Script::ok()).await;
    let options = TtsOptions {
        max_chars: 8,
        ..TtsOptions::default()
    };
    let api = TtsApi::with_options(&base, options);
    let done = api
        .synthesize("あいうえお。かきくけこ！さしすせそ", "amitaro", 200)
        .await;
    assert_eq!(
        wav_texts(&done),
        ["RIFF:あいうえお。", "RIFF:かきくけこ！", "RIFF:さしすせそ"]
    );
    let texts: Vec<String> = voice_queries(&seen)
        .iter()
        .map(|query| query[0].1.clone())
        .collect();
    assert_eq!(texts, ["あいうえお。", "かきくけこ！", "さしすせそ"]);
    // 既定（100 文字）では、100 文字を超える文だけを分ける。
    let (base, seen) = start_fake(Script::ok()).await;
    let api = TtsApi::new(&base);
    let long = format!("{}。{}", "あ".repeat(99), "い".repeat(50));
    let done = api.synthesize(&long, "amitaro", 200).await;
    assert_eq!(done.len(), 2);
    let texts: Vec<String> = voice_queries(&seen)
        .iter()
        .map(|query| query[0].1.clone())
        .collect();
    assert_eq!(texts, [format!("{}。", "あ".repeat(99)), "い".repeat(50)]);
    assert!(texts.iter().all(|t| t.chars().count() <= 100));
}

/// かたまりの合成に失敗したら、そこで止めて残りは送らない（できた分だけ返す）。
#[tokio::test]
async fn the_rest_is_dropped_when_a_piece_fails() {
    let script = Script {
        fail_from: Some(1),
        ..Script::ok()
    };
    let (base, seen) = start_fake(script).await;
    let options = TtsOptions {
        max_chars: 8,
        ..TtsOptions::default()
    };
    let api = TtsApi::with_options(&base, options);
    let done = api
        .synthesize("あいうえお。かきくけこ！さしすせそ", "amitaro", 200)
        .await;
    assert_eq!(wav_texts(&done), ["RIFF:あいうえお。"]);
    assert_eq!(voice_queries(&seen).len(), 2, "失敗のあとも送った");
    // 1 つ目で失敗したら、何も返さない。
    let script = Script {
        fail_from: Some(0),
        ..Script::ok()
    };
    let (base, seen) = start_fake(script).await;
    let api = TtsApi::with_options(
        &base,
        TtsOptions {
            max_chars: 8,
            ..TtsOptions::default()
        },
    );
    let done = api
        .synthesize("あいうえお。かきくけこ！さしすせそ", "amitaro", 200)
        .await;
    assert!(done.is_empty());
    assert_eq!(voice_queries(&seen).len(), 1);
}

/// 422（名前・スタイルが違う・文が長すぎる）・音声でない答え・つながらないときは、その発言を読まない（落ちない）。
#[tokio::test]
async fn failures_are_not_read() {
    let detail = json!({"detail": [{"type": "invalid_params", "msg": "style=Gone not found", "loc": ["query", "style"]}]});
    let script = Script {
        voice: Some((422, "application/json", detail.to_string())),
        ..Script::ok()
    };
    let (base, seen) = start_fake(script).await;
    let api = TtsApi::new(&base);
    assert!(api.synthesize("あ", "amitaro", 200).await.is_empty());
    assert_eq!(voice_queries(&seen).len(), 1);
    let script = Script {
        voice: Some((200, "application/json", r#"{"url": "/a.wav"}"#.into())),
        ..Script::ok()
    };
    let (base, _) = start_fake(script).await;
    assert!(
        TtsApi::new(&base)
            .synthesize("あ", "amitaro", 200)
            .await
            .is_empty()
    );
    let script = Script {
        voice: Some((200, "audio/wav", String::new())),
        ..Script::ok()
    };
    let (base, _) = start_fake(script).await;
    assert!(
        TtsApi::new(&base)
            .synthesize("あ", "amitaro", 200)
            .await
            .is_empty()
    );
    // つながらない（空いた口を取って、すぐ閉じる）。
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let api = TtsApi::new(&closed);
    assert!(api.synthesize("あ", "amitaro", 200).await.is_empty());
    assert!(api.fetch_voices().await.is_empty());
    // 空の文は送らない。
    let (base, seen) = start_fake(Script::ok()).await;
    assert!(
        TtsApi::new(&base)
            .synthesize("  ", "amitaro", 200)
            .await
            .is_empty()
    );
    assert!(seen.lock().unwrap().is_empty());
}

/// モデルの一覧が取れないときは、名前をそのまま送る（既定の声は model_id=0 の Neutral）。すぐには取り直さない。
#[tokio::test]
async fn without_models_info_the_name_is_sent_as_written() {
    let script = Script {
        models: (500, json!({"detail": "boom"})),
        ..Script::ok()
    };
    let (base, seen) = start_fake(script).await;
    let api = TtsApi::new(&base);
    for voice in ["jvnv-F1-jp/Angry", "", "Kyoko"] {
        assert_eq!(api.synthesize("あ", voice, 200).await.len(), 1, "{voice}");
    }
    assert_eq!(
        voices_used(&seen),
        pairs(&[
            ("jvnv-F1-jp", "Angry"),
            ("#0", "Neutral"),
            ("Kyoko", "Neutral")
        ])
    );
    assert_eq!(models_requests(&seen), 1);
    assert!(api.fetch_voices().await.is_empty());
}

/// 鳴らしたものを覚える口（いつでもつながり、VC の人数は分からない）。
#[derive(Default)]
struct Recorder {
    plays: Mutex<Vec<String>>,
}

impl VoiceOut for Recorder {
    fn connect(&self, _guild: u64, _vc: u64) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }
    fn disconnect(&self, _guild: u64) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
    fn play(&self, _guild: u64, audio: Vec<u8>) -> BoxFuture<'_, Result<(), String>> {
        self.plays
            .lock()
            .unwrap()
            .push(String::from_utf8_lossy(&audio).into_owned());
        Box::pin(async { Ok(()) })
    }
    fn humans_in(&self, _guild: u64, _vc: u64) -> Option<usize> {
        None
    }
}

fn utterance(text: &str) -> Utterance {
    Utterance {
        text: text.to_string(),
        voice: "amitaro".to_string(),
        rate: 200,
        vc_channel_id: 50,
    }
}

/// 合成した wav のバイト列が、そのまま鳴らす 1 件に入ること。長い発言のかたまりは順に鳴り、同じサーバーに同時に
/// 来たほかの発言のかたまりが間に入らないこと。
#[tokio::test]
async fn pieces_are_played_in_order_without_interleaving() {
    let (base, _) = start_fake(Script::ok()).await;
    let options = TtsOptions {
        max_chars: 8,
        ..TtsOptions::default()
    };
    let api = TtsApi::with_options(&base, options);
    let out = Arc::new(Recorder::default());
    let speaker = Speaker::with_retry_delay(out.clone(), Duration::ZERO);
    let first = "あいうえお。かきくけこ！さしすせそ";
    let second = "たちつてと。なにぬねの！はひふへほ";
    tokio::join!(
        tts_voice::synthesize_and_enqueue(&api, out.as_ref(), &speaker, 7, utterance(first)),
        tts_voice::synthesize_and_enqueue(&api, out.as_ref(), &speaker, 7, utterance(second)),
    );
    for _ in 0..500 {
        if out.plays.lock().unwrap().len() >= 6 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let plays = out.plays.lock().unwrap().clone();
    let a = ["RIFF:あいうえお。", "RIFF:かきくけこ！", "RIFF:さしすせそ"];
    let b = ["RIFF:たちつてと。", "RIFF:なにぬねの！", "RIFF:はひふへほ"];
    let a_then_b: Vec<&str> = a.iter().chain(&b).copied().collect();
    let b_then_a: Vec<&str> = b.iter().chain(&a).copied().collect();
    assert!(
        plays == a_then_b || plays == b_then_a,
        "かたまりが混ざった・欠けた: {plays:?}"
    );
}
