//! 開発者パネルの「通知テスト」（`dev_test_notify`）が、本物の Python と同じ送り先へ、同じものを送ること。
//!
//! 基準は `fixtures/dev_test_notify/expected.json`（generate.py が、本物の `services/dev_test_notify.py` と
//! `_signal_test_notify` に、偽物のサーバー・チャンネル・合成の API を渡して作った。例は cases.json）。
//! **リアクションロールの例だけは、Python の答えではない。** Python は設定の形を読み違えていた（本番の形は
//! メッセージ ID → {絵文字 → ロール}）ので、Python を消したあと（2026-11-30）に本番と同じ形で読むように直し、
//! その例と基準を手で書き直した（設定は jsonb に入るので、鍵は「短い順・同じ長さならバイトの順」で回ってくる）。ここでは同じ
//! 設定を本物の Postgres の設定の表に入れ、serenity のキャッシュに同じサーバーを入れ、送り先をテストの中の偽物の
//! Discord（合成の API も兼ねる）に向けて [`dev_test_notify::run_signal`] を回し、例ごとに次の 3 つを比べる:
//!
//! - どうなったか（送った: 送り先と結果の文・送り先が決まらなかった: 理由の文・Python では例外）
//! - 偽物が受けた要求（送ったメッセージの本文と Embed・消したメッセージ・付けたリアクション・合成に渡した文と声と
//!   速さ）を、受けた順に。もう無いメッセージを消しに行った要求（404）は数えない（Python は取りに行って無ければ
//!   消さない。どちらも何も消えない）
//! - 終わったあとの、そのサーバーの設定（スティッキーが書き戻すメッセージの ID）
//!
//! **読み上げの例の「合成に渡した声と速さ」は、2026-12-21 に合成の相手を Style-Bert-VITS2 に移したので手で直した。**
//! 合成の要求は `POST /voice?text=…&model_name=…&style=…&length=…`（問い合わせに付ける）になり、基準は
//! `["synth", 文, モデル名, スタイル, length]` の形にした。偽物のモデルの一覧（`/models/info`）は amitaro の 1 つだけ
//! なので、声が無い設定（前の既定 `Kyoko`）も知らない声（`Hattori`）も、既定の声の amitaro の Neutral で読む。速さは
//! `200 / rate`（150 → 1.33）。モデルの一覧を取りに来た要求は、読むだけなので数えない。
//!
//! 設定の表に Postgres が要る（`SYCS_TEST_DATABASE_URL`）。手元の `cargo test` では飛ばし、CI は `--include-ignored` で
//! 必ず回す。

mod support;

use std::sync::Arc;
use std::time::Duration;

use chrono::DateTime;
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};
use serenity::all::Cache;
use songbird::Songbird;
use sqlx::PgPool;
use sycs_bot::dev_test_notify::{self, Deps, Kind, Outcome, Speech};
use sycs_bot::sticky::StickyLocks;
use sycs_bot::tts::{TtsApi, Utterance};
use sycs_bot::tts_voice::{self, BoxFuture, NoVoice, Speaker};
use sycs_bot::voice_session::SongbirdOut;
use sycs_core::settings::{CacheOptions, SettingsCache};

use support::Seen;

const DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/dev_test_notify"
);
const GUILD: &str = "1399617700363370556";
const GUILD_ID: u64 = 1_399_617_700_363_370_556;
const BOT: u64 = 1_350_672_236_612_288_633;
const HUMAN: &str = "3001";
const ROLE: &str = "2001";
/// 送ると断られるチャンネル（403。基準の FAILING_CHANNEL）。
const FAILING_CHANNEL: &str = "1004";
/// もう無いメッセージ（消しに行くと 404。基準の MISSING_MESSAGE）。
const MISSING_MESSAGE: &str = "4040";
/// 人が居る VC（基準の OCCUPIED_VC）。
const OCCUPIED_VC: &str = "1003";
/// チャンネルの ID と種類の番号（0 テキスト・5 お知らせ・2 VC・4 カテゴリ）。基準の CHANNELS と同じ。
const CHANNELS: &[(&str, u64)] = &[
    ("1001", 0),
    ("1002", 5),
    ("1003", 2),
    ("1004", 0),
    ("1005", 4),
    ("1006", 0),
    ("1007", 2),
];

fn read(name: &str) -> Value {
    let path = format!("{DIR}/{name}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{path} が読めません: {e}。基準はリポジトリに固定してある（作り直す道具は無い。docs/CI.ja.md の 3.）"
        )
    });
    serde_json::from_str(&text).unwrap()
}

