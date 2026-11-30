//! Web Push の送り方と日次の配信（W3-8）。Python の `webapp/push_service.py` の `send_push`・`build_push_payload` と、
//! それが呼ぶ pywebpush 2.5.0（`webpush`・`WebPusher`）・py_vapid 1.9.6（`Vapid02.sign`・`jwt.sign`）・http_ece 1.2.1
//! （`encrypt`・`decrypt`）、`webapp/app.py` の `dispatch_top_delta_notification`・`_run_startup_test_jobs` の写し。
//! 計画の 6.3・6.4。
//!
//! - [`ece`] RFC 8291（Web Push の暗号）と RFC 8188（aes128gcm）。http_ece 1.2.1 と同じバイトを出す（乱数を決めれば）
//! - [`jwt`] RFC 8292（VAPID）の JWT と `Authorization: vapid t=…,k=…`（aud・exp の決め方は pywebpush、claims の確かめと
//!   署名は py_vapid）
//! - [`send`] 1 件の送り方（pywebpush の `webpush` の順。購読の鍵の読み方・見出し・202 を超えたら失敗・404 と 410 は
//!   購読を消す）。**時間切れは付けない**（Python の requests も `timeout=None`。計画 11. の 7）
//! - [`store`] 配信が使う表（購読を全部読む・届かない購読を消す・`notification_dispatch` の枠）
//! - [`dispatch`] 日次の配信と起動時のテスト（W3-5 の [`crate::jobs::PushJobs`] の実装 [`dispatch::WebPushJobs`]）
//!
//! 鍵は W3-7 の [`crate::push::vapid`]（`VapidConfig::signing_keys` が、pywebpush と同じく送るたびに秘密鍵を読む）。
//! 秘密鍵はログにも誤りの文にも出さない。

pub mod dispatch;
pub mod ece;
pub mod jwt;
pub mod send;
pub mod store;

pub use dispatch::{StartupTestConfig, WebPushJobs};
pub use send::{OsRandomness, Outcome, PushSender, Randomness, Subscription};
pub use store::{DispatchStore, PgDispatchStore};
