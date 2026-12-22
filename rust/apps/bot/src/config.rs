//! Bot の設定。すべて環境変数から読む（読み方は `sycs_core::env`、Python の envutil と同じ規則）。
//!
//! 変数の名前は Python の Bot と同じにしてある。切り替えるときに compose の環境変数を
//! そのまま渡せるようにするため。

use std::path::PathBuf;
use std::time::Duration;

use serenity::all::GatewayIntents;
use sycs_core::env::Env;

use crate::commands::overview::DEFAULT_ADMIN_SITE_URL;
use crate::groq::GroqConfig;
use crate::message_security::DEFAULT_SCAN_CONCURRENCY;
use crate::metal::MetalConfig;
use crate::news::NewsConfig;
use crate::security::SecurityConfig;
use crate::user_state::UserStateConfig;
use crate::user_state_sync::SyncConfig as UserStateSyncConfig;
use crate::virustotal::VtConfig;
use crate::workers_ai::WorkersAiConfig;

/// Bot を動かすのに要る設定。
#[derive(Debug, Clone)]
pub struct BotConfig {
    /// Discord のトークン。
    pub token: String,
    /// ログのファイル名とメトリクスのアプリ名（`bot` なら `bot.log` と `sycs_up{app="bot"}`）。
    ///
    /// 既定は Python の Bot と同じ `bot`。切り替えたときに、管理画面のログの画面と
    /// Netdata の系列がそのまま続くようにするため。手元で育てている間は `bot-rs` にして、
    /// 本番の Python の Bot と混ざらないようにする。
    pub process_name: String,
    /// Valkey（メトリクスの送り先）。未設定なら送らない。
    pub valkey_url: Option<String>,
    /// メトリクスを送る間隔。
    pub metrics_interval: Duration,
    /// ステータス欄（Ping・CPU・MEM）を書き換える間隔（`BOT_STATUS_INTERVAL_SECONDS`、既定 20 秒・下限 5 秒）。
    ///
    /// Python の Bot と同じ変数。Discord のステータスの書き換えは 20 秒あたり 5 回までなので、下限を下げないこと。
    pub status_interval: Duration,
    /// 設定の版番号を確かめる間隔（LISTEN を取りこぼしたときの保険）。
    pub settings_poll_interval: Duration,
    /// 起動時に設定を読めるまで待つ時間。過ぎたら止まる（空の設定では動かない）。
    pub settings_load_timeout: Duration,
    /// 設定を書くときに、他のプロセスの書き込みが終わるのを待つ上限。過ぎたら書かずに諦める。
    pub settings_write_timeout: Duration,
    /// 管理画面から Bot への依頼を取り出すか。
    ///
    /// **本番の Python の Bot と並べて動かすときは偽にすること。** 取り出すと表から消える
    /// ので、Rust 側が取った依頼は Python 側に届かない。
    pub dev_signals_enabled: bool,
    /// このサーバーのイベントだけを扱う（`BOT_ONLY_GUILD_ID`）。未設定なら全部。
    ///
    /// **本番の Bot のトークンで手元から確かめるときの柵。** 本番の Bot は複数のサーバーに
    /// 入っているので、絞らないと、確かめている間に他のサーバーの出入りへ反応して、本番の
    /// 利用者がいるチャンネルへ書いてしまう。本番では設定しない。
    pub only_guild_id: Option<u64>,
    /// 常駐の仕事（スティッキーの巡回・ニュース・地震の電文の受け取り・利用者の状態の同期と定期の修復）を
    /// このプロセスが持つか（`BOT_BACKGROUND_WORKER`、既定は真）。
    ///
    /// Python の Bot と同じ変数。常駐の仕事は Discord につないでから始めるので、担当を決める
    /// （[`BotConfig::elects_leader`]）なら、動かすのはゲートウェイにつないだ 1 つ（担当）だけ。Bot を複数並べても
    /// 全部を真のままにする（偽にしたプロセスが担当になると、どこでも常駐の仕事が動かない）。担当を決めずに
    /// 並べるときは、1 つだけ真にする（全部が受け取ると、同じ地震を台数ぶん通知する）。
    pub background_worker: bool,
    /// Bot を何台動かしても、Discord のゲートウェイにつなぐのを 1 つにするか（`BOT_LEADER_ELECTION`、既定は真）。
    ///
    /// 真なら、つなぐ前に `sycs_runtime` で担当を決める（[`crate::gateway_leader`]）。`BOT_ONLY_GUILD_ID` を
    /// 付けたプロセスは、これに関係なく加わらない（[`BotConfig::elects_leader`]）。
    pub leader_election: bool,
    /// 前の担当が「下りた」と書かずに居なくなったとき、つなぐまで空ける時間（`BOT_LEADER_GRACE_SECONDS`、既定 45 秒・
    /// 下限 30・上限 600）。担当は、これより 10 秒短い間 DB で確かめられなければ、Discord から抜けて止まる。
    pub leader_grace: Duration,
    /// 利用者の状態の記録（履歴を残す日数・掃除の間隔）。
    pub user_state: UserStateConfig,
    /// 利用者の状態の同期・定期の修復・Bot が抜けたサーバーの設定の掃除（`USER_STATE_SYNC_ON_READY` など）。
    ///
    /// Python と同じく、`BOT_BACKGROUND_WORKER` が真のプロセスだけが動かし、その中でそれぞれの旗で決める
    /// （[`crate::user_state_sync::tasks_to_start`]）。**本番の Python の Bot と並べて動かすときは、
    /// `BOT_BACKGROUND_WORKER` を偽にするか、`USER_STATE_SYNC_ON_READY` と `USER_STATE_AUTO_REPAIR_ENABLED` を
    /// 偽にすること**（同じ表へ両方が同期を書き、起動のたびに同期の履歴が二重に積まれる）。
    pub user_state_sync: UserStateSyncConfig,
    /// スラッシュコマンドに応えるか（`BOT_COMMANDS_ENABLED`、既定は応える）。
    ///
    /// **本番の Python の Bot と並べて動かすときは偽にすること。** 同じトークンで 2 つつなぐと、打たれた
    /// コマンドは両方に届く。両方が応えると片方の応答が失敗し、設定を書くコマンドは二重に書く。
    pub commands_enabled: bool,
    /// 起動時にスラッシュコマンドの定義を Discord に登録し直すか（`BOT_SYNC_COMMANDS`、既定はしない）。
    ///
    /// 登録は全体の置き換え。Python の Bot は起動のたびに行っている。Rust の Bot は、切り替え（B11）で
    /// 既定を「する」に変える。それまでは、確かめたいときだけ明示して使う。
    pub sync_commands: bool,
    /// 管理画面の場所（`ADMIN_SITE_URL`。`/bot settings`・`/bot help` のリンクのボタン）。
    pub admin_site_url: String,
    /// VirusTotal（鍵・待ち時間・上限）。
    pub vt: VtConfig,
    /// VirusTotal を同時に走らせる数（`VT_SCAN_CONCURRENCY`、既定 4・下限 1）。
    pub vt_scan_concurrency: usize,
    /// Groq（鍵・同時に送る数・間隔・再試行）。
    pub groq: GroqConfig,
    /// ニュース（要約のモデル）。
    pub news: NewsConfig,
    /// 投稿の判定を覚えておく秒数（`MODERATION_CACHE_TTL_SECONDS`、既定 300・下限 10）。
    pub moderation_cache_ttl: f64,
    /// 投稿の判定に使うモデル（`MODERATION_MODEL`、既定 `openai/gpt-oss-20b`）。
    pub moderation_model: String,
    /// 上限に当たったときに判定を尋ね直すモデル（`MODERATION_FALLBACK_MODEL`、既定 `qwen/qwen3.8-27b`）。
    pub moderation_fallback_model: String,
    /// Groq の先に尋ねる Workers AI（`WORKERS_AI_API_TOKEN`・`WORKERS_AI_ACCOUNT_ID`。無ければ使わない）。
    pub workers_ai: Option<WorkersAiConfig>,
    /// Workers AI で投稿の判定に使うモデル（`MODERATION_WORKERS_AI_MODEL`、既定 `@cf/cloudflare/clef-2`）。
    pub moderation_workers_ai_model: String,
    /// Workers AI で AI の会話に使うモデル（`CHAT_WORKERS_AI_MODEL`、既定 `@cf/openai/gpt-oss-120b`）。
    pub chat_workers_ai_model: String,
    /// AI の会話に使うモデル（`CHAT_MODEL`、既定 `openai/gpt-oss-120b`）。
    pub chat_model: String,
    /// メッセージと VC の検査の秒・回数・日数（タイムアウトの長さ・スパムと VC の荒らしの数え方・新しい
    /// アカウントの日数。`SECURITY_TIMEOUT_DANGER_SECONDS` など。Python と同じ名前・既定・下限）。
    pub security: SecurityConfig,
    /// 貴金属の値段の API（鍵・覚えておく秒数・場所）。
    pub metal: MetalConfig,
    /// 貴金属トラッカーの場所（`METALS_SITE_URL`。/metal のリンクのボタン。末尾の `/` は 1 つにそろえる）。
    pub metals_site_url: String,
    /// 合成の API（Style-Bert-VITS2）の場所（`TTS_BASE_URL`。既定 `http://localhost:5000`。末尾の `/` は落とす）。
    /// 本番は tts-01（ConfigMap で入れる）。
    pub tts_base_url: String,
    /// 合成の API の使い方（`TTS_DEFAULT_VOICE`・`TTS_VOICES`・`TTS_MAX_CHARS`）。
    pub tts: crate::tts::TtsOptions,
    /// DJAudio（配信のリンクの頭・置き場・既定の値・同時に落とす数・待つ長さ・yt-dlp と ffmpeg）。
    pub djaudio: crate::djaudio::Config,
}