/// 偽物の Discord と合成の API の答え。送る 1004 は 403、消す 4040 は 404、`nope` を含む絵文字は 400、合成は 500
/// （基準の合成も失敗を返す。キューには積まない）。合成の API のモデルの一覧は、amitaro の 1 つだけ。
fn respond(method: &str, path: &str) -> (u16, String) {
    if path == "/models/info" {
        let models = json!({"0": {
            "model_path": "model_assets/amitaro/amitaro.safetensors",
            "style2id": {"Neutral": 0, "Happy": 1}
        }});
        return (200, models.to_string());
    }
    if path.starts_with("/voice?") {
        return (500, json!({"detail": "偽物の合成"}).to_string());
    }
    let parts: Vec<&str> = path.trim_start_matches("/api/v10/").split('/').collect();
    match (method, parts.as_slice()) {
        ("POST", ["channels", channel, "messages"]) if *channel == FAILING_CHANNEL => (
            403,
            json!({"message": "Missing Permissions", "code": 50013}).to_string(),
        ),
        ("POST", ["channels", channel, "messages"]) => (200, support::sent_message(channel)),
        ("DELETE", ["channels", _, "messages", message]) if *message == MISSING_MESSAGE => (
            404,
            json!({"message": "Unknown Message", "code": 10008}).to_string(),
        ),
        ("DELETE", ["channels", _, "messages", _]) => (204, String::new()),
        ("PUT", ["channels", _, "messages", _, "reactions", emoji, "@me"])
            if decode(emoji).contains("nope") =>
        {
            (
                400,
                json!({"message": "Unknown Emoji", "code": 10014}).to_string(),
            )
        }
        ("PUT", ["channels", _, "messages", _, "reactions", _, "@me"]) => (204, String::new()),
        _ => (404, json!({"message": "unknown", "code": 0}).to_string()),
    }
}

/// 道すじの 1 つを、逃がす前の文字に戻す（serenity と discord.py は逃がし方が違う。Discord が戻す文字は同じ）。
fn decode(segment: &str) -> String {
    percent_decode_str(segment).decode_utf8_lossy().into_owned()
}

fn id(text: &str) -> u64 {
    text.parse().unwrap()
}

/// Embed から、比べるもの（題・本文・色・項目・足・作者）を取り出す。基準の `embed_json` と同じ形。
fn embed_json(embed: &Value) -> Value {
    let fields: Vec<Value> = embed["fields"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|f| {
                    json!([
                        f["name"],
                        f["value"],
                        f["inline"].as_bool().unwrap_or(false)
                    ])
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "title": embed["title"],
        "description": embed["description"],
        "color": embed["color"],
        "fields": fields,
        "footer": embed["footer"]["text"],
        "author": embed["author"]["name"],
    })
}

/// 送ったメッセージの本文から、比べるもの（本文と Embed）を取り出す。基準の `message_json` と同じ形。
fn message_json(body: &Value) -> Value {
    let embeds: Vec<Value> = body["embeds"]
        .as_array()
        .map(|list| list.iter().map(embed_json).collect())
        .unwrap_or_default();
    json!({"content": body["content"], "embeds": embeds})
}

/// 合成の要求の問い合わせから、1 つの値を取り出す（`+` は空白、`%XX` はバイトに戻す）。
fn query_value(query: &str, name: &str) -> Value {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == name)
        .map_or(Value::Null, |(_, value)| {
            json!(decode(&value.replace('+', " ")))
        })
}

/// 偽物が受けた要求を、基準の effects と同じ形にする（受けた順のまま）。
fn effects(seen: &[Seen]) -> Vec<Value> {
    let mut out = Vec::new();
    for s in seen {
        // モデルの一覧は、合成の声を決めるために読むだけ（Discord にも合成にも何もしない）。
        if s.path == "/models/info" {
            continue;
        }
        if let Some(query) = s.path.strip_prefix("/voice?") {
            out.push(json!([
                "synth",
                query_value(query, "text"),
                query_value(query, "model_name"),
                query_value(query, "style"),
                query_value(query, "length")
            ]));
            continue;
        }
        let parts: Vec<&str> = s.path.trim_start_matches("/api/v10/").split('/').collect();
        match (s.method.as_str(), parts.as_slice()) {
            ("POST", ["channels", channel, "messages"]) => {
                out.push(json!(["send", id(channel), message_json(&s.body)]));
            }
            ("DELETE", ["channels", _, "messages", message]) if *message == MISSING_MESSAGE => {}
            ("DELETE", ["channels", channel, "messages", message]) => {
                out.push(json!(["delete", id(channel), id(message)]));
            }
            (
                "PUT",
                [
                    "channels",
                    channel,
                    "messages",
                    message,
                    "reactions",
                    emoji,
                    "@me",
                ],
            ) => {
                out.push(json!(["react", id(channel), id(message), decode(emoji)]));
            }
            _ => out.push(json!(["unexpected", s.method, s.path])),
        }
    }
    out
}

