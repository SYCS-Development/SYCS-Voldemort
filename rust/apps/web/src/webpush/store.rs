//! 日次の配信が使う表（Postgres の `push_subscription` と `notification_dispatch`）。Python の `webapp/app.py` の
//! `dispatch_top_delta_notification`・`_claim_dispatch_slot`・`_send_push_to_subscriptions`・
//! `_dispatch_startup_test_push_notification` が SQLAlchemy で出している文の写し。計画の 6.3。
//!
//! | 操作 | Python |
//! |---|---|
//! | [`DispatchStore::subscriptions`] | `select(PushSubscription)`（**並べ替えない**。Python も ORDER BY を付けないので、同じ表なら同じ順に読む） |
//! | [`DispatchStore::claim_slot`] | `INSERT … ON CONFLICT ON CONSTRAINT uq_notification_dispatch_type_date DO NOTHING RETURNING id`。行が返れば commit（返らなければ何も書かない） |
//! | [`DispatchStore::finish`] | 届かない購読の DELETE と、枠の `detail` の UPDATE を 1 つのトランザクションで commit |
//! | [`DispatchStore::release`] | 送ったあとの書き込みが落ちたら、枠の行を消して commit（次の回に送り直せるように） |
//! | [`DispatchStore::delete_subscriptions`] | 起動時のテストの、届かない購読の DELETE と commit |
//!
//! W3-7 の購読の表の口（[`crate::push::store`]）は書き換えずに、配信の口を別に置いた（W3-7 は API の 1 行ずつの操作、
//! こちらは全部を読む・まとめて消す・配信の枠）。どちらも同じ接続の束を使う。
//!
//! 枠の INSERT は、ぶつかっても番号（`id` の SERIAL）を 1 つ使う（Postgres が先に nextval を呼ぶ）。Python と同じ文なので、
//! 番号の進み方も同じ（基準 `push_dispatch_pg` が id まで比べる）。

use chrono::NaiveDate;
use sqlx::PgPool;

use crate::dates::iso;
use crate::errors::Crash;
use crate::store::StoreFuture;
use crate::store_pg::crash_of;

/// 購読を全部（送るのに使う列。Python の `select(PushSubscription)`）。
const SUBSCRIPTIONS_SQL: &str =
    "SELECT endpoint::text, p256dh_key::text, auth_key::text FROM push_subscription";
/// 枠を取る（`$1` 種類、`$2` 日付〔`YYYY-MM-DD`〕）。
const CLAIM_SQL: &str = "INSERT INTO notification_dispatch (notification_type, snapshot_date, detail) \
    VALUES ($1, $2::date, 'pending') \
    ON CONFLICT ON CONSTRAINT uq_notification_dispatch_type_date DO NOTHING RETURNING id::int8";
/// 届かない購読を消す（Python の `endpoint.in_(stale_endpoints)`）。
const DELETE_SUBSCRIPTIONS_SQL: &str = "DELETE FROM push_subscription WHERE endpoint = ANY($1)";
/// 枠に結果を書く（`$1` id、`$2` detail）。
const FINISH_SQL: &str = "UPDATE notification_dispatch SET detail = $2 WHERE id = $1";
/// 枠を消す。
const RELEASE_SQL: &str = "DELETE FROM notification_dispatch WHERE id = $1";

/// 購読 1 つ（送るのに使う列）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// 送り先（`endpoint`）。
    pub endpoint: String,
    /// 受け手の公開鍵（`p256dh_key`）。
    pub p256dh_key: String,
    /// 受け手の認証の秘密（`auth_key`）。
    pub auth_key: String,
}

/// 配信が使う表。
pub trait DispatchStore: Send + Sync {
    /// 購読を全部（表の順のまま）。
    fn subscriptions(&self) -> StoreFuture<'_, Vec<Target>>;

    /// 配信の枠を取る（取れたら行の id。ほかのプロセスが先に取っていたら `None`）。
    fn claim_slot<'a>(
        &'a self,
        notification_type: &'a str,
        snapshot_date: NaiveDate,
    ) -> StoreFuture<'a, Option<i64>>;

    /// 届かない購読を消し、枠に結果を書く（1 つのトランザクション。落ちたら何も書かない）。
    fn finish<'a>(
        &'a self,
        dispatch_id: i64,
        stale: &'a [String],
        detail: &'a str,
    ) -> StoreFuture<'a, ()>;

    /// 枠の行を消す（送ったあとの書き込みが落ちたとき）。
    fn release(&self, dispatch_id: i64) -> StoreFuture<'_, ()>;

    /// 届かない購読を消す（起動時のテスト。空なら何もしない）。
    fn delete_subscriptions<'a>(&'a self, endpoints: &'a [String]) -> StoreFuture<'a, ()>;
}

/// 1 行（endpoint・p256dh_key・auth_key）。
type Row = (String, String, String);

/// Postgres の表（[`DispatchStore`] の本番。値段・購読と同じ接続の束）。
#[derive(Clone, Debug)]
pub struct PgDispatchStore {
    pool: PgPool,
}

