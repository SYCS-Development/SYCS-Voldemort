//! 開発者パネルの「通知テスト」。Python の `services/dev_test_notify.py` と、依頼の中身を読む
//! `events/background_tasks.py` の `_signal_test_notify`。
//!
//! 管理画面の開発者パネルが `test_<種類>` の依頼（中身は `{"guild_id": …, "channel_id": …|null, "created_at": …}`）を置き、
//! Bot が取り出して、そのサーバーの設定どおりの送り先へテスト用の通知を送る。種類は 7 つ（[`Kind`]）。
//!
//! Python の方針をそのまま写す:
//!
//! 1. 本番と同じ部品・同じ既定の文面を使う。歓迎・お別れは [`crate::welcome`] の差し込みと既定の文、スティッキーは
//!    [`crate::sticky::post_now`]（本番の貼り直しと同じ排他・同じ書き戻し）、読み上げは本番と同じ文の作り方
//!    （[`crate::tts::message_utterance`]）と合成・積み方（[`crate::tts_voice::synthesize_and_enqueue`]）。ログ出力は
//!    本番の `build_log_embed` と同じ形を、設定のレベルの文字のまま組む（[`log_test_embed`]）
//! 2. `channel_id` を指定したら、その機能の本番用のチャンネル設定を一切見ずに、そこへ直接送る
//! 3. 送り先が決まらなければ、理由を 1 文にして警告のログに残す（候補を並べず、最初に当たった理由だけ）
//!
//! どこへ何を送るか（本文・Embed・リアクション・合成に渡す文）・理由の文・結果の文・書き戻した設定は、本物の Python に
//! 同じ設定とサーバーを与えた基準（`tests/fixtures/dev_test_notify/`）と、1 つ残らず比べている。
//!
//! Python と変えたところ:
//!
//! - `BOT_ONLY_GUILD_ID`（[`crate::config::BotConfig::handles`]）で扱わないサーバーへの依頼は、送らずに捨てる（Python には
//!   無い柵。スティッキーの指示・地震のリプレイなど、ほかの依頼と同じ扱い）
//! - 読み上げの読み手は、Bot 自身（Python の `guild.me`）がキャッシュに居なければ ID のいちばん小さいメンバー（Python は
//!   キャッシュに入った順の最初の人。serenity のキャッシュは入った順を持たない）
//! - **リアクションロールは、本番（[`crate::reaction_roles`]）と同じ形で設定を読む**（メッセージ ID → {絵文字 → ロール}）。
//!   Python は、項目を `{"channel_id", "emoji", "role_id"}` の形だと思って読んでいて、実際の設定では
//!   「(絵文字なし) → (ロールが見つかりません)」しか出なかった。Python を消したあと（2026-11-30）、本人の了解を得て直した。
//!   送り先の設定は無い（設定はメッセージごとで、チャンネルを持たない）ので、`channel_id` の指定が要る。ロールの
//!   メンションを並べるので、そのロールの人たちに通知が飛ばないようにして送る。基準のこの種類の例は、手で書き直した

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, FixedOffset};
use serde_json::{Map, Value};
use serenity::all::{
    Cache, ChannelId, CreateAllowedMentions, CreateEmbed, CreateEmbedFooter, CreateMessage,
    GuildId, Http, MessageId, ReactionType, UserId,
};
use sycs_core::settings::SettingsCache;
use tracing::info;

use crate::commands::server::python::{dict_setting, first_chars, strip};
use crate::commands::settings::python_truthy;
use crate::djaudio::settings::python_int;
use crate::log_channel;
use crate::python_repr::{python_repr, python_str};
use crate::reaction_roles;
use crate::sticky::{self, StickyCtx, StickyLocks};
use crate::tts::{self, Utterance};
use crate::tts_voice::BoxFuture;
use crate::vc_notify;
use crate::welcome::{self, Values};

/// 歓迎・お別れのテストで `{user}` に差し込む文（Python と同じ。本物のメンションにすると、その人に通知が飛ぶ）。
const TEST_USER_MENTION: &str = "**@テストユーザー**";
/// 歓迎・お別れのテストで `{username}` に差し込む名前。
const TEST_USER_NAME: &str = "テストユーザー";
/// 読み上げのテストで読む文。
const TTS_TEST_TEXT: &str = "これは読み上げのテストです。";
/// リアクションロールのテストで、表示する組・付ける絵文字の上限（Discord が 1 つのメッセージに付けられる
/// リアクションは 20 種類まで）。
const SHOWN_LIMIT: usize = 20;
/// 送る本文の長さの上限（Discord は 2000 文字まで。超えると送れない）。
const CONTENT_LIMIT: usize = 2000;
/// discord.py の `Color.blue()`（VC 通知のテストの色）。
const BLUE: u32 = 0x34_98_DB;
/// discord.py の `Color.light_grey()`（知らないログレベルの色）。
const LIGHT_GREY: u32 = 0x97_9C_9F;
/// サーバーがキャッシュに無いときの理由（Python の `resolve_channel` の 1 つ目）。
const NOT_CACHED: &str = "bot がこのギルドをまだキャッシュしていません（未参加、または再起動直後）";
/// `BOT_ONLY_GUILD_ID` で扱わないサーバーのときの理由（Python には無い）。
pub const FENCED: &str = "BOT_ONLY_GUILD_ID で扱わないサーバーです（このプロセスからは送りません）";

/// 通知テストの種類。Python の `_TEST_KINDS` の鍵と、人が読む名前。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// 歓迎（`welcome`）。
    Welcome,
    /// お別れ（`goodbye`）。
    Goodbye,
    /// VC の入退室の通知（`vc`）。
    Vc,
    /// ログ出力（`logging`）。
    Logging,
    /// スティッキー（`sticky`）。
    Sticky,
    /// リアクションロール（`reaction_roles`）。
    ReactionRoles,
    /// 読み上げ（`tts`）。
    Tts,
}

