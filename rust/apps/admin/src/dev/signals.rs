//! Bot への依頼の置き場（`dev_signal` 表）。Python の `services/dev_signals.py` の `write`・`pending`（と
//! `_ensure_table`）を、開発者パネルから呼ぶ口。
//!
//! - 本番は [`PgSignals`]（`user_state_audit` の Postgres。Bot と同じ表に、sycs-core の
//!   [`sycs_core::signals::write`]・[`sycs_core::signals::pending`] で置いて読む。表が無ければ最初の 1 回に作る）
//! - 基準と比べるテストは [`MemorySignals`]（同じ規則で行を持つ: 用途ごとに畳む依頼は 1 行で、もう待っていれば中身だけ
//!   差し替える。サーバーごとの依頼は 1 回ごとに 1 行。番号は 1 から順に振る）
//! - どこにもつないでいないときは [`UnconfiguredSignals`]（置くたびに失敗。`--self-check` と、開発者パネルを使わない
//!   テスト）
//!
//! 失敗は理由の文で返す。呼ぶ側（[`super::DevPanel`]）が、置けなければ 503、読めなければ空にする（Python の
//! `_write_signal`・`_pending_signals`）。

use std::future::Future;
use std::pin::Pin;
use std::sync::{Mutex, MutexGuard, PoisonError};

use sqlx::PgPool;
use tracing::info;

/// 置き場の答えを待つ future（失敗は理由の文）。
pub type SignalFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// Bot への依頼の置き場。
pub trait SignalStore: Send + Sync + std::fmt::Debug {
    /// 依頼を 1 つ置く（`dev_signals.write`。`payload` は書く文字のまま）。
    fn write<'a>(
        &'a self,
        task: &'a str,
        payload: &'a str,
        per_guild: bool,
    ) -> SignalFuture<'a, ()>;

    /// 待っている依頼の用途名（`dev_signals.pending`。名前の順）。
    fn pending(&self) -> SignalFuture<'_, Vec<String>>;
}

/// Postgres の置き場（本番。1 つを使い回す。表を作ったかを覚えている）。
pub struct PgSignals {
    pool: PgPool,
    ready: tokio::sync::Mutex<bool>,
}

impl std::fmt::Debug for PgSignals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgSignals").finish_non_exhaustive()
    }
}

impl PgSignals {
    /// 作る（まだ表は作らない。つなぐのも最初に使うとき）。
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            ready: tokio::sync::Mutex::new(false),
        }
    }

    /// 表があることを確かめる（無ければ作る。最初の 1 回だけ動く）。Python の `_ensure_table`。
    async fn ensure(&self) -> Result<(), String> {
        let mut ready = self.ready.lock().await;
        if *ready {
            return Ok(());
        }
        let made = sycs_core::signals::ensure_table(&self.pool).await;
        made.map_err(|e| e.to_string())?;
        *ready = true;
        info!("dev_signal 表を確かめました（無ければ作りました）");
        Ok(())
    }
}

impl SignalStore for PgSignals {
    fn write<'a>(
        &'a self,
        task: &'a str,
        payload: &'a str,
        per_guild: bool,
    ) -> SignalFuture<'a, ()> {
        Box::pin(async move {
            self.ensure().await?;
            let written = sycs_core::signals::write(&self.pool, task, payload, per_guild).await;
            written.map_err(|e| e.to_string())
        })
    }

    fn pending(&self) -> SignalFuture<'_, Vec<String>> {
        Box::pin(async move {
            self.ensure().await?;
            let tasks = sycs_core::signals::pending(&self.pool).await;
            tasks.map_err(|e| e.to_string())
        })
    }
}

/// 表の 1 行（`created_at` は除く。Python の基準も書かない）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignalRow {
    /// 置かれた順の番号（1 から）。
    pub id: i64,
    /// 用途名。
    pub task: String,
    /// 畳む鍵（用途ごとに畳む依頼は用途名、サーバーごとの依頼は `None`）。
    pub dedupe_key: Option<String>,
    /// 中身（書いた文字のまま）。
    pub payload: String,
}

/// Postgres を使わない置き場（基準と比べるテスト用）。置き方の規則は [`sycs_core::signals::write`] と同じ。
#[derive(Debug, Default)]
pub struct MemorySignals {
    rows: Mutex<Vec<SignalRow>>,
    failing_write: bool,
    failing_pending: bool,
}

impl MemorySignals {
    /// 空で作る。
    pub fn new() -> Self {
        Self::default()
    }

