//! 投稿を検査して措置したときに、ログファイル（`bot.log`）へ出る行を確かめる。
//!
//! どのサーバーで・何が理由で・何をしたかが 1 行で分かることと、投稿の本文と利用者の名前が出ないこと。
//!
//! ほかの検査のテスト（`message_security_golden.rs`）と別の組にしてあるのは、ログの受け口を付けないテストが同じ
//! プロセスで先に走ると、tracing がその行を「誰も読まない」と覚えてしまい、ここに届かないことがあるため。
//! ここに足すテストは、最初に [`Logs::start`] を呼ぶこと。

use std::fmt::{Debug, Write as _};
use std::sync::{Arc, Mutex};

use chrono::{TimeDelta, Utc};
use serde_json::{Value, json};
use serenity::all::{ChannelId, CreateEmbed, GuildId, MessageId, RoleId, UserId};
use sycs_bot::groq::{Groq, GroqConfig};
use sycs_bot::log_channel::{Author, Level};
use sycs_bot::message_security::{
    self, Assess, Context, DeleteFailure, Effects, Judges, LogMessage, Post, Scan,
};
use sycs_bot::moderation::{AssessInput, Moderation, Verdict};
use sycs_bot::security::{
    RaidDetector, SecurityConfig, SpamCheck, SpamDetector, SpamInput, StripFailure,
};
use sycs_bot::virustotal::VtResult;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::DefaultGuard;
use tracing::{Event, Metadata, Subscriber};

/// このテストのスレッドで Bot が出したログ（INFO 以上。`レベル 本文 項目=値…`）。
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<String>>>);

impl Logs {
    /// 集め始める。返した印を持っている間だけ集める。
    fn start() -> (Self, DefaultGuard) {
        let logs = Self::default();
        let guard = tracing::subscriber::set_default(logs.clone());
        (logs, guard)
    }

    fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// ログ 1 件の本文と項目を、1 本の文字にする。
struct Line(String);

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == "message" {
            write!(self.0, " {value:?}").unwrap();
        } else {
            write!(self.0, " {}={value:?}", field.name()).unwrap();
        }
    }
}

impl Subscriber for Logs {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.target().starts_with("sycs_bot::") && *metadata.level() <= tracing::Level::INFO
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut line = Line(event.metadata().level().to_string());
        event.record(&mut line);
        self.0.lock().unwrap().push(line.0);
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

const GUILD: u64 = 1001;
const USER: u64 = 2002;
const CHANNEL: u64 = 3003;
const OTHER_CHANNEL: u64 = 3004;
const TEXT: &str = "限定セール https://sale.example/x";
const NAME: &str = "nelly";

/// 偽物の Discord。決めたチャンネルの削除・決めたロールの剥奪・タイムアウトを、権限が無いと断る。
#[derive(Default)]
struct Fake {
    locked_channel: Option<u64>,
    locked_role: Option<u64>,
    timeout_denied: bool,
}

impl Effects for Fake {
    async fn send_log_embed(&self, _: Level, _: CreateEmbed) -> Option<LogMessage> {
        None
    }

    async fn edit_log_embed(&self, _: LogMessage, _: CreateEmbed) -> Result<(), String> {
        Ok(())
    }

    async fn delete_message(&self, channel: ChannelId, _: MessageId) -> Result<(), DeleteFailure> {
        if self.locked_channel == Some(channel.get()) {
            return Err(DeleteFailure::Failed("Missing Permissions".into()));
        }
        Ok(())
    }

    async fn timeout(&self, _: i64) -> Result<(), StripFailure> {
        if self.timeout_denied {
            return Err(StripFailure::Forbidden);
        }
        Ok(())
    }

    async fn remove_role(&self, role: RoleId) -> Result<(), StripFailure> {
        if self.locked_role == Some(role.get()) {
            return Err(StripFailure::Forbidden);
        }
        Ok(())
    }