impl Kind {
    /// 全部の種類（Python の `_TEST_KINDS` の並び）。
    pub const ALL: &'static [Kind] = &[
        Kind::Welcome,
        Kind::Goodbye,
        Kind::Vc,
        Kind::Logging,
        Kind::Sticky,
        Kind::ReactionRoles,
        Kind::Tts,
    ];

    /// 依頼の用途名の `test_` のあと（Python の `_TEST_KINDS` の鍵）。
    pub fn name(self) -> &'static str {
        match self {
            Self::Welcome => "welcome",
            Self::Goodbye => "goodbye",
            Self::Vc => "vc",
            Self::Logging => "logging",
            Self::Sticky => "sticky",
            Self::ReactionRoles => "reaction_roles",
            Self::Tts => "tts",
        }
    }

    /// 人が読む名前（Python の `kind_label`）。
    pub fn label(self) -> &'static str {
        match self {
            Self::Welcome => "ウェルカム",
            Self::Goodbye => "お別れ",
            Self::Vc => "VC通知",
            Self::Logging => "ログ出力",
            Self::Sticky => "スティッキー",
            Self::ReactionRoles => "リアクションロール",
            Self::Tts => "読み上げ",
        }
    }

    /// 名前（`test_` のあと）から。知らない名前は `None`（Python の `kind not in KINDS`）。
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|kind| kind.name() == name)
    }
}

/// 1 件の通知テストがどうなったか。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// 送った。送り先のチャンネルと、Python の `run_test` がログに残す結果の文。
    Sent {
        /// 送り先のチャンネル。
        channel_id: u64,
        /// 結果の文（「ウェルカムメッセージを送りました」など）。
        result: String,
    },
    /// 送り先が決まらなかった（理由の文。Python の `resolve_channel` の理由）。
    Skipped(String),
    /// Python では例外になるところ（依頼が読めない・設定が壊れている・送れなかった）。理由の文は Python と同じではない。
    Failed(String),
}

/// 読み上げのテストに要るもの（本番は [`crate::handler::AppState`]。テストは偽物の合成の API に向けたもの）。
pub trait Speech: Send + Sync {
    /// 一時参加（`/tts join`）中の VC。Python の `_temp_overrides`。
    fn temp_override(&self, guild: u64) -> Option<u64>;
    /// 合成して読み上げの係に積む。Python の `enqueue_message` の、文を作ったあと
    /// （本番は [`crate::tts_voice::synthesize_and_enqueue`]）。
    fn speak(&self, guild: u64, utterance: Utterance) -> BoxFuture<'_, ()>;
}

/// 通知テストに要るもの。
pub struct Deps<'a> {
    /// Discord へ送る口。
    pub http: &'a Http,
    /// serenity のキャッシュ（サーバー・チャンネル・ロール・メンバー）。
    pub cache: &'a Cache,
    /// ギルドごとの設定（スティッキーは貼ったメッセージの ID を書き戻す）。
    pub settings: &'a SettingsCache,
    /// スティッキーのチャンネルごとの排他（本番の貼り直しと同じもの）。
    pub sticky_locks: &'a StickyLocks,
    /// 読み上げ。
    pub speech: &'a dyn Speech,
    /// Bot 自身のユーザー ID（Python の `guild.me`。読み上げの読み手）。
    pub bot_id: Option<u64>,
    /// このサーバーを扱うか（`BOT_ONLY_GUILD_ID`）。
    pub handles: &'a (dyn Fn(u64) -> bool + Sync),
    /// いまの日本時間（ログ出力のテストの Embed の時刻）。
    pub now: DateTime<FixedOffset>,
}

/// 依頼の中身のうち、使うもの。Python の `json.loads(sig_content)` → `int(payload.get("guild_id", 0))`・
/// `payload.get("channel_id")`。
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    /// 送るサーバー（`int(payload.get("guild_id", 0))`）。
    pub guild_id: i128,
    /// 送り先の指定（`payload.get("channel_id")`。null は指定なし）。数として読むのは送り先を決めるとき（サーバーが
    /// 見つかったあと。Python と同じ順なので、サーバーが無ければ、読めない値でも「キャッシュしていない」が理由になる）。
    pub channel_id: Option<Value>,
}

/// 依頼の中身を読む。読めなければ `Err`（Python では `json.loads`・`.get`・`int()` の例外）。
pub fn parse_request(payload: &str) -> Result<Request, String> {
    let value: Value = serde_json::from_str(payload)
        .map_err(|e| format!("依頼の中身を JSON として読めません: {e}"))?;
    let map = match value {
        Value::Object(map) => map,
        other => {
            return Err(format!(
                "依頼の中身が辞書ではありません: {}",
                python_repr(&other)
            ));
        }
    };
    let guild_id = match map.get("guild_id") {
        None => 0,
        Some(value) => python_int(value)
            .ok_or_else(|| format!("guild_id を整数として読めません: {}", python_repr(value)))?,
    };
    let channel_id = map.get("channel_id").filter(|v| !v.is_null()).cloned();
    Ok(Request {
        guild_id,
        channel_id,
    })
}

/// 依頼 1 件（`test_<種類>` の中身）を実行し、どうなったかを返す。Python の `_signal_test_notify` → `run_test`。
///
/// 送った・送り先が決まらなかったことは、Python と同じ文でここがログに残す。[`Outcome::Failed`]（Python では例外）は
/// 呼ぶ側（依頼の巡回）が残す。
pub async fn run_signal(deps: &Deps<'_>, kind: Kind, payload: &str) -> Outcome {
    match parse_request(payload) {
        Ok(request) => run_test(deps, kind, request.guild_id, request.channel_id.as_ref()).await,
        Err(e) => Outcome::Failed(e),
    }
}

/// 1 件のテスト送信。Python の `run_test`（送り先を決め、種類ごとの中身を送り、結果をログに残す）。
pub async fn run_test(
    deps: &Deps<'_>,
    kind: Kind,
    guild_id: i128,
    override_channel: Option<&Value>,
) -> Outcome {
    // 扱わないサーバー（BOT_ONLY_GUILD_ID）へは送らない。0 以下の ID は、柵が無ければ扱う（そのあとキャッシュに
    // 無いので理由つきで送らない。Python と同じ）、柵があれば扱わない。
    if !(deps.handles)(u64::try_from(guild_id).unwrap_or(0)) {
        return skipped(kind, guild_id, FENCED.to_string());
    }
    let (guild, channel) = match resolve_channel(deps, kind, guild_id, override_channel) {
        Ok(found) => found,
        Err(Unresolved::Reason(reason)) => return skipped(kind, guild_id, reason),
        Err(Unresolved::Broken(e)) => return Outcome::Failed(e),
    };
    let sent = match kind {
        Kind::Welcome | Kind::Goodbye => send_welcome_like(deps, kind, guild, channel).await,
        Kind::Vc => send_vc(deps, channel).await,
        Kind::Logging => send_logging(deps, guild, channel).await,
        Kind::Sticky => send_sticky(deps, guild, channel).await,
        Kind::ReactionRoles => send_reaction_roles(deps, guild, channel).await,
        Kind::Tts => send_tts(deps, guild, channel).await,
    };
    match sent {
        Ok(result) => {
            info!(
                "開発者パネルの通知テスト test_notify({}): guild={guild_id} ch={channel} {result}",
                kind.name()
            );
            Outcome::Sent {
                channel_id: channel,
                result,
            }
        }
        Err(e) => Outcome::Failed(e),
    }
}