impl PgDispatchStore {
    /// 作る（つなぐのは最初に使うとき。束は [`crate::db::connect_lazy`]）。
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// 購読を全部。
    pub async fn all_subscriptions(&self) -> Result<Vec<Target>, Crash> {
        let rows: Vec<Row> = sqlx::query_as(SUBSCRIPTIONS_SQL)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| crash_of(&e))?;
        Ok(rows
            .into_iter()
            .map(|(endpoint, p256dh_key, auth_key)| Target {
                endpoint,
                p256dh_key,
                auth_key,
            })
            .collect())
    }

    /// 枠を取る。
    pub async fn claim(
        &self,
        notification_type: &str,
        snapshot_date: NaiveDate,
    ) -> Result<Option<i64>, Crash> {
        sqlx::query_scalar(CLAIM_SQL)
            .bind(notification_type)
            .bind(iso(snapshot_date))
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| crash_of(&e))
    }

    /// 届かない購読を消し、枠に結果を書く。
    pub async fn finish_dispatch(
        &self,
        dispatch_id: i64,
        stale: &[String],
        detail: &str,
    ) -> Result<(), Crash> {
        let mut tx = self.pool.begin().await.map_err(|e| crash_of(&e))?;
        if !stale.is_empty() {
            sqlx::query(DELETE_SUBSCRIPTIONS_SQL)
                .bind(stale.to_vec())
                .execute(&mut *tx)
                .await
                .map_err(|e| crash_of(&e))?;
        }
        sqlx::query(FINISH_SQL)
            .bind(dispatch_id)
            .bind(detail)
            .execute(&mut *tx)
            .await
            .map_err(|e| crash_of(&e))?;
        // 落ちたら tx は捨てられて rollback になる（Python の session.rollback()）。
        tx.commit().await.map_err(|e| crash_of(&e))
    }

    /// 枠の行を消す。
    pub async fn release_slot(&self, dispatch_id: i64) -> Result<(), Crash> {
        sqlx::query(RELEASE_SQL)
            .bind(dispatch_id)
            .execute(&self.pool)
            .await
            .map_err(|e| crash_of(&e))?;
        Ok(())
    }

    /// 届かない購読を消す。
    pub async fn delete_stale(&self, endpoints: &[String]) -> Result<(), Crash> {
        if endpoints.is_empty() {
            return Ok(());
        }
        sqlx::query(DELETE_SUBSCRIPTIONS_SQL)
            .bind(endpoints.to_vec())
            .execute(&self.pool)
            .await
            .map_err(|e| crash_of(&e))?;
        Ok(())
    }
}

impl DispatchStore for PgDispatchStore {
    fn subscriptions(&self) -> StoreFuture<'_, Vec<Target>> {
        Box::pin(self.all_subscriptions())
    }

    fn claim_slot<'a>(
        &'a self,
        notification_type: &'a str,
        snapshot_date: NaiveDate,
    ) -> StoreFuture<'a, Option<i64>> {
        Box::pin(self.claim(notification_type, snapshot_date))
    }

    fn finish<'a>(
        &'a self,
        dispatch_id: i64,
        stale: &'a [String],
        detail: &'a str,
    ) -> StoreFuture<'a, ()> {
        Box::pin(self.finish_dispatch(dispatch_id, stale, detail))
    }

    fn release(&self, dispatch_id: i64) -> StoreFuture<'_, ()> {
        Box::pin(self.release_slot(dispatch_id))
    }

    fn delete_subscriptions<'a>(&'a self, endpoints: &'a [String]) -> StoreFuture<'a, ()> {
        Box::pin(self.delete_stale(endpoints))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 文が Python のモデルと app.py と同じ表・列・制約を使うこと。
    #[test]
    fn the_statements_follow_webapp() {
        let models = include_str!("../../../../../webapp/models.py");
        for line in [
            "__tablename__ = \"notification_dispatch\"",
            "name=\"uq_notification_dispatch_type_date\",",
            "detail: Mapped[str | None] = mapped_column(String(255), nullable=True)",
        ] {
            assert!(models.contains(line), "{line}");
        }
        let app = include_str!("../../../../../webapp/app.py");
        for line in [
            ".on_conflict_do_nothing(constraint=\"uq_notification_dispatch_type_date\")",
            "detail=\"pending\",",
            "subscriptions = list((await session.scalars(select(PushSubscription))).all())",
            "delete(PushSubscription).where(PushSubscription.endpoint.in_(stale_endpoints))",
            "delete(NotificationDispatch).where(NotificationDispatch.id == dispatch_id)",
        ] {
            assert!(app.contains(line), "{line}");
        }
        assert!(CLAIM_SQL.contains("uq_notification_dispatch_type_date DO NOTHING RETURNING id"));
        assert!(
            !SUBSCRIPTIONS_SQL.contains("ORDER BY"),
            "Python は並べ替えない"
        );
    }
}
