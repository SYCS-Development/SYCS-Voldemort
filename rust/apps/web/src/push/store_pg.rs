//! 購読の表の本物（Postgres の `push_subscription`。値段の置き場 [`crate::store_pg`] と同じ接続の束）。Python の
//! `webapp/app.py` の `push_subscribe`・`push_unsubscribe` が SQLAlchemy で出している文の写し。計画の 6.2。
//!
//! - 表は Alembic の `0001`（endpoint varchar(1024) 一意・p256dh_key・auth_key varchar(512)・user_agent varchar(512)
//!   null・created_at・updated_at）。表を作るのは [`crate::schema`]（空の DB のときだけ。形は Alembic と同じ）
//! - 書き換えは `updated_at = now()` を自分で書く（Python は SQLAlchemy の `onupdate=func.now()` が足している）。
//!   書く列は鍵と User-Agent の 3 つ（Python は変わった列だけを書く。書く値は同じなので、結果の行は同じ）
//! - 足すときに整合性の誤り（SQLSTATE の 23。同じ endpoint が先に入った）が返れば [`Inserted::Duplicate`]（Python の
//!   `IntegrityError` → rollback → 成功）。ほかの誤り（列より長い値〔22001〕など）は拾えなかった例外（Python も 500）
//! - 書き換える行が消えていたら（読んでから書くまでの間に消された）拾えなかった例外（Python の SQLAlchemy の
//!   `StaleDataError`。500）
//!
//! 突き合わせは基準 `push_store_pg`（空の Postgres に Alembic で表を作り、Python の 2 つの関数を呼んだ前後の表）。

use sqlx::PgPool;

use super::store::{Inserted, PushStore, StoredSubscription, SubscriptionFields};
use crate::errors::Crash;
use crate::store::StoreFuture;
use crate::store_pg::crash_of;

/// その endpoint の行。
const FIND_SQL: &str = "SELECT id::int8, endpoint::text, p256dh_key::text, auth_key::text, \
    user_agent::text FROM push_subscription WHERE endpoint = $1";
/// 行の数（Python の `select(func.count(PushSubscription.id))`）。
const COUNT_SQL: &str = "SELECT count(id)::int8 FROM push_subscription";
/// 書き換え（`$1` id、`$2` p256dh_key、`$3` auth_key、`$4` user_agent）。
const UPDATE_SQL: &str = "UPDATE push_subscription SET p256dh_key = $2, auth_key = $3, \
    user_agent = $4, updated_at = now() WHERE id = $1";
/// 足す（created_at・updated_at は表の既定の now()）。
const INSERT_SQL: &str = "INSERT INTO push_subscription (endpoint, p256dh_key, auth_key, user_agent) \
    VALUES ($1, $2, $3, $4)";
/// 消す。
const DELETE_SQL: &str = "DELETE FROM push_subscription WHERE endpoint = $1";

/// 1 行（id・endpoint・p256dh_key・auth_key・user_agent）。
type Row = (i64, String, String, String, Option<String>);

/// Postgres の購読の表（[`PushStore`] の本番）。
#[derive(Clone, Debug)]
pub struct PgPushStore {
    pool: PgPool,
}