/// 送らなかったことを Python と同じ文で残す。
fn skipped(kind: Kind, guild_id: i128, reason: String) -> Outcome {
    // 送り先が未設定などの、パネルの操作の結果（理由はパネルにも返る）。利用の記録なので INFO。
    info!(
        "開発者パネルの通知テスト test_notify({}): guild={guild_id} へは送りませんでした（理由: {reason}）",
        kind.name()
    );
    Outcome::Skipped(reason)
}

/// 送り先が決まらなかったわけ。
enum Unresolved {
    /// 理由の文（Python は `None, 理由` を返す）。
    Reason(String),
    /// 設定・指定が読めない（Python では例外）。
    Broken(String),
}

/// 送り先を決める。決まれば（サーバー, チャンネル）。Python の `resolve_channel`。
///
/// 地震の通知の送り先の決め方と同じく、候補を並べず、最初に当たった理由だけを返す。
fn resolve_channel(
    deps: &Deps<'_>,
    kind: Kind,
    guild_id: i128,
    override_channel: Option<&Value>,
) -> Result<(u64, u64), Unresolved> {
    let Some(guild) = cached_guild(deps.cache, guild_id) else {
        return Err(Unresolved::Reason(NOT_CACHED.to_string()));
    };
    if let Some(value) = override_channel {
        let id = python_int(value).ok_or_else(|| {
            Unresolved::Broken(format!(
                "channel_id を整数として読めません: {}",
                python_repr(value)
            ))
        })?;
        return text_channel(deps.cache, guild, id)
            .map(|channel| (guild, channel))
            .ok_or_else(|| {
                Unresolved::Reason(format!(
                    "指定チャンネル（{}）が見つからないか、テキストチャンネルではありません",
                    python_str(value)
                ))
            });
    }
    let configured = {
        let snapshot = deps.settings.snapshot();
        configured_channel_id(kind, snapshot.guild(guild)).map_err(Unresolved::Broken)?
    };
    let Some(id) = configured else {
        return Err(Unresolved::Reason(format!(
            "「{}」のチャンネルが未設定です（送信先チャンネルIDの指定もありません）",
            kind.label()
        )));
    };
    text_channel(deps.cache, guild, id)
        .map(|channel| (guild, channel))
        .ok_or_else(|| {
            Unresolved::Reason(format!(
                "設定されているチャンネル（{id}）が見つからないか、テキストチャンネルではありません"
            ))
        })
}

/// キャッシュにあるサーバーなら、その ID。Python の `bot.get_guild(guild_id)`（0 以下・大きすぎる ID は無い）。
fn cached_guild(cache: &Cache, guild_id: i128) -> Option<u64> {
    let id = u64::try_from(guild_id).ok().filter(|id| *id > 0)?;
    cache.guild(GuildId::new(id)).is_some().then_some(id)
}

/// そのサーバーのテキストチャンネル（お知らせを含む）なら、その ID。Python の
/// `isinstance(guild.get_channel(id), discord.TextChannel)`（スレッド・VC・カテゴリは入らない）。
fn text_channel(cache: &Cache, guild: u64, id: i128) -> Option<u64> {
    let id = u64::try_from(id).ok().filter(|id| *id > 0)?;
    log_channel::text_channel(cache, GuildId::new(guild), Some(id)).map(ChannelId::get)
}

/// チャンネル・ロールの ID として使える正の整数。Python の `_as_id`（`int(value)` が読めて 0 より大きいときだけ。
/// 0・負・読めない値は「未設定」。設定では未設定を 0 で表すことがあるため）。
pub fn as_id(value: Option<&Value>) -> Option<i128> {
    value.and_then(python_int).filter(|id| *id > 0)
}

/// その機能の本番用のチャンネル。未設定なら `None`。設定が読めない形なら `Err`（Python では例外）。Python の
/// `_configured_channel_id`。
///
/// - 歓迎・お別れ: `welcome`・`goodbye` の `channel_id`
/// - VC 通知: `vc_notify_channel_id`（読めなければ 0 = 未設定。Python の `_get_int_setting`）
/// - ログ出力: `log_channel_id`
/// - スティッキー: `sticky_messages` の最初のチャンネル（設定はチャンネルごと）
/// - リアクションロール: 無い（設定はメッセージ ID → {絵文字 → ロール} で、チャンネルを持たない。送り先は `channel_id` で
///   指定する。Python は、設定の項目に `channel_id` があると思って探していた）
/// - 読み上げ: 無い（送り先は `channel_id` で指定する）
pub fn configured_channel_id(kind: Kind, guild: Option<&Value>) -> Result<Option<i128>, String> {
    Ok(match kind {
        Kind::Welcome => as_id(dict(guild, "welcome")?.get("channel_id")),
        Kind::Goodbye => as_id(dict(guild, "goodbye")?.get("channel_id")),
        Kind::Vc => as_id(guild.and_then(|g| g.get("vc_notify_channel_id"))),
        Kind::Logging => as_id(guild.and_then(|g| g.get("log_channel_id"))),
        Kind::Sticky => dict(guild, "sticky_messages")?
            .keys()
            .next()
            .and_then(|key| as_id(Some(&Value::String(key.clone())))),
        Kind::ReactionRoles | Kind::Tts => None,
    })
}

/// サーバーの設定の中の辞書。Python の `_get_dict_setting`（辞書でない値は例外。その文を返す）。
fn dict<'a>(guild: Option<&'a Value>, key: &'static str) -> Result<&'a Map<String, Value>, String> {
    dict_setting(guild, key).map_err(|e| e.to_string())
}

/// テスト送信の本文の頭（`🧪 **[テスト送信 — 名前]**`）。
fn header(label: &str) -> String {
    format!("🧪 **[テスト送信 — {label}]**")
}

/// チャンネルへ送り、送ったメッセージの ID を返す。送れなければ `Err`（Python では例外）。
async fn send(deps: &Deps<'_>, channel: u64, message: CreateMessage) -> Result<MessageId, String> {
    ChannelId::new(channel)
        .send_message(deps.http, message)
        .await
        .map(|sent| sent.id)
        .map_err(|e| format!("チャンネル {channel} へ送れませんでした: {e}"))
}

