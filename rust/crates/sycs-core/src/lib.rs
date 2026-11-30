//! Rust のプロセスが共通で使う土台。
//!
//! discord.py をやめて Rust へ移す間、Python と Rust のプロセスは同じ環境変数を読み、
//! 同じデータベースにつなぎ、同じディレクトリへログを書く。ここにあるのは、その
//! 「同じ」を Rust 側で守るためのもの。どれも Python 側の実装と規則を揃えてあり、
//! 揃っていることをテストで確かめている。
//!
//! - [`env`]  環境変数の読み方（Python の `envutil.py`）
//! - [`db`]   `user_state_audit` への接続先（Python の `services/user_state_db.py`）
//! - [`groq`] Groq（チャットの補完）の呼び出し（Python の `services/groq_client.py`。もとは Bot の中にあった。W3-6 で
//!   JSON で答えさせる呼び方を足した）
//! - [`log`]  テキストと JSONL のログ（Python の `services/log_setup.py`）
//! - [`metal`] 貴金属の値段（MetalpriceAPI。Python の `services/metal_service.py`。もとは Bot の中にあった）
//! - [`metrics`] Valkey への心拍と数値（Python の `services/metrics_registry.py`）
//! - [`settings`] ギルドごとの設定の読み込み（Python の `services/settings_pg.py`）
//! - [`signals`] 管理画面から Bot への依頼の取り出し（Python の `services/dev_signals.py`）
//! - [`user_state`] 利用者の状態の表の形と、自己修復で直りうる失敗（Python の `webapp/models.py`）
//! - [`python_repr`] Python の `str()`・`repr()`（小数の `repr` も。もとは Bot の中にあった）
//! - [`python_chars`] Python の `re` の文字の種類と `str.lower()`（もとは Bot の中にあった）
//! - [`python_json`] Python の `json.dumps` の書き方（starlette の `JSONResponse`・共有キャッシュと同じ文字）

pub mod db;
pub mod env;
pub mod groq;
pub mod log;
pub mod metal;
pub mod metrics;
pub mod python_chars;
pub mod python_json;
pub mod python_repr;
pub mod settings;
pub mod signals;
pub mod ttl_cache;
pub mod url_safety;
pub mod user_state;
