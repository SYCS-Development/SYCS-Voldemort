//! 予測の計算（Python の `webapp/forecast_series.py`・`forecast_models.py`・`forecast_utils.py` の写し。計画の 5.4。W3-4）と、
//! 材料・保存・API（`forecast_signals.py`・`forecast_service.py`・`forecast_accuracy_service.py`。計画の 5.。W3-6）。
//!
//! 計算（W3-4）は DB も外のサービスも使わない純粋な関数で、答えは Python と**ビットまで同じ**数・1 文字まで同じ根拠の文
//! にする（基準 `tests/fixtures/forecast_pure/`）。材料（為替・ニュース・LLM）を集める・保存する・
//! `/api/prices/forecast-weekly` で返す（W3-6）は、ここの [`forecast_for_metal`] を金属ごとに呼ぶ（Python の
//! `forecast_service._forecast_all_metals` と同じ。基準 `forecast_signals`・`forecast_store_pg`・`forecast_weekly_api`・
//! `forecast_e2e`）。
//!
//! - [`models`] `forecast_models.py`（`forecast_for_metal`・為替 β・信頼度・根拠の日本語・`daily_trend`・`daily_volatility`）
//! - [`series`] `forecast_series.py`（履歴の読み方・日次リターン・頑健な σ・予測区間・正規分位点）
//! - [`utils`] `forecast_utils.py` のうち `clamp`・`safe_float`・`clip_text`（と Python の `float()` の読み方）
//! - [`pymath`] Python の float の振る舞い（`round`・f-string・`sum`・`fsum`・`median`・`pstdev`・`math`・`**`）
//! - [`exact`] `pstdev` の正確な計算に使う多倍長の整数
//! - [`value`] 返す辞書（鍵の並びは Python の dict のとおり。NaN・無限大も持てる）
//! - [`pyjson`] Python の JSON の値（`json.loads`・`json_dumps`・`extract_first_json_object`・`str()`・`float()`・`int()`。
//!   LLM の答えと DB の JSON の列を読む。W3-6）
//! - [`signals`] 材料（為替・ニュース・Groq のプロンプトと答えの読み方。`forecast_signals.py`。W3-6）
//! - [`workers_ai`] AI の判定と要約を、Groq の先に Cloudflare Workers AI へ尋ねる
//! - [`learning`] 材料を残し、過去の答え合わせから材料の重みを決める
//! - [`store`] 保存・読み出し・答え合わせ（Postgres。`forecast_service.py`・`forecast_accuracy_service.py`。W3-6）
//! - [`service`] 作り直し（材料 → 計算 → 保存 → 答え合わせの控え。W3-5 の定期の仕事の口 `jobs::Forecasts` の本物。W3-6）
//! - [`api`] `GET /api/prices/forecast-weekly`（W3-6）

pub mod api;
pub mod exact;
pub mod learning;
pub mod models;
pub mod pyjson;
pub mod pymath;
pub mod series;
pub mod service;
pub mod signals;
pub mod store;
pub mod utils;
pub mod value;
pub mod workers_ai;

pub use models::{
    DailyPoint, DriverRow, ForecastConfig, MODEL_VARIANT, MetalForecast, MetalInputs, PerSignal,
    ReturnsByDate, daily_trend, daily_volatility, extract_prices, forecast_for_metal,
};
pub use series::IntervalMethod;
pub use value::PyValue;