fn outcome_json(outcome: &Outcome) -> Value {
    match outcome {
        Outcome::Sent { channel_id, result } => {
            json!({"outcome": "sent", "channel": channel_id, "result": result})
        }
        Outcome::Skipped(reason) => json!({"outcome": "skipped", "reason": reason}),
        Outcome::Failed(_) => json!({"outcome": "error"}),
    }
}

fn member(user_id: &str, bot: bool, nick: Option<&str>) -> Value {
    json!({
        "user": support::user(user_id, bot), "nick": nick, "roles": [],
        "joined_at": "2026-01-01T00:00:00+00:00", "deaf": false, "mute": false, "flags": 0,
    })
}

fn voice_state(user_id: &str, channel_id: &str) -> Value {
    json!({
        "channel_id": channel_id, "user_id": user_id, "session_id": "s", "deaf": false,
        "mute": false, "self_deaf": false, "self_mute": false, "self_video": false,
        "suppress": false, "request_to_speak_timestamp": null,
    })
}

/// 例のサーバー（ゲートウェイの GUILD_CREATE の形）。基準の `fake_guild` と同じチャンネル・ロール・メンバー・VC の人。
fn guild_json(case: &Value) -> Value {
    let channels: Vec<Value> = CHANNELS
        .iter()
        .map(|(channel_id, kind)| {
            let mut channel = support::text_channel(GUILD, channel_id, &format!("c{channel_id}"));
            channel["type"] = json!(kind);
            if *kind == 2 {
                channel["bitrate"] = json!(64000);
                channel["user_limit"] = json!(0);
            }
            channel
        })
        .collect();
    let bot = member(&BOT.to_string(), true, Some("読み上げ係"));
    let human = member(HUMAN, false, None);
    let members = match case["members"].as_str().unwrap_or("default") {
        "no_bot" => vec![human],
        "none" => Vec::new(),
        _ => vec![bot, human],
    };
    let mut guild = support::guild(
        GUILD,
        "1",
        json!([support::role(GUILD, 0, 0), support::role(ROLE, 1, 0)]),
        json!(members),
        json!(channels),
        json!([voice_state(HUMAN, OCCUPIED_VC)]),
    );
    if let Some(name) = case["guild_name"].as_str() {
        guild["name"] = json!(name);
    }
    if let Some(count) = case["member_count"].as_u64() {
        guild["member_count"] = json!(count);
    }
    guild
}

/// 例のキャッシュ（サーバーが「読めていない」例は空）。
fn cache_for(case: &Value) -> Cache {
    if case["guild"].as_str() == Some("missing") {
        return Cache::new();
    }
    support::cache_with(guild_json(case))
}

/// 読み上げ。本番と同じ合成と積み方（[`tts_voice::synthesize_and_enqueue`]）を、偽物の合成の API に向けて通す。
/// VC に人が居るかは、本番と同じく serenity のキャッシュから数える（songbird の口）。
struct TestSpeech {
    tts: TtsApi,
    out: SongbirdOut,
    speaker: Speaker,
    temp: Option<u64>,
}

impl TestSpeech {
    fn new(base: &str, cache: Arc<Cache>, temp: Option<u64>) -> Self {
        let out = SongbirdOut::new(Songbird::serenity());
        out.set_cache(cache);
        Self {
            tts: TtsApi::new(base),
            out,
            speaker: Speaker::new(Arc::new(NoVoice)),
            temp,
        }
    }
}

impl Speech for TestSpeech {
    fn temp_override(&self, _guild: u64) -> Option<u64> {
        self.temp
    }

    fn speak(&self, guild: u64, utterance: Utterance) -> BoxFuture<'_, ()> {
        Box::pin(tts_voice::synthesize_and_enqueue(
            &self.tts,
            &self.out,
            &self.speaker,
            guild,
            utterance,
        ))
    }
}

/// 設定の表（Python の settings_pg と同じ形）と、それを読む設定のキャッシュ。例ごとに設定を入れ替える。
struct Stage {
    pool: PgPool,
    settings: Arc<SettingsCache>,
}

impl Stage {
    async fn new() -> Self {
        let pool = support::settings_pool(GUILD, &json!({})).await;
        let options = CacheOptions {
            poll_interval: Duration::from_secs(60),
            listen: false,
            write_timeout: Duration::from_secs(10),
        };
        let settings = SettingsCache::start_with(pool.clone(), options)
            .await
            .unwrap();
        Self { pool, settings }
    }

