//! 予測の計算（Python の `webapp/forecast_series.py`・`forecast_models.py`・`forecast_utils.py` の写し。計画の 5.4。W3-4）。
//!
//! DB も外のサービスも使わない純粋な関数だけを置く。材料（為替・ニュース・LLM）を集める・保存する・
//! `/api/prices/forecast-weekly` で返すのは W3-6 で、ここの [`forecast_for_metal`] を金属ごとに呼ぶ（Python の
//! `forecast_service._forecast_all_metals` と同じ）。答えは Python と**ビットまで同じ**数・1 文字まで同じ根拠の文にする
//! （基準 `tests/fixtures/forecast_pure/`）。
//!
//! - [`models`] `forecast_models.py`（`forecast_for_metal`・為替 β・信頼度・根拠の日本語・`daily_trend`・`daily_volatility`）
//! - [`series`] `forecast_series.py`（履歴の読み方・日次リターン・頑健な σ・予測区間・正規分位点）
//! - [`utils`] `forecast_utils.py` のうち `clamp`・`safe_float`・`clip_text`（と Python の `float()` の読み方）
//! - [`pymath`] Python の float の振る舞い（`round`・f-string・`sum`・`fsum`・`median`・`pstdev`・`math`・`**`）
//! - [`exact`] `pstdev` の正確な計算に使う多倍長の整数
//! - [`value`] 返す辞書（鍵の並びは Python の dict のとおり。NaN・無限大も持てる）

pub mod exact;
pub mod models;
pub mod pymath;
pub mod series;
pub mod utils;
pub mod value;

pub use models::{
    DailyPoint, DriverRow, ForecastConfig, MODEL_VARIANT, MetalForecast, MetalInputs,
    ReturnsByDate, daily_trend, daily_volatility, extract_prices, forecast_for_metal,
};
pub use series::IntervalMethod;
pub use value::PyValue;