impl BotConfig {
    /// 環境変数から読む。トークンが無ければ `Err`（それ以外は既定値で埋める）。
    pub fn from_env(env: &Env) -> Result<Self, String> {
        let token = env
            .raw("DISCORD_BOT_TOKEN")
            .ok_or_else(|| "DISCORD_BOT_TOKEN が設定されていません".to_string())?;
        let (_, process_name) = log_target(env);
        Ok(Self {
            token,
            process_name,
            valkey_url: env.raw("VALKEY_URL"),
            metrics_interval: seconds(env.float(
                "METRICS_REPORT_INTERVAL_SECONDS",
                30.0,
                Some(1.0),
                None,
            )),
            status_interval: crate::status::interval_from_env(env),
            settings_poll_interval: seconds(env.float(
                "SETTINGS_PG_POLL_SECONDS",
                30.0,
                Some(1.0),
                None,
            )),
            settings_load_timeout: seconds(env.float(
                "SETTINGS_LOAD_TIMEOUT_SECONDS",
                30.0,
                Some(1.0),
                None,
            )),
            // 名前と既定（10 秒）・下限（0.2 秒）は Python（settings_store）と同じ。
            settings_write_timeout: seconds(env.float(
                "SETTINGS_LOCK_TIMEOUT_SECONDS",
                10.0,
                Some(0.2),
                None,
            )),
            dev_signals_enabled: env.boolean("BOT_DEV_SIGNALS_ENABLED", true),
            only_guild_id: u64::try_from(env.int("BOT_ONLY_GUILD_ID", 0, Some(0), None))
                .ok()
                .filter(|id| *id > 0),
            background_worker: env.boolean("BOT_BACKGROUND_WORKER", true),
            leader_election: env.boolean("BOT_LEADER_ELECTION", true),
            leader_grace: seconds(env.float(
                "BOT_LEADER_GRACE_SECONDS",
                crate::gateway_leader::DEFAULT_GRACE_SECONDS,
                Some(crate::gateway_leader::MIN_GRACE_SECONDS),
                Some(crate::gateway_leader::MAX_GRACE_SECONDS),
            )),
            user_state: UserStateConfig::from_env(env),
            user_state_sync: UserStateSyncConfig::from_env(env),
            commands_enabled: env.boolean("BOT_COMMANDS_ENABLED", true),
            sync_commands: env.boolean("BOT_SYNC_COMMANDS", false),
            admin_site_url: env.string("ADMIN_SITE_URL", DEFAULT_ADMIN_SITE_URL),
            vt: VtConfig::from_env(env),
            vt_scan_concurrency: usize::try_from(env.int(
                "VT_SCAN_CONCURRENCY",
                DEFAULT_SCAN_CONCURRENCY as i64,
                Some(1),
                None,
            ))
            .unwrap_or(1),
            groq: GroqConfig::from_env(env),
            news: NewsConfig::from_env(env),
            moderation_cache_ttl: env.int("MODERATION_CACHE_TTL_SECONDS", 300, Some(10), None)
                as f64,
            moderation_model: env.string(crate::moderation::MODEL_ENV, crate::moderation::MODEL),
            moderation_fallback_model: env.string(
                crate::moderation::FALLBACK_MODEL_ENV,
                crate::moderation::FALLBACK_MODEL,
            ),
            workers_ai: WorkersAiConfig::from_env(env),
            moderation_workers_ai_model: env.string(
                crate::moderation::WORKERS_AI_MODEL_ENV,
                crate::workers_ai::DECISION_MODEL,
            ),
            chat_workers_ai_model: env.string(
                crate::chat::WORKERS_AI_MODEL_ENV,
                crate::workers_ai::TEXT_MODEL,
            ),
            chat_model: env.string(crate::chat::MODEL_ENV, crate::chat::MODEL),
            security: SecurityConfig::from_env(env),
            metal: MetalConfig::from_env(env),
            metals_site_url: crate::commands::metal::normalize_site_url(
                env.raw("METALS_SITE_URL").as_deref(),
            ),
            tts_base_url: env
                .raw("TTS_BASE_URL")
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| crate::tts::DEFAULT_BASE_URL.to_string())
                .trim_end_matches('/')
                .to_string(),
            tts: crate::tts::TtsOptions::from_env(env),
            djaudio: crate::djaudio::Config::from_env(env),
        })
    }

    /// このサーバーのイベントを扱うか。
    pub fn handles(&self, guild_id: u64) -> bool {
        self.only_guild_id.is_none_or(|only| only == guild_id)
    }

    /// このプロセスが、Bot のステータス欄（Ping・CPU・MEM）を書き換えるか。
    ///
    /// `BOT_ONLY_GUILD_ID`（1 つのサーバーだけを扱う、確かめ用の柵）のときは書き換えない。ステータス欄はサーバーごと
    /// ではなく Bot 全体のものなので、確かめ用のプロセスが書き換えると、本番の Bot が入っている全部のサーバーで、
    /// 欄に確かめ用の機械の CPU・MEM が出る（本番の Bot と交互に書き換え合う）。Python には無い柵。
    pub fn writes_status(&self) -> bool {
        self.only_guild_id.is_none()
    }

    /// つなぐ前に、ゲートウェイにつなぐ担当を決めるか（[`crate::gateway_leader`]）。
    ///
    /// `BOT_ONLY_GUILD_ID`（本番の Bot のトークンで手元から確かめる柵）のときは、`BOT_LEADER_ELECTION` に関係なく
    /// 加わらない。手元の確かめが本番と同じ受け渡しの DB につながっていると、担当を取り違える（本番の Bot が担当を
    /// 取れずに待つ・手元の確かめが本番の Bot の代わりに担当になる）。
    pub fn elects_leader(&self) -> bool {
        self.leader_election && self.only_guild_id.is_none()
    }
}

