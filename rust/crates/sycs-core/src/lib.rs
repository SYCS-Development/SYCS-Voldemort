//! Rust のプロセスが共通で使う土台。
//!
//! discord.py をやめて Rust へ移す間、Python と Rust のプロセスは同じ環境変数を読み、
//! 同じデータベースにつなぎ、同じディレクトリへログを書く。ここにあるのは、その
//! 「同じ」を Rust 側で守るためのもの。どれも Python 側の実装と規則を揃えてあり、
//! 揃っていることをテストで確かめている。
//!
//! - [`env`]  環境変数の読み方（Python の `envutil.py`）
//! - [`db`]   `user_state_audit` への接続先（Python の `services/user_state_db.py`）と、プロセスをまたいで受け渡す状態の DB
//!   （`sycs_runtime`）への接続先
//! - [`groq`] Groq（チャットの補完）の呼び出し（Python の `services/groq_client.py`。もとは Bot の中にあった。W3-6 で
//!   JSON で答えさせる呼び方を足した）
//! - [`host`] ホストの CPU・メモリの読み方（psutil 7.2.2 の Linux の写し。もとは管理画面の中にあった。B12 で Bot の
//!   ステータス欄も使う）
//! - [`leader`] 担当を 1 つに決める（Postgres の advisory lock。もとは公開サイトの中にあった）
//! - [`log`]  テキストと JSONL のログ（Python の `services/log_setup.py`）
//! - [`log_db`] ログを受け渡しの DB（`sycs_runtime`）の表 `app_log` へも送る書き手と、日ごとの区分けの手入れ
//! - [`metal`] 貴金属の値段（MetalpriceAPI。Python の `services/metal_service.py`。もとは Bot の中にあった）
//! - [`metrics`] Valkey への心拍と数値（Python の `services/metrics_registry.py`）
//! - [`settings`] ギルドごとの設定の読み込み（Python の `services/settings_pg.py`）
//! - [`signals`] 管理画面から Bot への依頼の取り出し（Python の `services/dev_signals.py`）
//! - [`user_state`] 利用者の状態の表の形と、自己修復で直りうる失敗（Python の `webapp/models.py`）
//! - [`python_repr`] Python の `str()`・`repr()`（小数の `repr` も。もとは Bot の中にあった）
//! - [`python_chars`] Python の `re` の文字の種類と `str.lower()`（もとは Bot の中にあった）
//! - [`python_json`] Python の `json.dumps` の書き方（starlette の `JSONResponse`・共有キャッシュと同じ文字）
//! - [`pyfloat`] Python の小数の丸め・書き方・`float()`・`sum()`（もとは管理画面の中にあった。[`host`] が使う）
//! - [`python_error`] Python の例外（型の名前と文。もとは管理画面の中にあった。[`host`] と [`pyfloat`] が返す）
//! - [`tts_voices`] 読み上げの声（Style-Bert-VITS2 のモデルとスタイル）の一覧と、`TTS_VOICES` での絞り方（Bot の合成・
//!   補完と、管理画面の声の選択肢が同じ一覧を出すため）
//! - [`workers_ai`] Cloudflare Workers AI の呼び出し（AI を使うところは、[`groq`] の先にここへ尋ねる）

pub mod db;
pub mod env;
pub mod groq;
pub mod host;
pub mod leader;
pub mod log;
pub mod log_db;
pub mod metal;
pub mod metrics;
pub mod pyfloat;
pub mod python_chars;
pub mod python_error;
pub mod python_json;
pub mod python_repr;
pub mod settings;
pub mod signals;
pub mod ttl_cache;
pub mod tts_voices;
pub mod url_safety;
pub mod user_state;
pub mod workers_ai;