/// 歓迎・お別れ。Python の `_send_welcome_like`（本番の `render_template` と本番の既定の文面をそのまま使う）。
async fn send_welcome_like(
    deps: &Deps<'_>,
    kind: Kind,
    guild: u64,
    channel: u64,
) -> Result<String, String> {
    let (key, default) = match kind {
        Kind::Goodbye => ("goodbye", welcome::DEFAULT_GOODBYE),
        _ => ("welcome", welcome::DEFAULT_WELCOME),
    };
    let template = {
        let snapshot = deps.settings.snapshot();
        let block = dict(snapshot.guild(guild), key)?;
        message_template(block.get("message"), default)?
    };
    let (server, count) = deps
        .cache
        .guild(GuildId::new(guild))
        .map(|g| (g.name.clone(), g.member_count))
        .ok_or_else(|| "サーバーがキャッシュから消えました".to_string())?;
    let text = welcome::render_template(
        &template,
        &Values {
            user: TEST_USER_MENTION,
            username: TEST_USER_NAME,
            server: &server,
            count: Some(count),
        },
    );
    let content = format!("{}\n{text}", header(kind.label()));
    send(deps, channel, CreateMessage::new().content(content)).await?;
    Ok(format!("{}メッセージを送りました", kind.label()))
}

/// 文面の雛形。Python の `settings.get("message") or default`。そのあと `render_template` が `.replace` を呼ぶので、
/// 空でない文字列でない値（数・真・中身のある並びや辞書）は Python では例外になる。
pub fn message_template(value: Option<&Value>, default: &str) -> Result<String, String> {
    match value {
        Some(Value::String(text)) if !text.is_empty() => Ok(text.clone()),
        Some(other) if python_truthy(Some(other)) => Err(format!(
            "文面が文字列ではありません: {}",
            python_repr(other)
        )),
        _ => Ok(default.to_string()),
    }
}

/// VC の入退室の通知。Python の `_send_vc`（見た目だけを再現した決まった Embed。VC の様子は読まない）。
async fn send_vc(deps: &Deps<'_>, channel: u64) -> Result<String, String> {
    let embed = CreateEmbed::new()
        .title("🎙️ テストユーザー が参加しました")
        .description("VC: テストチャンネル")
        .colour(BLUE)
        .footer(CreateEmbedFooter::new("🧪 テスト送信 — VC通知"));
    send(deps, channel, CreateMessage::new().embed(embed)).await?;
    Ok("VC通知を送りました".into())
}

/// ログ出力。Python の `_send_logging`（本番の `build_log_embed` と同じ Embed を、設定のレベルで組む）。
async fn send_logging(deps: &Deps<'_>, guild: u64, channel: u64) -> Result<String, String> {
    let level = {
        let snapshot = deps.settings.snapshot();
        log_level(snapshot.guild(guild))
    };
    let message = CreateMessage::new()
        .content(header(Kind::Logging.label()))
        .embed(log_test_embed(&level, deps.now));
    send(deps, channel, message).await?;
    Ok(format!("ログ出力テスト（{level}）を送りました"))
}

/// 設定のログレベル（大文字）。Python の `str(get_log_settings(guild).get("level") or "INFO").upper()`。保存の鍵は
/// `log_level`。無ければ INFO、null は NONE（`str(None)`）、空なら INFO。知らない名前（WARNING など）もそのまま。
pub fn log_level(guild: Option<&Value>) -> String {
    let level = guild
        .and_then(|g| g.get("log_level"))
        .map_or_else(|| "INFO".to_string(), |v| python_str(v).to_uppercase());
    if level.is_empty() {
        "INFO".to_string()
    } else {
        level
    }
}

/// ログ出力のテストの Embed。Python の `build_log_embed(level, "開発者パネルからのテスト送信です。", fields=…)`。
///
/// 作者は無し（色はレベルの色。知らないレベルは light_grey）。題は 256 文字で切る（印は付けない）。項目の値は
/// 印も含めて 1024 文字に収める。時刻は日本時間。
pub fn log_test_embed(level: &str, now: DateTime<FixedOffset>) -> CreateEmbed {
    let colour = log_channel::Level::parse(level).map_or(LIGHT_GREY, log_channel::Level::colour);
    CreateEmbed::new()
        .title(first_chars(&format!("[{level}] ボットログ"), 256))
        .description("開発者パネルからのテスト送信です。")
        .colour(colour)
        .field("きっかけ", "開発者パネル → 通知テスト", false)
        .field("ログレベル設定", log_channel::fit_field_value(level), false)
        .footer(CreateEmbedFooter::new(format!(
            "時刻 (JST): {}",
            now.format("%Y-%m-%d %H:%M:%S")
        )))
}

/// スティッキー。Python の `_send_sticky`（そのチャンネルに設定があれば本番と同じ貼り直し。無ければ、無いと分かる
/// 文を送る）。
async fn send_sticky(deps: &Deps<'_>, guild: u64, channel: u64) -> Result<String, String> {
    let configured = {
        let snapshot = deps.settings.snapshot();
        let stickies = dict(snapshot.guild(guild), "sticky_messages")?;
        // Python の `if not entry or not entry.get("content")`（空でない辞書でない値は `.get` で例外）。
        match stickies.get(&channel.to_string()) {
            Some(Value::Object(entry)) if !entry.is_empty() => python_truthy(entry.get("content")),
            Some(other) if python_truthy(Some(other)) => {
                return Err(format!(
                    "スティッキーの設定が辞書ではありません: {}",
                    python_repr(other)
                ));
            }
            _ => false,
        }
    };
    if !configured {
        let content = format!(
            "{}\nこのチャンネルにはスティッキーが設定されていないため、本番でも何も投稿されません。",
            header(Kind::Sticky.label())
        );
        send(deps, channel, CreateMessage::new().content(content)).await?;
        return Ok("スティッキー未設定であることを通知しました".into());
    }
    let ctx = StickyCtx {
        http: deps.http,
        cache: deps.cache,
        settings: deps.settings,
        locks: deps.sticky_locks,
    };
    // 送れなかったことは、本番の貼り直しの中でログに残る（Python の `_post_once` も中で残して、ここは成功を返す）。
    sticky::post_now(&ctx, guild, channel).await;
    Ok("スティッキーを投稿しました".into())
}