    async fn log_action(&self, _: Level, _: &str, _: &[(String, String)], _: Option<u32>) {}
}

/// 前からいる人の、リンクが 1 つある投稿。
fn post() -> Post {
    Post {
        guild_id: GuildId::new(GUILD),
        channel_id: ChannelId::new(CHANNEL),
        message_id: MessageId::new(500),
        user_id: UserId::new(USER),
        content: TEXT.into(),
        attachments: Vec::new(),
        attachment_files: Vec::new(),
        roles: [11, 12, 13].map(RoleId::new).to_vec(),
        joined_at: Some(Utc::now() - TimeDelta::days(400)),
        voice_channel: None,
        display_name: NAME.into(),
        is_admin: false,
        bot_can_timeout: true,
        author: Author {
            id: USER,
            name: NAME.into(),
            avatar_url: String::new(),
        },
    }
}

/// VirusTotal が `malicious`、AI が `verdict` と答えるところで [`post`] を検査し、出たログを返す。
async fn check(
    fx: &Fake,
    settings: Value,
    spam: &SpamDetector,
    malicious: i64,
    verdict: Verdict,
) -> Vec<String> {
    let (logs, _guard) = Logs::start();
    let scan: Scan = Arc::new(move |_| {
        Box::pin(async move {
            VtResult {
                status: "ok".into(),
                kind: "url".into(),
                malicious,
                suspicious: 0,
                reason: None,
            }
        })
    });
    let assess: Assess = Arc::new(move |_| Box::pin(async move { verdict }));
    let judges = Judges {
        scan,
        assess,
        scan_concurrency: message_security::DEFAULT_SCAN_CONCURRENCY,
    };
    let config = SecurityConfig::default();
    let raid = RaidDetector::default();
    let cx = Context {
        settings: Some(&settings),
        config: &config,
        spam,
        raid: &raid,
        judges: &judges,
        clock: message_security::system_clock,
    };
    message_security::check_message(fx, &cx, &post()).await;
    let lines = logs.lines();
    for secret in [TEXT, "sale.example", NAME] {
        assert!(!lines.iter().any(|l| l.contains(secret)), "{lines:?}");
    }
    lines
}

/// 危険な投稿: 理由の印・判定と、人への措置（タイムアウトか、外したロールの数）が出ること。
#[tokio::test]
async fn a_dangerous_post_leaves_the_reason_and_the_action() {
    let spam = SpamDetector::default();
    let fx = Fake {
        locked_role: Some(12),
        ..Fake::default()
    };
    // VirusTotal が決めた（タイムアウトを使わないサーバー。12 で断られ、その上の 13 には手を出さない）。
    assert_eq!(
        check(&fx, json!({}), &spam, 12, Verdict::Dangerous).await,
        [
            "INFO メッセージの検査で措置しました guild=1001 user=2002 ch=3003 \
             理由=VT_DANGEROUS,GPT:DANGEROUS 判定=DANGEROUS 措置=危険 消した=1 消せなかった=0 \
             人への措置=ロールを 1 個外し、2 個は外せなかった（権限不足）"
        ]
    );
    // AI が決めた（タイムアウトを使うサーバー）。
    let timeout = json!({"security_timeout_enabled": true});
    let spam = SpamDetector::default();
    assert_eq!(
        check(&fx, timeout, &spam, 0, Verdict::Dangerous).await,
        [
            "INFO メッセージの検査で措置しました guild=1001 user=2002 ch=3003 \
             理由=GPT:DANGEROUS 判定=DANGEROUS 措置=危険 消した=1 消せなかった=0 \
             人への措置=タイムアウト 24 時間"
        ]
    );
}

/// 削除もタイムアウトも断られたとき: どちらの理由も、措置の 1 行で分かること。
#[tokio::test]
async fn refusals_are_explained_on_the_same_line() {
    let fx = Fake {
        locked_channel: Some(CHANNEL),
        timeout_denied: true,
        ..Fake::default()
    };
    let settings = json!({"security_timeout_enabled": true});
    let spam = SpamDetector::default();
    let lines = check(&fx, settings, &spam, 0, Verdict::Dangerous).await;
    assert_eq!(
        lines.last().unwrap(),
        "INFO メッセージの検査で措置しました guild=1001 user=2002 ch=3003 \
         理由=GPT:DANGEROUS 判定=DANGEROUS 措置=危険 消した=0 \
         消せなかった=1（ch=3003: Missing Permissions） \
         人への措置=タイムアウトできなかった（権限不足）"
    );
}

/// 消せなかった投稿: サーバーと、その投稿があったチャンネル（検査した投稿のチャンネルではない）が出ること。
#[tokio::test]
async fn a_failed_delete_names_the_server_and_the_channel() {
    let spam = SpamDetector::default();
    let now = message_security::system_clock();
    for (channel_id, message_id, ago) in [(CHANNEL, 100, 30.0), (OTHER_CHANNEL, 101, 10.0)] {
        let prior = SpamInput {
            guild_id: GUILD,
            user_id: USER,
            channel_id,
            message_id,
            content: TEXT,
            attachments: &[],
        };
        spam.check(&prior, now - ago);
    }
    let fx = Fake {
        locked_channel: Some(OTHER_CHANNEL),
        ..Fake::default()
    };
    assert_eq!(
        check(&fx, json!({}), &spam, 0, Verdict::Safe).await,
        [
            "WARN 投稿を消せませんでした（その件は飛ばして続けます） guild=1001 ch=3004: Missing Permissions",
            "INFO メッセージの検査で措置しました guild=1001 user=2002 ch=3003 \
             理由=SPAM,GPT:SAFE 判定=SAFE 措置=スパム 消した=2 \
             消せなかった=1（ch=3004: Missing Permissions） 人への措置=なし",
        ]
    );
}

/// 措置しなかった投稿は、INFO 以上のログを出さないこと（発言のたびに 1 行増えないように）。
#[tokio::test]
async fn a_post_left_alone_is_quiet() {
    let spam = SpamDetector::default();
    let lines = check(&Fake::default(), json!({}), &spam, 0, Verdict::Suspicious).await;
    assert!(lines.is_empty(), "{lines:?}");
}

/// 要求を 1 つ受けて、`reply` と答える偽物の Groq。
async fn fake_groq(reply: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let body = json!({"choices": [{"message": {"content": reply}}]}).to_string();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        // 本文（JSON）まで届いてから答える。
        let mut got = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let n = sock.read(&mut chunk).await.unwrap();
            got.extend_from_slice(&chunk[..n]);
            let head = got.windows(4).position(|w| w == b"\r\n\r\n");
            let done = head.is_some_and(|i| serde_json::from_slice::<Value>(&got[i + 4..]).is_ok());
            if n == 0 || done {
                break;
            }
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        sock.write_all(response.as_bytes()).await.unwrap();
    });
    base
}

/// Groq が答えた判定の名前が出ること（Workers AI の行と同じ `判定=`）。
#[tokio::test]
async fn the_groq_verdict_is_logged() {
    let (logs, _guard) = Logs::start();
    let groq = Groq::new(GroqConfig {
        api_key: Some("test-key".into()),
        base_url: fake_groq("This is DANGEROUS.").await,
        max_concurrent: 1,
        min_interval: 0.0,
        max_retries: 0,
        retry_base_delay: 0.5,
        retry_max_delay: 0.5,
        max_retry_after: 30.0,
        proxy: None,
    });
    let verdict = Moderation::new(Arc::new(groq), 300.0)
        .assess(&AssessInput {
            text: TEXT,
            vt_results: &[],
            spam: &SpamCheck::default(),
            is_new_member: false,
            new_account_days: None,
            links: 1,
            attachments: 0,
            unicode_trick: false,
        })
        .await;
    assert_eq!(verdict, Verdict::Dangerous);
    assert_eq!(logs.lines(), ["INFO Groq に尋ねました 判定=DANGEROUS"]);
}
