//! SYCS-Voldemort の Discord Bot（serenity）の中身。実行ファイル（`main.rs`）はこれを組み立てて動かす。
//!
//! 移行中は機能を 1 つずつ移すので、作ってからイベントにつなぐまでの間がある。部品を
//! ライブラリに置くのは、その間も Python との突き合わせやテストから呼べるようにするため。

pub mod chat;
pub mod colorthief;
pub mod commands;
pub mod compat;
pub mod config;
pub mod dev_test_notify;
pub mod djaudio;
pub mod djaudio_meta;
pub mod earthquake;
pub mod earthquake_badges;
pub mod earthquake_feed;
pub mod earthquake_map;
pub mod earthquake_text;
pub mod email_date;
pub mod gateway_leader;
// Groq の呼び出し。Web の予測も使うので共有の土台へ移した（W3-6。JSON で答えさせる呼び方を足した）。
// Bot の中からは、いままでと同じ `crate::groq` の名前で使う（Bot の道の振る舞いは移す前と同じ）。Groq の先に尋ねる
// Workers AI（`crate::workers_ai`）も同じ。
pub use sycs_core::groq;
pub use sycs_core::workers_ai;
pub mod guild_retention;
pub mod handler;
pub mod html_unescape;
pub mod log_channel;
pub mod members;
pub mod message_cache;
pub mod message_logs;
pub mod message_security;
// 貴金属の値段の取り口。Web の日次の記録も使うので共有の土台へ移した（W3-5。まとめ取りを足した）。
// Bot の中からは、いままでと同じ `crate::metal` の名前で使う（Bot の道の振る舞いは移す前と同じ）。
pub use sycs_core::metal;
pub mod moderation;
pub mod news;
// ニュースの要約の材料（Google News の転送用の URL を元の記事に直し、記事のページから説明と本文の頭を取る）。
pub mod news_source;
// Python の文字の種類・`str.lower()` と `str()`・`repr()` の写し。Web も使うので共有の土台へ移した（W3-1）。
// Bot の中からは、いままでと同じ `crate::python_chars`・`crate::python_repr` の名前で使う。
pub use sycs_core::python_chars;
pub use sycs_core::python_repr;
pub mod reaction_roles;
pub mod security;
pub mod signals;
pub mod status;
pub mod sticky;
pub mod tts;
pub mod tts_voice;
pub mod user_state;
pub mod user_state_repair;
pub mod user_state_sync;
pub mod vc_notify;
pub mod virustotal;
pub mod voice_session;
pub mod welcome;