/// リアクションロール。設定されている組み合わせ（メッセージごとの、絵文字 → ロール）を表示し、絵文字を実際に付けてみる
/// （「絵文字がもう無い・Bot が使えない」がよくある故障なので、付けて確かめる）。
///
/// 設定は、本番（[`crate::reaction_roles`]）と同じ形で読む（[`role_pairs`]）。ロールのメンションを並べるので、そのロールの
/// 人たちに通知が飛ばないようにして送る（テストの送信で人を呼び出さない）。
async fn send_reaction_roles(deps: &Deps<'_>, guild: u64, channel: u64) -> Result<String, String> {
    let label = Kind::ReactionRoles.label();
    let (pairs, names) = {
        let snapshot = deps.settings.snapshot();
        let mappings = dict(snapshot.guild(guild), "reaction_roles")?;
        let (roles, names) = roles_and_emojis(deps.cache, guild);
        (role_pairs(mappings, &roles), names)
    };
    if pairs.is_empty() {
        let content = format!(
            "{}\nこのサーバーにはリアクションロールが設定されていません。",
            header(label)
        );
        send(deps, channel, CreateMessage::new().content(content)).await?;
        return Ok("リアクションロール未設定であることを通知しました".into());
    }
    let content = format!(
        "{}\n設定されている組み合わせです（このメッセージのリアクションではロールは付きません）。\n{}",
        header(label),
        overview_lines(&pairs).join("\n")
    );
    let message = send(deps, channel, quiet_message(&content)).await?;
    let mut added = 0;
    let mut failed: Vec<&str> = Vec::new();
    for emoji in emojis_to_add(&pairs) {
        let reaction = ReactionType::Unicode(reaction_for(emoji, &names));
        let reacted = deps
            .http
            .create_reaction(ChannelId::new(channel), message, &reaction)
            .await;
        match reacted {
            Ok(()) => added += 1,
            Err(_) => failed.push(emoji),
        }
    }
    if !failed.is_empty() {
        let content = format!("⚠️ 付けられなかった絵文字: {}", failed.join(" "));
        send(deps, channel, quiet_message(&content)).await?;
    }
    let shown = pairs.len().min(SHOWN_LIMIT);
    Ok(if shown < pairs.len() {
        format!(
            "{} 件のうち {shown} 件を表示し、{added} 個の絵文字を実際に付けました",
            pairs.len()
        )
    } else {
        format!("{shown} 件を表示し、{added} 個の絵文字を実際に付けました")
    })
}

/// 誰にも通知を飛ばさないメッセージ（本文は Discord の上限まで）。設定に書かれた文字（ロールのメンション・絵文字の
/// 書き方）をそのまま並べるときに使う。
fn quiet_message(content: &str) -> CreateMessage {
    CreateMessage::new()
        .content(first_chars(content, CONTENT_LIMIT))
        .allowed_mentions(CreateAllowedMentions::new())
}

/// サーバーに在るロールの ID と、サーバーのカスタム絵文字の名前（ID → 名前）。サーバーがキャッシュに無ければ空。
fn roles_and_emojis(cache: &Cache, guild: u64) -> (HashSet<u64>, HashMap<u64, String>) {
    let Some(guild) = cache.guild(GuildId::new(guild)) else {
        return (HashSet::new(), HashMap::new());
    };
    let roles = guild.roles.keys().map(|id| id.get()).collect();
    let names = guild
        .emojis
        .iter()
        .map(|(id, emoji)| (id.get(), emoji.name.clone()))
        .collect();
    (roles, names)
}

/// リアクションロールの 1 組（どのメッセージの、どの絵文字に、どのロールが割り当ててあるか）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RolePair {
    /// 設定の鍵（リアクションロールを置いたメッセージの ID を文字にしたもの）。
    pub message: String,
    /// 設定に書いてある絵文字（前後の空白を落としたもの。空のこともある）。
    pub emoji: String,
    /// 割り当てたロール（サーバーに在るときだけ）。
    pub role: Option<u64>,
}

/// 設定されている組を、設定の順に並べる。本番（[`crate::reaction_roles`]）と同じ形で読む: `reaction_roles` は
/// メッセージ ID の文字 → {絵文字 → ロール ID}。辞書でない項目は、本番でも無いのと同じなので飛ばす。ロールの ID の
/// 読み方（数か、数の文字）も本番と同じ。
pub fn role_pairs(mappings: &Map<String, Value>, roles: &HashSet<u64>) -> Vec<RolePair> {
    let mut pairs = Vec::new();
    for (message, entry) in mappings {
        let Value::Object(entry) = entry else {
            continue;
        };
        for (emoji, role) in entry {
            pairs.push(RolePair {
                message: message.clone(),
                emoji: strip(emoji).to_string(),
                role: log_channel::as_channel_id(role).filter(|id| roles.contains(id)),
            });
        }
    }
    pairs
}

/// 表示する行。メッセージごとにまとめ、[`SHOWN_LIMIT`] 組まで。超えた分は、最後の 1 行で数だけ伝える。
pub fn overview_lines(pairs: &[RolePair]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current: Option<&str> = None;
    for pair in pairs.iter().take(SHOWN_LIMIT) {
        if current != Some(pair.message.as_str()) {
            lines.push(format!("**メッセージ {}**", pair.message));
            current = Some(pair.message.as_str());
        }
        let emoji = if pair.emoji.is_empty() {
            "(絵文字なし)"
        } else {
            pair.emoji.as_str()
        };
        let role = pair.role.map_or_else(
            || "(ロールが見つかりません)".to_string(),
            |id| format!("<@&{id}>"),
        );
        lines.push(format!("{emoji} → {role}"));
    }
    if pairs.len() > SHOWN_LIMIT {
        lines.push(format!(
            "ほか {} 件（表示は {SHOWN_LIMIT} 件まで）",
            pairs.len() - SHOWN_LIMIT
        ));
    }
    lines
}

/// 実際に付ける絵文字（設定の書き方のまま）。表示する組（[`SHOWN_LIMIT`] まで）のうち、空のものと、同じ絵文字の別の
/// 書き方（`<:a:1>` と `a:1` と `1`。本番は同じ絵文字として扱う）の 2 つ目からを除く。
pub fn emojis_to_add(pairs: &[RolePair]) -> Vec<&str> {
    let mut seen = HashSet::new();
    pairs
        .iter()
        .take(SHOWN_LIMIT)
        .map(|pair| pair.emoji.as_str())
        .filter(|emoji| !emoji.is_empty() && seen.insert(reaction_roles::emoji_key_text(emoji)))
        .collect()
}

/// discord.py が、文字で渡された絵文字をリアクションの道すじに入れる形。`convert_emoji_reaction`（`emoji.strip('<>')`。
/// `<:name:123>` は `:name:123` になる）。道すじの中では文字を逃がす（serenity は英数字以外を、discord.py は
/// `quote(safe='')` で逃がす。Discord が戻す文字は同じ）。
pub fn reaction_text(emoji: &str) -> String {
    emoji.trim_matches(['<', '>']).to_string()
}