    /// 置くとき・読むときに失敗する置き場（Python の基準の「データベースに届かない」例）。
    pub fn failing(write: bool, pending: bool) -> Self {
        Self {
            failing_write: write,
            failing_pending: pending,
            ..Self::default()
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<SignalRow>> {
        self.rows.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// いまの行（置かれた順）。
    pub fn rows(&self) -> Vec<SignalRow> {
        self.lock().clone()
    }

    /// 1 つ置く（錠は返す前に外す）。
    fn put(&self, task: &str, payload: &str, per_guild: bool) {
        let mut rows = self.lock();
        let key = (!per_guild).then(|| task.to_string());
        if let Some(row) = rows
            .iter_mut()
            .find(|row| key.is_some() && row.dedupe_key == key)
        {
            row.payload = payload.to_string();
            return;
        }
        let id = rows.iter().map(|row| row.id).max().unwrap_or(0) + 1;
        let task = task.to_string();
        let payload = payload.to_string();
        rows.push(SignalRow {
            id,
            task,
            dedupe_key: key,
            payload,
        });
    }
}

/// 失敗のときの文（テストの置き場）。
const MEMORY_FAILURE: &str = "データベースに届きません（テストの置き場）";

impl SignalStore for MemorySignals {
    fn write<'a>(
        &'a self,
        task: &'a str,
        payload: &'a str,
        per_guild: bool,
    ) -> SignalFuture<'a, ()> {
        Box::pin(async move {
            if self.failing_write {
                return Err(MEMORY_FAILURE.to_string());
            }
            self.put(task, payload, per_guild);
            Ok(())
        })
    }

    fn pending(&self) -> SignalFuture<'_, Vec<String>> {
        Box::pin(async move {
            if self.failing_pending {
                return Err(MEMORY_FAILURE.to_string());
            }
            let mut tasks: Vec<String> = self.lock().iter().map(|row| row.task.clone()).collect();
            tasks.sort();
            Ok(tasks)
        })
    }
}

/// どこにもつないでいない置き場（置くたび・読むたびに失敗）。
#[derive(Clone, Copy, Debug, Default)]
pub struct UnconfiguredSignals;

/// つないでいないときの文。
const UNCONFIGURED: &str = "Bot への依頼の置き場につないでいません";

impl SignalStore for UnconfiguredSignals {
    fn write<'a>(
        &'a self,
        _task: &'a str,
        _payload: &'a str,
        _per_guild: bool,
    ) -> SignalFuture<'a, ()> {
        Box::pin(async { Err(UNCONFIGURED.to_string()) })
    }

    fn pending(&self) -> SignalFuture<'_, Vec<String>> {
        Box::pin(async { Err(UNCONFIGURED.to_string()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// テストの置き場が Postgres の置き方と同じ規則で行を持つこと（用途ごとの依頼は 1 行で中身だけ差し替わり、
    /// サーバーごとの依頼は別の行。番号は置いた順。待っている用途は名前の順）。
    ///
    /// 規則がずれると、基準と比べる HTTP のテストが、本番と違う置き場で緑になる。
    #[tokio::test]
    async fn the_memory_store_collapses_like_the_table() {
        let store = MemorySignals::new();
        store.write("news_feeds", "a", false).await.unwrap();
        store.write("eq_replay", "b", true).await.unwrap();
        store.write("news_feeds", "c", false).await.unwrap();
        store.write("eq_replay", "d", true).await.unwrap();
        let rows: Vec<(i64, String, Option<String>, String)> = store
            .rows()
            .into_iter()
            .map(|row| (row.id, row.task, row.dedupe_key, row.payload))
            .collect();
        let news = Some("news_feeds".to_string());
        assert_eq!(
            rows,
            [
                (1, "news_feeds".to_string(), news, "c".to_string()),
                (2, "eq_replay".to_string(), None, "b".to_string()),
                (3, "eq_replay".to_string(), None, "d".to_string()),
            ]
        );
        let pending = store.pending().await.unwrap();
        assert_eq!(pending, ["eq_replay", "eq_replay", "news_feeds"]);
        let failing = MemorySignals::failing(true, true);
        assert!(failing.write("sticky", "x", false).await.is_err());
        assert!(failing.pending().await.is_err());
        assert!(failing.rows().is_empty());
        assert!(
            UnconfiguredSignals
                .write("sticky", "x", false)
                .await
                .is_err()
        );
    }
}
