//! 概要に出す Bot のサーバーの一覧の使い回し（Rust で足した。Python は毎回 Discord に尋ねる）。
//!
//! Discord は、この一覧を短い間に続けて尋ねると 429 で断る。一覧が無いとサーバーを選べず、パネルのほとんどが使えない。
//!
//! - 取れた一覧は [`GUILDS_TTL`] 秒使い回す（そのあいだは Discord に尋ねない）
//! - 取りに行くのは 1 つずつ（待っているあいだに別の要求が取ってきていれば、それを使う）
//! - 取れなかったら、前に取れた一覧を出す（古くてもよい。一度も取れていなければ `None`）
//!
//! 覚えるのは管理画面のプロセスごと。

use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::Value;
use tracing::warn;

use super::{GUILDS_PATH, discord_get};
use crate::apps::choices::Now;
use crate::auth::Discord;

/// 一覧を使い回す長さ（秒）。Bot が新しいサーバーに入ったとき、一覧に出るのがこれだけ遅れうる。
pub const GUILDS_TTL: f64 = 60.0;

/// 覚えている Bot のサーバーの一覧。
#[derive(Debug, Default)]
pub struct GuildList {
    /// 最後に取れた一覧と、取った時刻（UNIX 時間の秒）。
    kept: Mutex<Option<(Value, f64)>>,
    /// 取りに行く番。
    turn: tokio::sync::Mutex<()>,
}

impl GuildList {
    /// Bot のサーバーの一覧。覚えたものが新しければそれを、無ければ Discord に尋ねて返す。
    pub async fn fetch(&self, discord: &Discord, now: Now<'_>) -> Option<Value> {
        if let Some(guilds) = self.fresh(now()) {
            return Some(guilds);
        }
        let _turn = self.turn.lock().await;
        // 待っているあいだに、ほかの要求が取ってきているかもしれない。
        if let Some(guilds) = self.fresh(now()) {
            return Some(guilds);
        }
        match discord_get(discord, GUILDS_PATH).await {
            Some(guilds @ Value::Array(_)) => {
                *self.lock() = Some((guilds.clone(), now()));
                Some(guilds)
            }
            // 並びでない答えは覚えない。
            Some(other) => Some(other),
            None => {
                let last = self.lock().as_ref().map(|(guilds, _)| guilds.clone());
                if last.is_some() {
                    warn!("Bot のサーバーの一覧は、前に取れたものを出します");
                }
                last
            }
        }
    }

    fn fresh(&self, now: f64) -> Option<Value> {
        self.lock()
            .as_ref()
            .filter(|(_, at)| (0.0..GUILDS_TTL).contains(&(now - at)))
            .map(|(guilds, _)| guilds.clone())
    }

    fn lock(&self) -> MutexGuard<'_, Option<(Value, f64)>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
