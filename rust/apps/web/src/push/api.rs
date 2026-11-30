//! プッシュ通知の API 3 本。Python の `webapp/app.py` の `push_public_key`・`push_subscribe`・`push_unsubscribe`。
//! 計画の 2. と 6.2。
//!
//! | 経路 | 答え |
//! |---|---|
//! | `GET /api/push/public-key` | `{"enabled","public_key","notify_time_jst","reason"}`（無効なら public_key は null、reason は `vapid_not_configured_or_generation_failed`）。`Cache-Control` は `PUSH_PUBLIC_KEY_CACHE_SECONDS` |
//! | `POST /api/push/subscribe` | 本文の検証（422）→ 無効なら 503 → 送り先の確かめ（400）→ 同じ endpoint があれば鍵と User-Agent を書き換え（変わったときだけ）、無ければ数えて上限なら 429、足す（同時の登録とぶつかっても成功）→ `{"ok":true}` |
//! | `POST /api/push/unsubscribe` | 本文の検証（422）→ strip した endpoint の行を消す（有効かも送り先の形も見ない）→ `{"ok":true,"deleted":<数>}` |
//!
//! 本文の検証が先（FastAPI は本文を読んで検証してから関数を呼ぶ）。答えの JSON は FastAPI の応答のモデルの書き方
//! （`{"ok":true}`・`{"ok":true,"deleted":0}`。`Content-Type: application/json`）。
//!
//! 購読の処理の本体（[`subscribe_core`]・[`unsubscribe_core`]）は HTTP から切り離してある（基準 `push_store_pg` が、
//! 本物の Postgres に Python の関数と同じ順で当てる）。

use std::sync::Arc;

use serde_json::{Value, json};
use sycs_web::proxy::python_strip;
use sycs_web::reply::Reply;
use tracing::debug;

use super::Push;
use super::body::{self, SubscribeBody};
use super::endpoint::validate_push_endpoint;
use super::store::{Inserted, SubscriptionFields};
use crate::app::{Req, WebApp};
use crate::errors::{Failure, HttpError};
use crate::security::cache_control;

/// 無効なときの理由（`reason`）。
pub const DISABLED_REASON: &str = "vapid_not_configured_or_generation_failed";
/// 無効なときに購読を断る文（503）。
pub const DISABLED_DETAIL: &str = "Push通知が無効です。VAPID設定を確認してください。";
/// 購読の数が上限のときの文（429）。
pub const FULL_DETAIL: &str = "Push購読数が上限に達しています。";

/// `GET /api/push/public-key`（Python の `push_public_key`）。
pub async fn public_key(app: Arc<WebApp>, _req: Req) -> Result<Reply, Failure> {
    let push = app.push();
    let vapid = push.vapid();
    let enabled = vapid.is_enabled() && vapid.public_key.is_some();
    let public_key = if enabled {
        vapid.public_key.clone()
    } else {
        None
    };
    let reason = if enabled { None } else { Some(DISABLED_REASON) };
    let payload = json!({
        "enabled": enabled,
        "public_key": public_key,
        "notify_time_jst": push.settings().notify_time_jst(),
        "reason": reason,
    });
    let cache = cache_control(push.settings().public_key_cache_seconds);
    Ok(Reply::json_with_headers(
        200,
        &payload,
        &[("Cache-Control", cache.as_str())],
    ))
}

/// `POST /api/push/subscribe`（Python の `push_subscribe`）。
pub async fn subscribe(app: Arc<WebApp>, req: Req) -> Result<Reply, Failure> {
    let parsed = body::read_body(&req)?;
    let request = body::subscribe_body(&parsed).map_err(Failure::Validation)?;
    let answer = subscribe_core(app.push(), request, req.header("user-agent")).await?;
    Ok(Reply::json(200, &answer))
}

/// 購読を足す・書き換える（本文の検証のあと。モジュールの説明）。答えは `{"ok":true}`。
pub async fn subscribe_core(
    push: &Push,
    request: SubscribeBody,
    user_agent: Option<String>,
) -> Result<Value, Failure> {
    if !push.vapid().is_enabled() {
        return Err(HttpError::new(503, DISABLED_DETAIL).into());
    }
    let endpoint =
        validate_push_endpoint(&request.endpoint, push.settings(), push.resolver()).await?;
    let fields = SubscriptionFields {
        endpoint,
        p256dh_key: request.p256dh,
        auth_key: request.auth,
        user_agent,
    };
    let store = push.store();
    match store.find_subscription(&fields.endpoint).await? {
        Some(existing) => {
            // SQLAlchemy は、値が変わっていない行に UPDATE を出さない（updated_at も変わらない）。
            if fields.differs_from(&existing) {
                store.update_subscription(existing.id, &fields).await?;
            }
        }
        None => {
            let count = store.count_subscriptions().await?;
            if count >= push.settings().max_subscriptions {
                return Err(HttpError::new(429, FULL_DETAIL).into());
            }
            if store.insert_subscription(&fields).await? == Inserted::Duplicate {
                debug!("push_subscribe: 同一エンドポイントの重複リクエストを無視");
            }
        }
    }
    Ok(json!({"ok": true}))
}

/// `POST /api/push/unsubscribe`（Python の `push_unsubscribe`）。
pub async fn unsubscribe(app: Arc<WebApp>, req: Req) -> Result<Reply, Failure> {
    let parsed = body::read_body(&req)?;
    let endpoint = body::unsubscribe_body(&parsed).map_err(Failure::Validation)?;
    let answer = unsubscribe_core(app.push(), &endpoint).await?;
    Ok(Reply::json(200, &answer))
}

/// 購読を消す（本文の検証のあと）。答えは `{"ok":true,"deleted":<数>}`。
pub async fn unsubscribe_core(push: &Push, endpoint: &str) -> Result<Value, Failure> {
    let deleted = push
        .store()
        .delete_subscription(python_strip(endpoint))
        .await?;
    Ok(json!({"ok": true, "deleted": deleted}))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 文と答えの形が Python の webapp/app.py と同じこと（基準の例に出ない文も、ここで見る）。
    #[test]
    fn the_texts_follow_webapp() {
        let python = include_str!("../../../../../webapp/app.py");
        for line in [
            DISABLED_REASON,
            DISABLED_DETAIL,
            FULL_DETAIL,
            "\"notify_time_jst\": f\"{PUSH_NOTIFY_HOUR_JST:02d}:{PUSH_NOTIFY_MINUTE_JST:02d}\",",
            "headers=_cache_headers(PUSH_PUBLIC_KEY_CACHE_SECONDS),",
            "return {\"ok\": True, \"deleted\": int(result.rowcount or 0)}",
            "if int(current_count or 0) >= PUSH_MAX_SUBSCRIPTIONS:",
        ] {
            assert!(python.contains(line), "{line}");
        }
    }
}
