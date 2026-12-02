//! プッシュ通知の受け口（W3-7）。Python の `webapp/vapid_service.py`・`webapp/push_service.py` の鍵のところと、
//! `webapp/app.py` の `/api/push/public-key`・`/api/push/subscribe`・`/api/push/unsubscribe`。計画の 6.1・6.2。
//!
//! - [`vapid`] VAPID の鍵（読み・作り・subject）と、署名に使う鍵の型 [`vapid::VapidKeys`]（W3-8 が使う）
//! - [`vapid_table`] VAPID の鍵を `metal_prices` の表に置く決め方（本番はこちら。表が空なら鍵のファイルを取り込む）
//! - [`settings`] `PUSH_*` の環境変数
//! - [`api`] 3 本の経路
//! - [`body`] 本文（JSON）の読み方と pydantic のモデルの検証（[`pyjson`] は Python の `json.loads` の写し）
//! - [`endpoint`] 送り先の確かめ（sycs-core の `url_safety` と、名前の引き方の口 [`endpoint::Resolver`]）
//! - [`store`] 購読の表の口（本物は [`store_pg`]。値段の置き場と同じ接続の束）
//! - [`pybase64`] Python の base64（鍵の書き方と、py_vapid の読み方）
//!
//! 送る側（RFC 8291 の暗号・RFC 8292 の署名・日次の配信）は W3-8。
//!
//! VAPID の設定は起動のときに 1 回読む（Python も lifespan の `refresh_vapid_config()` で 1 回読んで覚える）。鍵の
//! ファイルが読めなければ起動を止める（Python も起動しない）。鍵の表に届かなければ、鍵のファイルで動くか、通知を無効の
//! まま起動する（新しい鍵は作らない。[`vapid_table`]）。

pub mod api;
pub mod body;
pub mod endpoint;
pub mod pybase64;
pub mod pyjson;
pub mod settings;
pub mod store;
pub mod store_pg;
pub mod vapid;
pub mod vapid_table;

use std::sync::Arc;

use sqlx::PgPool;
use tracing::{error, info, warn};

pub use settings::PushSettings;

use endpoint::{Resolver, SystemResolver};
use store::{PushStore, Unconfigured};
use store_pg::PgPushStore;
use vapid::{DEFAULT_VAPID_SUBJECT, VapidConfig, VapidError, random_secret_key};
use vapid_table::{KeyOrigin, Retry, load_shared_vapid_config};

/// プッシュ通知の API が使うもの一式（設定・VAPID の鍵・購読の表・名前の引き方）。
pub struct Push {
    settings: PushSettings,
    vapid: VapidConfig,
    store: Arc<dyn PushStore>,
    resolver: Arc<dyn Resolver>,
}

impl std::fmt::Debug for Push {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Push")
            .field("settings", &self.settings)
            .field("vapid", &self.vapid)
            .finish_non_exhaustive()
    }
}

impl Push {
    /// 作る。
    pub fn new(
        settings: PushSettings,
        vapid: VapidConfig,
        store: Arc<dyn PushStore>,
        resolver: Arc<dyn Resolver>,
    ) -> Self {
        Self {
            settings,
            vapid,
            store,
            resolver,
        }
    }

    /// まだ何もつながっていないもの（鍵が無く無効・購読の表はつながっていない。`--self-check` と、Push を差さない
    /// テストの既定）。
    pub fn unconfigured() -> Self {
        Self::new(
            PushSettings::default(),
            VapidConfig::disabled(DEFAULT_VAPID_SUBJECT),
            Arc::new(Unconfigured),
            Arc::new(SystemResolver),
        )
    }

    /// このプロセスの環境変数から（鍵は `metal_prices` の表。表が空ならファイルを取り込み、どちらも無ければ OS の乱数で
    /// 作る。購読の表と鍵の表は、値段の置き場と同じ束）。
    pub async fn from_process(pool: PgPool) -> Result<Self, VapidError> {
        let lookup = |key: &str| std::env::var(key).ok();
        let shared =
            load_shared_vapid_config(&lookup, &pool, Retry::STARTUP, random_secret_key).await?;
        let origin = shared.origin;
        let vapid = shared.config;
        match &vapid.public_key {
            Some(public_key) if vapid.is_enabled() => {
                info!(
                    "Push 通知は有効です（公開鍵 {public_key}、subject {}、鍵の出どころ {origin:?}）",
                    vapid.subject
                );
                // Python は送るときに初めて秘密鍵を読む。読めない鍵に起動のときに気づけるよう、ここで 1 回読む
                // （ログだけ。振る舞いは変えない）。
                if let Err(error) = vapid.signing_keys() {
                    error!("VAPID の秘密鍵を読めません（通知を送るときに失敗します）: {error}");
                }
            }
            _ if origin == KeyOrigin::Unavailable => warn!(
                "Push 通知は無効です（VAPID の鍵の表に届かず、鍵のファイルもありません。Postgres に届くようになったら Web を起こし直してください）"
            ),
            _ => info!(
                "Push 通知は無効です（VAPID の鍵がありません。VAPID_AUTO_GENERATE が偽で、環境変数の鍵もそろっていない）"
            ),
        }
        Ok(Self::new(
            PushSettings::from_lookup(lookup),
            vapid,
            Arc::new(PgPushStore::new(pool)),
            Arc::new(SystemResolver),
        ))
    }

    /// 設定。
    pub fn settings(&self) -> &PushSettings {
        &self.settings
    }

    /// VAPID の設定（W3-8 は [`VapidConfig::signing_keys`] で署名の鍵を得る）。
    pub fn vapid(&self) -> &VapidConfig {
        &self.vapid
    }

    /// 購読の表。
    pub fn store(&self) -> &dyn PushStore {
        self.store.as_ref()
    }

    /// 名前の引き方。
    pub fn resolver(&self) -> &dyn Resolver {
        self.resolver.as_ref()
    }
}