/// リアクションとして付けるときの書き方。Unicode の絵文字と、名前つきのカスタム絵文字は [`reaction_text`] のまま。
///
/// 設定の絵文字は `<:name:123>`・`<a:name:123>`・`name:123`・`123` のどれでも同じ絵文字として扱われる
/// （[`crate::reaction_roles`]）。ID だけの書き方（`123`）は、そのまま送ると Discord が Unicode の絵文字として読んで
/// 断る（割り当ては効いているのに「付けられなかった」と出てしまう）ので、サーバーの絵文字から名前を引いて `名前:ID` に
/// する。サーバーに無い絵文字（消された・ほかのサーバーのもの）は、名前を `_` にして送る。
pub fn reaction_for(emoji: &str, names: &HashMap<u64, String>) -> String {
    let text = reaction_text(emoji);
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return text;
    }
    match text.parse::<u64>() {
        Ok(id) => format!("{}:{id}", names.get(&id).map_or("_", String::as_str)),
        Err(_) => text,
    }
}

/// 読み上げ。Python の `_send_tts`（本番と同じ `enqueue_message` を通す。無効・VC 未設定なら、そう伝える）。
async fn send_tts(deps: &Deps<'_>, guild: u64, channel: u64) -> Result<String, String> {
    let label = Kind::Tts.label();
    let snapshot = deps.settings.snapshot();
    let guild_settings = snapshot.guild(guild);
    let settings = tts::settings(guild_settings).map_err(|e| e.to_string())?;
    if !python_truthy(settings.get("enabled")) {
        let content = format!("{}\nTTS が無効なので読み上げません。", header(label));
        send(deps, channel, CreateMessage::new().content(content)).await?;
        return Ok("TTS が無効であることを通知しました".into());
    }
    let temp = deps.speech.temp_override(guild);
    let (vc, _) = tts::effective_vc_watch(settings, temp).map_err(|e| e.to_string())?;
    // Python の `if not vc_id`（"0" は読めて 0 になり、未設定と同じ）。
    let Some(vc) = vc.filter(|vc| *vc != 0) else {
        let content = format!("{}\n読み上げ対象の VC が未設定です。", header(label));
        send(deps, channel, CreateMessage::new().content(content)).await?;
        return Ok("VC 未設定であることを通知しました".into());
    };
    let Some((speaker, display_name)) = speaker_of(deps.cache, guild, deps.bot_id) else {
        return Ok("読み上げを実行するメンバーを取得できませんでした".into());
    };
    // 本番の `enqueue_message` と同じ文の作り方（設定が読めなければ、Python と同じく、ここで止まって何も送らない）。
    let utterance =
        tts::message_utterance(guild_settings, temp, speaker, &display_name, TTS_TEST_TEXT)
            .map_err(|e| e.to_string())?;
    if let Some(utterance) = utterance {
        deps.speech.speak(guild, utterance).await;
    }
    let content = format!(
        "{}\n<#{vc}> で読み上げをキューに入れました。",
        header(label)
    );
    send(deps, channel, CreateMessage::new().content(content)).await?;
    Ok(format!("VC {vc} への読み上げをキューに入れました"))
}