/// ログの置き場とプロセスの名前。トークンが無くても決まる（無いことをログに残してから止まるため）。
pub fn log_target(env: &Env) -> (PathBuf, String) {
    let settings_dir = env.path("SETTINGS_DIR", "/app/data");
    (
        settings_dir.join("logs"),
        env.string("BOT_PROCESS_NAME", "bot"),
    )
}

fn seconds(value: f64) -> Duration {
    Duration::from_secs_f64(value)
}

/// Discord へ申し出る intent。Python の Bot（bot_setup.create_bot）と同じ組み合わせ。
///
/// discord.py の `Intents.default()` は特権の要らないもの全部。そこへ message_content
/// （チャットの応答・スパムの検査）と members（入退室のログ）を足している。intent は
/// Discord の開発者ポータル側でも有効にしておく必要があり、片方だけだと該当のイベントが
/// 黙って届かない（例外は出ない）。
pub fn intents() -> GatewayIntents {
    GatewayIntents::non_privileged()
        | GatewayIntents::GUILD_MEMBERS
        | GatewayIntents::MESSAGE_CONTENT
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Env {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Env::from_fn(move |key| map.get(key).cloned())
    }

    /// トークンが無ければ起動しないこと（空文字も無いのと同じ）。
    #[test]
    fn a_missing_or_empty_token_is_an_error() {
        assert!(BotConfig::from_env(&env(&[])).is_err());
        assert!(BotConfig::from_env(&env(&[("DISCORD_BOT_TOKEN", "  ")])).is_err());
    }

    /// 既定値が Python の Bot と同じであること。
    ///
    /// 名前が違うと、切り替えた瞬間に管理画面のログの画面と Netdata の系列が途切れる。
    #[test]
    fn the_defaults_match_the_python_bot() {
        let c = BotConfig::from_env(&env(&[("DISCORD_BOT_TOKEN", "t")])).unwrap();
        assert_eq!(c.process_name, "bot");
        assert_eq!(log_target(&env(&[])).0, PathBuf::from("/app/data/logs"));
        assert_eq!(c.metrics_interval, Duration::from_secs(30));
        assert_eq!(c.status_interval, Duration::from_secs(20));
        assert_eq!(c.settings_write_timeout, Duration::from_secs(10));
        assert!(c.dev_signals_enabled);
        assert!(c.background_worker);
        assert_eq!(c.only_guild_id, None);
        assert_eq!(c.user_state, UserStateConfig::default());
        assert_eq!(c.user_state_sync, UserStateSyncConfig::default());
        assert!(c.handles(1) && c.handles(2));
        assert!(c.commands_enabled, "切り替えたら既定でコマンドに応える");
        assert!(
            !c.sync_commands,
            "切り替え（B11）までは、明示しない限り登録し直さない"
        );
        assert_eq!(
            c.admin_site_url,
            "https://vol.kawasaki-n3t.f5.si/admin/login"
        );
        let moved = BotConfig::from_env(&env(&[
            ("DISCORD_BOT_TOKEN", "t"),
            ("ADMIN_SITE_URL", "https://admin.example/login"),
        ]))
        .unwrap();
        assert_eq!(moved.admin_site_url, "https://admin.example/login");
        assert_eq!(c.vt_scan_concurrency, 4);
        assert_eq!(c.moderation_cache_ttl, 300.0);
        assert_eq!(
            (c.moderation_model.as_str(), c.chat_model.as_str()),
            ("openai/gpt-oss-20b", "openai/gpt-oss-120b")
        );
        assert_eq!(c.moderation_fallback_model, "qwen/qwen3.8-27b");
        assert_eq!(c.moderation_workers_ai_model, "@cf/cloudflare/clef-2");
        assert_eq!(c.chat_workers_ai_model, "@cf/openai/gpt-oss-120b");
        let models = BotConfig::from_env(&env(&[
            ("DISCORD_BOT_TOKEN", "t"),
            ("MODERATION_MODEL", "m/a"),
            ("MODERATION_FALLBACK_MODEL", "m/c"),
            ("CHAT_MODEL", " m/b "),
            ("MODERATION_WORKERS_AI_MODEL", "@cf/a"),
            ("CHAT_WORKERS_AI_MODEL", "@cf/b"),
        ]))
        .unwrap();
        assert_eq!(
            (models.moderation_model.as_str(), models.chat_model.as_str()),
            ("m/a", "m/b")
        );
        assert_eq!(models.moderation_fallback_model, "m/c");
        assert_eq!(models.moderation_workers_ai_model, "@cf/a");
        assert_eq!(models.chat_workers_ai_model, "@cf/b");
        assert_eq!(c.security, crate::security::SecurityConfig::default());
        assert_eq!(c.vt.api_key, None);
        assert_eq!(c.groq.api_key, None);
        assert!(c.workers_ai.is_none(), "トークンが無ければ Groq だけ");
        assert_eq!(c.metal.api_key, None);
        assert_eq!(c.metal.cache_ttl_seconds, 1800.0);
        assert_eq!(c.metals_site_url, "https://metals.kawasaki-n3t.f5.si/");
        // 合成の API は Style-Bert-VITS2（server_fastapi.py の既定の口 5000）。2026-12-21 に Mac の API（8080）から移した。
        assert_eq!(c.tts_base_url, "http://localhost:5000");
        assert_eq!(c.tts, crate::tts::TtsOptions::default());
        let tts = BotConfig::from_env(&env(&[
            ("DISCORD_BOT_TOKEN", "t"),
            ("TTS_BASE_URL", "http://tts.example:9000//"),
        ]))
        .unwrap();
        assert_eq!(tts.tts_base_url, "http://tts.example:9000");
        let short = BotConfig::from_env(&env(&[
            ("DISCORD_BOT_TOKEN", "t"),
            ("SETTINGS_LOCK_TIMEOUT_SECONDS", "0.01"),
        ]))
        .unwrap();
        assert_eq!(short.settings_write_timeout, Duration::from_millis(200));
        let low = BotConfig::from_env(&env(&[
            ("DISCORD_BOT_TOKEN", "t"),
            ("VT_SCAN_CONCURRENCY", "0"),
            ("MODERATION_CACHE_TTL_SECONDS", "1"),
        ]))
        .unwrap();
        assert_eq!(
            (low.vt_scan_concurrency, low.moderation_cache_ttl),
            (1, 10.0)
        );
    }

    /// BOT_ONLY_GUILD_ID を設定したら、そのサーバーのイベントだけを扱うこと。
    #[test]
    fn only_guild_limits_the_handled_guilds() {
        let c = BotConfig::from_env(&env(&[
            ("DISCORD_BOT_TOKEN", "t"),
            ("BOT_ONLY_GUILD_ID", "1399617700363370556"),
        ]))
        .unwrap();
        assert!(c.handles(1_399_617_700_363_370_556));
        assert!(!c.handles(701_798_768_294_756_383));
        // 0 と読めない値は「絞らない」。
        for v in ["0", "abc"] {
            let c = BotConfig::from_env(&env(&[
                ("DISCORD_BOT_TOKEN", "t"),
                ("BOT_ONLY_GUILD_ID", v),
            ]))
            .unwrap();
            assert_eq!(c.only_guild_id, None, "{v}");
        }
    }

    /// BOT_ONLY_GUILD_ID を設定したプロセスは、ステータス欄を書き換えないこと（欄は Bot 全体のものなので、
    /// 1 つのサーバーに絞った確かめが、ほかのサーバーから見える欄を書き換えてしまう）。設定しなければ書き換える。
    #[test]
    fn only_guild_keeps_the_status_untouched() {
        let production = BotConfig::from_env(&env(&[("DISCORD_BOT_TOKEN", "t")])).unwrap();
        assert!(production.writes_status());
        let checking = BotConfig::from_env(&env(&[
            ("DISCORD_BOT_TOKEN", "t"),
            ("BOT_ONLY_GUILD_ID", "1399617700363370556"),
        ]))
        .unwrap();
        assert!(!checking.writes_status());
    }

    /// 既定では担当を決めてからつなぐ（待つのは 45 秒）。BOT_LEADER_ELECTION=false で切れ、BOT_ONLY_GUILD_ID を
    /// 付けた手元の確かめは、BOT_LEADER_ELECTION に関係なく加わらない（本番の Bot と担当を取り違えない）。
    #[test]
    fn leader_election_is_on_by_default_but_never_for_a_local_check() {
        let production = BotConfig::from_env(&env(&[("DISCORD_BOT_TOKEN", "t")])).unwrap();
        assert!(production.leader_election && production.elects_leader());
        assert_eq!(production.leader_grace, Duration::from_secs(45));
        let off = BotConfig::from_env(&env(&[
            ("DISCORD_BOT_TOKEN", "t"),
            ("BOT_LEADER_ELECTION", "false"),
        ]))
        .unwrap();
        assert!(!off.elects_leader());
        let checking = BotConfig::from_env(&env(&[
            ("DISCORD_BOT_TOKEN", "t"),
            ("BOT_ONLY_GUILD_ID", "1399617700363370556"),
            ("BOT_LEADER_ELECTION", "true"),
        ]))
        .unwrap();
        assert!(!checking.elects_leader());
        // 待つ長さは 30〜600 秒に収める（短すぎると、担当が抜け終わる前に次がつなぐ）。
        for (raw, expected) in [("5", 30), ("60", 60), ("99999", 600)] {
            let c = BotConfig::from_env(&env(&[
                ("DISCORD_BOT_TOKEN", "t"),
                ("BOT_LEADER_GRACE_SECONDS", raw),
            ]))
            .unwrap();
            assert_eq!(c.leader_grace, Duration::from_secs(expected), "{raw}");
        }
    }

    /// 特権の intent は members と message_content だけで、presences は申し出ないこと。
    ///
    /// presences は使っていない。申し出ると、Discord の審査（100 サーバーを超えたとき）で
    /// 理由を説明しなければならない。
    #[test]
    fn only_members_and_message_content_are_privileged() {
        let i = intents();
        assert!(i.contains(GatewayIntents::GUILD_MEMBERS));
        assert!(i.contains(GatewayIntents::MESSAGE_CONTENT));
        assert!(!i.contains(GatewayIntents::GUILD_PRESENCES));
        assert!(i.contains(GatewayIntents::GUILD_VOICE_STATES));
        assert!(i.contains(GatewayIntents::GUILD_MODERATION));
        assert!(i.contains(GatewayIntents::GUILD_MESSAGE_REACTIONS));
    }
}
