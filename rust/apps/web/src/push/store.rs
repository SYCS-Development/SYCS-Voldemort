//! 購読の表（Postgres の `push_subscription`）の口。本物は [`super::store_pg`]。テストは偽物を差す。
//!
//! Python の `webapp/app.py` の `push_subscribe`・`push_unsubscribe` が、SQLAlchemy のセッションで表に対してしている
//! ことを、そのまま 1 つずつの操作にした（呼ぶ順も Python と同じ。基準 `push_api` の「呼び出し」が見ている）:
//!
//! | 操作 | Python |
//! |---|---|
//! | [`PushStore::find_subscription`] | `select(PushSubscription).where(endpoint == …)` の `.first()` |
//! | [`PushStore::count_subscriptions`] | `select(func.count(PushSubscription.id))` |
//! | [`PushStore::update_subscription`] | 読んだ行の鍵と User-Agent を書き換えて commit（**どれかが変わったときだけ**。SQLAlchemy は変わっていない行に UPDATE を出さない） |
//! | [`PushStore::insert_subscription`] | `session.add(PushSubscription(…))` して commit。同じ endpoint が先に入っていたら（同時の登録）`IntegrityError` → rollback して成功にする |
//! | [`PushStore::delete_subscription`] | `delete(PushSubscription).where(endpoint == …)` の rowcount |
//!
//! W3-8（日次の配信）は、購読を全部読む・届かない購読を消す操作を、既定の実装つきでここへ足す。

use crate::errors::Crash;
use crate::store::StoreFuture;

/// 表の 1 行（Web が使う列）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredSubscription {
    /// `id`。
    pub id: i64,
    /// 送り先（`endpoint`。一意）。
    pub endpoint: String,
    /// 購読の公開鍵（`p256dh_key`）。
    pub p256dh_key: String,
    /// 購読の認証の秘密（`auth_key`）。
    pub auth_key: String,
    /// 登録したときの User-Agent（無ければ `None`）。
    pub user_agent: Option<String>,
}

/// 書く値（新しく足す行・書き換える行）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubscriptionFields {
    /// 送り先（strip したもの）。
    pub endpoint: String,
    /// 購読の公開鍵。
    pub p256dh_key: String,
    /// 購読の認証の秘密。
    pub auth_key: String,
    /// User-Agent の見出し（無ければ `None`）。
    pub user_agent: Option<String>,
}

impl SubscriptionFields {
    /// 読んだ行と、鍵か User-Agent のどれかが違うか（Python の SQLAlchemy が UPDATE を出すか）。
    pub fn differs_from(&self, row: &StoredSubscription) -> bool {
        self.p256dh_key != row.p256dh_key
            || self.auth_key != row.auth_key
            || self.user_agent != row.user_agent
    }
}

/// 足した結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inserted {
    /// 足した。
    Added,
    /// 同じ endpoint が先に入っていた（Python の `IntegrityError` → rollback。API は成功にする）。
    Duplicate,
}

/// 購読の表。
pub trait PushStore: Send + Sync {
    /// その endpoint の行（無ければ `None`）。
    fn find_subscription<'a>(
        &'a self,
        endpoint: &'a str,
    ) -> StoreFuture<'a, Option<StoredSubscription>>;

    /// 行の数。
    fn count_subscriptions(&self) -> StoreFuture<'_, i64>;

    /// `id` の行の鍵と User-Agent を書き換え、`updated_at` を今にする（行が消えていたら、Python の `StaleDataError`
    /// と同じく拾えなかった例外）。
    fn update_subscription<'a>(
        &'a self,
        id: i64,
        fields: &'a SubscriptionFields,
    ) -> StoreFuture<'a, ()>;

    /// 行を足す。
    fn insert_subscription<'a>(
        &'a self,
        fields: &'a SubscriptionFields,
    ) -> StoreFuture<'a, Inserted>;

    /// その endpoint の行を消し、消した数を返す。
    fn delete_subscription<'a>(&'a self, endpoint: &'a str) -> StoreFuture<'a, u64>;
}

/// まだつながっていないときの誤り（呼ばれたら 500。Python なら DB に届かない例外）。
pub fn not_connected() -> Crash {
    Crash::new(
        "RuntimeError",
        "購読の置き場（Postgres）がつながっていません",
    )
}

/// まだつながっていない置き場（どの操作も [`not_connected`]）。
#[derive(Clone, Copy, Debug, Default)]
pub struct Unconfigured;

impl PushStore for Unconfigured {
    fn find_subscription<'a>(
        &'a self,
        _endpoint: &'a str,
    ) -> StoreFuture<'a, Option<StoredSubscription>> {
        Box::pin(async { Err(not_connected()) })
    }

    fn count_subscriptions(&self) -> StoreFuture<'_, i64> {
        Box::pin(async { Err(not_connected()) })
    }

    fn update_subscription<'a>(
        &'a self,
        _id: i64,
        _fields: &'a SubscriptionFields,
    ) -> StoreFuture<'a, ()> {
        Box::pin(async { Err(not_connected()) })
    }

    fn insert_subscription<'a>(
        &'a self,
        _fields: &'a SubscriptionFields,
    ) -> StoreFuture<'a, Inserted> {
        Box::pin(async { Err(not_connected()) })
    }

    fn delete_subscription<'a>(&'a self, _endpoint: &'a str) -> StoreFuture<'a, u64> {
        Box::pin(async { Err(not_connected()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 鍵か User-Agent のどれかが違うときだけ書き換える（endpoint は比べない。同じ endpoint の行を読んでいる）。
    #[test]
    fn only_changed_rows_are_updated() {
        let row = StoredSubscription {
            id: 3,
            endpoint: "https://push.example/a".to_string(),
            p256dh_key: "p".to_string(),
            auth_key: "a".to_string(),
            user_agent: None,
        };
        let same = SubscriptionFields {
            endpoint: row.endpoint.clone(),
            p256dh_key: "p".to_string(),
            auth_key: "a".to_string(),
            user_agent: None,
        };
        assert!(!same.differs_from(&row));
        let agent = SubscriptionFields {
            user_agent: Some(String::new()),
            ..same.clone()
        };
        assert!(agent.differs_from(&row));
        let auth = SubscriptionFields {
            auth_key: "b".to_string(),
            ..same
        };
        assert!(auth.differs_from(&row));
    }

    /// 差していない置き場は、どの操作も「つながっていない」。
    #[tokio::test]
    async fn the_unconfigured_store_refuses_everything() {
        let store = Unconfigured;
        assert_eq!(store.find_subscription("x").await, Err(not_connected()));
        assert_eq!(store.count_subscriptions().await, Err(not_connected()));
        assert_eq!(store.delete_subscription("x").await, Err(not_connected()));
        let fields = SubscriptionFields {
            endpoint: "x".to_string(),
            p256dh_key: "p".to_string(),
            auth_key: "a".to_string(),
            user_agent: None,
        };
        assert_eq!(
            store.update_subscription(1, &fields).await,
            Err(not_connected())
        );
        assert_eq!(
            store.insert_subscription(&fields).await,
            Err(not_connected())
        );
    }
}