    /// 表の設定を入れ替え、読み直させる（別のプロセスが書いたのと同じ形）。
    async fn store(&self, guild_settings: &Value) {
        sqlx::query("UPDATE bot_settings_guild SET data = $1::jsonb WHERE guild_key = $2")
            .bind(guild_settings.to_string())
            .bind(GUILD)
            .execute(&self.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE bot_settings_state SET version = version + 1 WHERE id = 1")
            .execute(&self.pool)
            .await
            .unwrap();
        self.settings.refresh_if_newer(None).await;
        let snapshot = self.settings.snapshot();
        assert_eq!(
            snapshot.guild(GUILD_ID),
            Some(guild_settings),
            "入れ替えた設定を読めていない"
        );
    }

    /// 手元の設定（書き換えの時刻は外す。Rust では保存のときに押す）。
    fn cached(&self) -> Value {
        let snapshot = self.settings.snapshot();
        let mut guild = snapshot.guild(GUILD_ID).cloned().unwrap_or(Value::Null);
        if let Some(map) = guild.as_object_mut() {
            map.remove("_updated_at");
        }
        guild
    }
}

/// 全部の例で、どうなったか・Discord と合成の API にしたこと・終わったあとの設定が、Python と同じであること。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn test_notifications_match_python() {
    let cases = read("cases.json");
    let expected = read("expected.json");
    let cases = cases["cases"].as_array().unwrap();
    let answers = expected["cases"].as_array().unwrap();
    assert_eq!(
        cases.len(),
        answers.len(),
        "例と基準の数が違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
    );
    let now = DateTime::parse_from_rfc3339(expected["now"].as_str().unwrap()).unwrap();
    let (base, seen) = support::start_fake_discord(respond).await;
    let http = support::http_to(&base);
    let stage = Stage::new().await;
    let locks = StickyLocks::default();
    let empty = json!({});
    let handles = |_: u64| true;
    let mut wrong = Vec::new();
    for (case, answer) in cases.iter().zip(answers) {
        assert_eq!(case["name"], answer["name"], "例と基準の並びが違う");
        stage.store(case.get("settings").unwrap_or(&empty)).await;
        let cache = Arc::new(cache_for(case));
        let speech = TestSpeech::new(&base, Arc::clone(&cache), case["temp_vc"].as_u64());
        seen.lock().unwrap().clear();
        let deps = Deps {
            http: &http,
            cache: &cache,
            settings: &stage.settings,
            sticky_locks: &locks,
            speech: &speech,
            bot_id: Some(BOT),
            handles: &handles,
            now,
        };
        let kind = Kind::from_name(case["kind"].as_str().unwrap()).unwrap();
        let payload = answer["payload_text"].as_str().unwrap();
        let outcome = dev_test_notify::run_signal(&deps, kind, payload).await;
        let done = effects(&seen.lock().unwrap());
        let got =
            json!({"outcome": outcome_json(&outcome), "effects": done, "after": stage.cached()});
        let want = json!({
            "outcome": answer["outcome"],
            "effects": answer["effects"],
            "after": answer["after"],
        });
        if got != want {
            wrong.push(format!(
                "{}\n  Python: {want}\n  Rust:   {got}",
                case["name"]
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

/// `BOT_ONLY_GUILD_ID` で扱わないサーバーへの依頼は、Discord に何もせずに捨てること（Python には無い柵）。扱う
/// サーバーなら、同じ依頼で送ること（柵がほかを止めていないこと）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn a_guild_outside_bot_only_guild_id_is_left_alone() {
    let (base, seen) = support::start_fake_discord(respond).await;
    let http = support::http_to(&base);
    let stage = Stage::new().await;
    stage.store(&json!({"welcome": {"channel_id": 1001}})).await;
    let cache = Arc::new(cache_for(&json!({})));
    let speech = TestSpeech::new(&base, Arc::clone(&cache), None);
    let locks = StickyLocks::default();
    let only_other = |guild_id: u64| guild_id == 42;
    let deps = Deps {
        http: &http,
        cache: &cache,
        settings: &stage.settings,
        sticky_locks: &locks,
        speech: &speech,
        bot_id: Some(BOT),
        handles: &only_other,
        now: sycs_bot::log_channel::now_jst(),
    };
    let payload = json!({"guild_id": GUILD_ID, "channel_id": null}).to_string();
    let outcome = dev_test_notify::run_signal(&deps, Kind::Welcome, &payload).await;
    assert_eq!(
        outcome,
        Outcome::Skipped(dev_test_notify::FENCED.to_string())
    );
    assert!(seen.lock().unwrap().is_empty(), "扱わないサーバーへ送った");
    let only_this = |guild_id: u64| guild_id == GUILD_ID;
    let deps = Deps {
        handles: &only_this,
        ..deps
    };
    let outcome = dev_test_notify::run_signal(&deps, Kind::Welcome, &payload).await;
    assert!(
        matches!(
            outcome,
            Outcome::Sent {
                channel_id: 1001,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
}