impl PgPushStore {
    /// 作る（つなぐのは最初に使うとき。束は [`crate::db::connect_lazy`]）。
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// その endpoint の行。
    pub async fn find(&self, endpoint: &str) -> Result<Option<StoredSubscription>, Crash> {
        let row: Option<Row> = sqlx::query_as(FIND_SQL)
            .bind(endpoint)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| crash_of(&e))?;
        Ok(row.map(
            |(id, endpoint, p256dh_key, auth_key, user_agent)| StoredSubscription {
                id,
                endpoint,
                p256dh_key,
                auth_key,
                user_agent,
            },
        ))
    }

    /// 行の数。
    pub async fn count(&self) -> Result<i64, Crash> {
        sqlx::query_scalar(COUNT_SQL)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| crash_of(&e))
    }

    /// 書き換える。
    pub async fn update(&self, id: i64, fields: &SubscriptionFields) -> Result<(), Crash> {
        let done = sqlx::query(UPDATE_SQL)
            .bind(id)
            .bind(fields.p256dh_key.as_str())
            .bind(fields.auth_key.as_str())
            .bind(fields.user_agent.as_deref())
            .execute(&self.pool)
            .await
            .map_err(|e| crash_of(&e))?;
        if done.rows_affected() == 0 {
            return Err(Crash::new(
                "StaleDataError",
                "UPDATE statement on table 'push_subscription' expected to update 1 row(s); 0 were matched.",
            ));
        }
        Ok(())
    }

    /// 足す。
    pub async fn insert(&self, fields: &SubscriptionFields) -> Result<Inserted, Crash> {
        let done = sqlx::query(INSERT_SQL)
            .bind(fields.endpoint.as_str())
            .bind(fields.p256dh_key.as_str())
            .bind(fields.auth_key.as_str())
            .bind(fields.user_agent.as_deref())
            .execute(&self.pool)
            .await;
        match done {
            Ok(_) => Ok(Inserted::Added),
            Err(sqlx::Error::Database(error))
                if error.code().is_some_and(|code| code.starts_with("23")) =>
            {
                Ok(Inserted::Duplicate)
            }
            Err(error) => Err(crash_of(&error)),
        }
    }

    /// 消す。
    pub async fn delete(&self, endpoint: &str) -> Result<u64, Crash> {
        let done = sqlx::query(DELETE_SQL)
            .bind(endpoint)
            .execute(&self.pool)
            .await
            .map_err(|e| crash_of(&e))?;
        Ok(done.rows_affected())
    }
}

impl PushStore for PgPushStore {
    fn find_subscription<'a>(
        &'a self,
        endpoint: &'a str,
    ) -> StoreFuture<'a, Option<StoredSubscription>> {
        Box::pin(self.find(endpoint))
    }

    fn count_subscriptions(&self) -> StoreFuture<'_, i64> {
        Box::pin(self.count())
    }

    fn update_subscription<'a>(
        &'a self,
        id: i64,
        fields: &'a SubscriptionFields,
    ) -> StoreFuture<'a, ()> {
        Box::pin(self.update(id, fields))
    }

    fn insert_subscription<'a>(
        &'a self,
        fields: &'a SubscriptionFields,
    ) -> StoreFuture<'a, Inserted> {
        Box::pin(self.insert(fields))
    }

    fn delete_subscription<'a>(&'a self, endpoint: &'a str) -> StoreFuture<'a, u64> {
        Box::pin(self.delete(endpoint))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 文が Python のモデルと同じ表・同じ列を使い、書き換えで updated_at を今にすること。
    #[test]
    fn the_statements_follow_the_model() {
        let models = include_str!("../../../../../webapp/models.py");
        for line in [
            "__tablename__ = \"push_subscription\"",
            "endpoint: Mapped[str] = mapped_column(String(1024), nullable=False)",
            "p256dh_key: Mapped[str] = mapped_column(String(512), nullable=False)",
            "auth_key: Mapped[str] = mapped_column(String(512), nullable=False)",
            "user_agent: Mapped[str | None] = mapped_column(String(512), nullable=True)",
            "onupdate=func.now(),",
        ] {
            assert!(models.contains(line), "{line}");
        }
        let python = include_str!("../../../../../webapp/app.py");
        for line in [
            "select(PushSubscription).where(PushSubscription.endpoint == endpoint)",
            "select(func.count(PushSubscription.id))",
            "delete(PushSubscription).where(PushSubscription.endpoint == payload.endpoint.strip())",
            "except IntegrityError:",
        ] {
            assert!(python.contains(line), "{line}");
        }
        assert!(UPDATE_SQL.contains("updated_at = now()"));
        assert!(COUNT_SQL.contains("count(id)"));
        for sql in [FIND_SQL, UPDATE_SQL, INSERT_SQL, DELETE_SQL] {
            assert!(sql.contains("push_subscription"), "{sql}");
        }
    }
}