/// 読み上げの読み手（ID と表示名）。Python の `guild.me or next(iter(guild.members), None)`。
///
/// Bot 自身がキャッシュに居なければ、ID のいちばん小さいメンバー（Python はキャッシュに入った順の最初の人）。
fn speaker_of(cache: &Cache, guild: u64, bot_id: Option<u64>) -> Option<(u64, String)> {
    let guild = cache.guild(GuildId::new(guild))?;
    let me = bot_id
        .filter(|id| *id > 0)
        .and_then(|id| guild.members.get(&UserId::new(id)));
    let member = me.or_else(|| guild.members.values().min_by_key(|m| m.user.id))?;
    let name = vc_notify::display_name(
        member.nick.as_deref(),
        member.user.global_name.as_deref(),
        &member.user.name,
    );
    Some((member.user.id.get(), name.to_string()))
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use serde_json::json;

    use super::*;

    /// 種類の名前（管理画面が置く用途名 `test_<名前>` の後ろ）と、人が読む名前。並びと数も固定する。
    ///
    /// 管理画面（`sycs_admin::dev::TEST_KINDS`）は、この種類だけを置く。Bot に無い種類は「未知の通知テスト」として
    /// 捨てられる（管理画面と並びが同じことは、signals.rs のテストが管理画面のソースと突き合わせる）。
    #[test]
    fn the_kinds_are_the_seven_the_admin_panel_places() {
        let ours: Vec<(&str, &str)> = Kind::ALL
            .iter()
            .map(|kind| (kind.name(), kind.label()))
            .collect();
        assert_eq!(
            ours,
            [
                ("welcome", "ウェルカム"),
                ("goodbye", "お別れ"),
                ("vc", "VC通知"),
                ("logging", "ログ出力"),
                ("sticky", "スティッキー"),
                ("reaction_roles", "リアクションロール"),
                ("tts", "読み上げ"),
            ]
        );
        for kind in Kind::ALL {
            assert_eq!(Kind::from_name(kind.name()), Some(*kind));
        }
        assert_eq!(Kind::from_name("mystery"), None);
    }

    /// 依頼の中身の読み方が Python と同じであること（無い guild_id は 0、`int()` の読み方、null の channel_id は指定なし、
    /// 読めないものは誤り）。channel_id は、ここでは数として読まない（読むのは、サーバーが見つかってから）。
    #[test]
    fn requests_are_read_like_python() {
        let read = |text: &str| parse_request(text).map(|r| (r.guild_id, r.channel_id));
        assert_eq!(
            read(r#"{"guild_id": 5, "channel_id": null}"#),
            Ok((5, None))
        );
        assert_eq!(read(r#"{"channel_id": 7}"#), Ok((0, Some(json!(7)))));
        assert_eq!(read(r#"{"guild_id": " 12 "}"#), Ok((12, None)));
        assert_eq!(read(r#"{"guild_id": "１２"}"#), Ok((12, None)));
        assert_eq!(read(r#"{"guild_id": 7.9}"#), Ok((7, None)));
        assert_eq!(read(r#"{"guild_id": true}"#), Ok((1, None)));
        assert_eq!(
            read(r#"{"guild_id": 1, "channel_id": "abc"}"#),
            Ok((1, Some(json!("abc"))))
        );
        for broken in [
            r#"{"guild_id": null}"#,
            r#"{"guild_id": "abc"}"#,
            r#"{"guild_id": [1]}"#,
            "[1, 2]",
            "null",
            "{nope",
        ] {
            assert!(parse_request(broken).is_err(), "{broken}");
        }
    }

    /// `_as_id` と同じく、`int()` で読めて 0 より大きいものだけを ID にすること。
    #[test]
    fn ids_are_positive_python_ints() {
        for (value, want) in [
            (json!(1001), Some(1001)),
            (json!("1001"), Some(1001)),
            (json!(" 1001 "), Some(1001)),
            (json!(1001.9), Some(1001)),
            (json!(true), Some(1)),
            (json!(0), None),
            (json!(-5), None),
            (json!(false), None),
            (json!("abc"), None),
            (json!(null), None),
            (json!([1]), None),
            (json!({"id": 1}), None),
        ] {
            assert_eq!(as_id(Some(&value)), want, "{value}");
        }
        assert_eq!(as_id(None), None);
    }

    /// 本番用のチャンネルの引き方が、種類ごとに Python の `_configured_channel_id` と同じであること。
    #[test]
    fn configured_channels_follow_python() {
        let guild = json!({
            "welcome": {"channel_id": "11"},
            "goodbye": {"channel_id": 0},
            "vc_notify_channel_id": {"broken": 1},
            "log_channel_id": 14,
            "sticky_messages": {"15": {"content": "a"}, "16": {"content": "b"}},
            "reaction_roles": {"5555": {"👍": 17}},
            "tts": {"enabled": true, "vc_channel_id": 19},
        });
        let got = |kind| configured_channel_id(kind, Some(&guild));
        assert_eq!(got(Kind::Welcome), Ok(Some(11)));
        assert_eq!(got(Kind::Goodbye), Ok(None));
        assert_eq!(got(Kind::Vc), Ok(None), "読めない値は 0（未設定）");
        assert_eq!(got(Kind::Logging), Ok(Some(14)));
        assert_eq!(got(Kind::Sticky), Ok(Some(15)), "最初のチャンネル");
        assert_eq!(
            got(Kind::ReactionRoles),
            Ok(None),
            "リアクションロールの設定はメッセージごとで、チャンネルを持たない"
        );
        assert_eq!(
            got(Kind::Tts),
            Ok(None),
            "読み上げには本番用のチャンネルが無い"
        );
        // Python が探していた形（項目の channel_id）は、送り先として読まない。壊れた設定でも、送り先は「無い」だけ。
        let python_shape = json!({"reaction_roles": {"m1": {"channel_id": 17}}});
        assert_eq!(
            configured_channel_id(Kind::ReactionRoles, Some(&python_shape)),
            Ok(None)
        );
        let broken_block = json!({"reaction_roles": "壊れた"});
        assert_eq!(
            configured_channel_id(Kind::ReactionRoles, Some(&broken_block)),
            Ok(None)
        );
        // 辞書のはずのところが壊れていれば誤り（Python の `dict()` の例外）。
        let broken = json!({"welcome": "壊れた値", "sticky_messages": 5});
        assert!(configured_channel_id(Kind::Welcome, Some(&broken)).is_err());
        assert!(configured_channel_id(Kind::Sticky, Some(&broken)).is_err());
        assert_eq!(configured_channel_id(Kind::Welcome, None), Ok(None));
    }

    /// 文面の雛形: 空でない文字列はそのまま、偽の値は既定の文、それ以外（Python では `.replace` で例外）は誤り。
    #[test]
    fn message_templates_follow_python_or() {
        assert_eq!(
            message_template(Some(&json!("やあ {user}")), "既定"),
            Ok("やあ {user}".into())
        );
        for falsy in [json!(""), json!(null), json!(0), json!(false), json!([])] {
            assert_eq!(
                message_template(Some(&falsy), "既定"),
                Ok("既定".into()),
                "{falsy}"
            );
        }
        assert_eq!(message_template(None, "既定"), Ok("既定".into()));
        for truthy in [json!(42), json!(true), json!(["a"]), json!({"a": 1})] {
            assert!(message_template(Some(&truthy), "既定").is_err(), "{truthy}");
        }
    }

    /// ログレベルの読み方が Python の `get_log_settings` と `_send_logging` を重ねたものと同じこと。
    #[test]
    fn log_levels_are_read_like_python() {
        for (guild, want) in [
            (json!({}), "INFO"),
            (json!({"log_level": "debug"}), "DEBUG"),
            (json!({"log_level": null}), "NONE"),
            (json!({"log_level": ""}), "INFO"),
            (json!({"log_level": "warning"}), "WARNING"),
            (json!({"log_level": 5}), "5"),
            (json!({"log_level": true}), "TRUE"),
        ] {
            assert_eq!(log_level(Some(&guild)), want, "{guild}");
        }
        assert_eq!(log_level(None), "INFO");
    }

    /// ログ出力のテストの Embed が、Python の `build_log_embed` と同じ形であること（題・本文・色・項目・時刻。
    /// 作者なし。知らないレベルの色は light_grey。長い題は 256 文字で切る）。
    #[test]
    fn the_log_embed_has_the_python_shape() {
        let at = log_channel::jst()
            .with_ymd_and_hms(2026, 11, 30, 12, 34, 56)
            .unwrap();
        let v = serde_json::to_value(log_test_embed("DEBUG", at)).unwrap();
        assert_eq!(v["title"], "[DEBUG] ボットログ");
        assert_eq!(v["description"], "開発者パネルからのテスト送信です。");
        assert_eq!(v["color"], 0x60_7D_8B);
        assert_eq!(
            v["fields"],
            json!([
                {"name": "きっかけ", "value": "開発者パネル → 通知テスト", "inline": false},
                {"name": "ログレベル設定", "value": "DEBUG", "inline": false},
            ])
        );
        assert_eq!(v["footer"]["text"], "時刻 (JST): 2026-11-30 12:34:56");
        assert!(v.get("author").is_none_or(Value::is_null));
        for (level, colour) in [
            ("ERROR", 0xE7_4C_3C),
            ("INFO", 0x34_98_DB),
            ("NONE", LIGHT_GREY),
            ("WARNING", LIGHT_GREY),
        ] {
            let v = serde_json::to_value(log_test_embed(level, at)).unwrap();
            assert_eq!(v["color"], colour, "{level}");
        }
        let long = "X".repeat(300);
        let v = serde_json::to_value(log_test_embed(&long, at)).unwrap();
        let title = v["title"].as_str().unwrap();
        assert_eq!(title.chars().count(), 256);
        assert!(title.starts_with("[XXX"));
        assert_eq!(v["fields"][1]["value"], long);
    }

    /// 文字で渡された絵文字の両端の `<`・`>` を落とすこと（discord.py の `convert_emoji_reaction`）。
    #[test]
    fn reactions_strip_angle_brackets_like_discord_py() {
        assert_eq!(reaction_text("👍"), "👍");
        assert_eq!(reaction_text("<:blob:123>"), ":blob:123");
        assert_eq!(reaction_text("<a:blob:123>"), "a:blob:123");
        assert_eq!(reaction_text("<<x>>"), "x");
        assert_eq!(reaction_text("a<b>c"), "a<b>c");
    }

    fn pair(message: &str, emoji: &str, role: Option<u64>) -> RolePair {
        RolePair {
            message: message.into(),
            emoji: emoji.into(),
            role,
        }
    }

    /// リアクションロールの設定を、本番と同じ形（メッセージ ID → {絵文字 → ロール}）で、設定の順に読むこと。
    ///
    /// Python は項目を `{"channel_id", "emoji", "role_id"}` の形だと思って読んでいて、実際の設定では絵文字もロールも
    /// 取れなかった。辞書でない項目・空の項目は、本番でも無いのと同じ。ロールは、サーバーに在るものだけ。
    #[test]
    fn role_pairs_read_the_real_shape() {
        let settings = json!({
            "5555": {"👍": 2001, " <:blob:123> ": "2001", "✅": 9999, "": 2001, "❌": "abc"},
            "5556": "壊れた",
            "5557": {},
            "5558": {"🎉": 2001},
        });
        let roles = HashSet::from([2001]);
        assert_eq!(
            role_pairs(settings.as_object().unwrap(), &roles),
            vec![
                pair("5555", "👍", Some(2001)),
                pair("5555", "<:blob:123>", Some(2001)),
                pair("5555", "✅", None),
                pair("5555", "", Some(2001)),
                pair("5555", "❌", None),
                pair("5558", "🎉", Some(2001)),
            ]
        );
        // Python が思っていた形は、鍵がそのまま「絵文字」として読まれる（ロールは 1 つも見つからない）。
        let python_shape = json!({"a": {"channel_id": 1001, "emoji": "👍", "role_id": 2001}});
        let read = role_pairs(python_shape.as_object().unwrap(), &roles);
        assert_eq!(
            read,
            vec![
                pair("a", "channel_id", None),
                pair("a", "emoji", None),
                pair("a", "role_id", Some(2001)),
            ]
        );
    }

    /// 表示する行は、メッセージごとにまとめること。絵文字の無い組・ロールの無い組も、そう書いて出すこと。
    #[test]
    fn overview_lines_group_by_message() {
        let pairs = [
            pair("5555", "👍", Some(2001)),
            pair("5555", "", None),
            pair("5556", "✅", Some(2002)),
            pair("5555", "🎉", None),
        ];
        assert_eq!(
            overview_lines(&pairs),
            [
                "**メッセージ 5555**",
                "👍 → <@&2001>",
                "(絵文字なし) → (ロールが見つかりません)",
                "**メッセージ 5556**",
                "✅ → <@&2002>",
                "**メッセージ 5555**",
                "🎉 → (ロールが見つかりません)",
            ]
        );
        assert!(overview_lines(&[]).is_empty());
    }

    /// 上限（20 組）を超えた分は表示せず、最後の行で数だけ伝えること。ちょうど 20 組なら、その行は出ないこと。
    #[test]
    fn overview_lines_stop_at_the_limit() {
        let many: Vec<RolePair> = (1..=23)
            .map(|n| pair("5555", &format!("e{n:02}"), None))
            .collect();
        let lines = overview_lines(&many);
        assert_eq!(lines.len(), 1 + 20 + 1);
        assert_eq!(lines[20], "e20 → (ロールが見つかりません)");
        assert_eq!(lines[21], "ほか 3 件（表示は 20 件まで）");
        let exact = overview_lines(&many[..20]);
        assert_eq!(exact.len(), 1 + 20);
        assert_eq!(exact[20], "e20 → (ロールが見つかりません)");
    }

    /// 付ける絵文字は、表示する組のものだけ。空のものと、同じ絵文字の別の書き方の 2 つ目からは付けないこと。
    #[test]
    fn emojis_to_add_skip_empty_and_repeated_ones() {
        let pairs = [
            pair("1", "👍", None),
            pair("1", "", None),
            pair("1", "<:blob:123>", None),
            pair("2", "blob:123", None),
            pair("2", "123", None),
            pair("2", "👍", None),
            pair("2", "✅", None),
        ];
        assert_eq!(emojis_to_add(&pairs), ["👍", "<:blob:123>", "✅"]);
        let many: Vec<RolePair> = (1..=23)
            .map(|n| pair("1", &format!("e{n:02}"), None))
            .collect();
        let added = emojis_to_add(&many);
        assert_eq!(added.len(), 20);
        assert_eq!(added[19], "e20");
    }

    /// リアクションとして付ける書き方。ID だけで書いたカスタム絵文字は `名前:ID` にすること（そのまま送ると、Discord は
    /// Unicode の絵文字として読んで断る）。サーバーに無い絵文字は、名前を `_` にすること。
    #[test]
    fn reactions_name_custom_emoji_written_as_bare_ids() {
        let names = HashMap::from([(123, "blob".to_string())]);
        assert_eq!(reaction_for("123", &names), "blob:123");
        assert_eq!(reaction_for("456", &names), "_:456");
        assert_eq!(reaction_for("<:blob:123>", &names), ":blob:123");
        assert_eq!(reaction_for("blob:123", &names), "blob:123");
        assert_eq!(reaction_for("👍", &names), "👍");
        assert_eq!(reaction_for("", &names), "");
        // u64 に収まらない数字の並びは、絵文字の ID ではない。そのまま送る（Discord が断る）。
        assert_eq!(
            reaction_for("99999999999999999999999", &names),
            "99999999999999999999999"
        );
    }

    /// 設定に書かれた文字を並べるメッセージは、誰にも通知を飛ばさず、Discord の上限（2000 文字）で切ること。
    #[test]
    fn quiet_messages_mention_nobody_and_fit_the_limit() {
        let content = format!("<@&2001> @everyone {}", "あ".repeat(2500));
        let v = serde_json::to_value(quiet_message(&content)).unwrap();
        let sent = v["content"].as_str().unwrap();
        assert_eq!(sent.chars().count(), 2000);
        assert!(sent.starts_with("<@&2001> @everyone あ"));
        assert_eq!(
            v["allowed_mentions"],
            json!({"parse": [], "users": [], "roles": []})
        );
    }
}
