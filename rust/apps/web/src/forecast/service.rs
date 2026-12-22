//! 予測を作り直す。Python の `webapp/forecast_service.py` の `build_weekly_forecast`・`refresh_weekly_forecast_cache`
//! （と `_gather_signals`・`_forecast_all_metals`・`_fill_summaries`・`_live_signals_payload`）、`webapp/app.py` の
//! `reconcile_forecast_accuracy_job` の中身（W3-6。計画の 5.）。
//!
//! W3-5 の定期の仕事の口 [`Forecasts`] の本物（[`WeeklyForecasts`]）。再試行と予測のキャッシュの捨て方は、呼ぶ側
//! （`jobs::Jobs`）がする。
//!
//! 作る順（Python と同じ）: 履歴（140 日。今日は JST）→ 直近の精度 → 為替とニュースを同時に → それを材料に AI の判定
//! → 金属ごとに予測（W3-4 の [`forecast_for_metal`]）→ 1 つも作れなければ `RuntimeError` → 要約 → 形にする。保存
//! （[`store_weekly_forecast`]）が落ちれば作り直しは失敗、答え合わせの控え（[`record_forecast_snapshot`]）が落ちても
//! ログに残すだけ（Python のまま）。
//!
//! Python に無いもの: 材料の重みを過去の実績から決め、使った材料を残す（[`super::learning`]）。

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, FixedOffset, NaiveDate, Timelike};
use indexmap::IndexMap;
use serde_json::{Value, json};
use sqlx::PgPool;
use sycs_core::env::Env;
use sycs_core::groq::{Groq, GroqConfig};
use sycs_core::metrics::Reporter;
use tracing::{error, info};

use super::learning::{self, Learned, Record};
use super::models::{
    ForecastConfig, MODEL_VARIANT, MetalForecast, MetalInputs, PerSignal, ReturnsByDate,
    forecast_for_metal,
};
use super::pyjson::{self, PyJson};
use super::pymath::{format_fixed, format_percent};
use super::signals::{
    BROWSER_USER_AGENT, FxSignal, GroqChat, HistoryByMetal, JsonChat, LlmSignal, NewsSignal,
    SignalsConfig, fetch_forecast_summaries, fetch_llm_signal, fetch_news_signals,
    fetch_usdjpy_signal, float_dict, llm_inputs,
};
use super::store::{
    LOOKBACK_DAYS, RECONCILE_MAX_ROWS, RecentAccuracy, StoreDefaults, load_recent_forecast_error,
    load_stored_weekly_forecast, reconcile_forecast_accuracy, record_forecast_snapshot,
    store_weekly_forecast,
};
use super::workers_ai::ForecastAi;
use crate::clock::{Clock, jst};
use crate::dates::iso;
use crate::jobs::{Forecasts, JobError, JobFuture};
use crate::metals::METALS;
use crate::store::History;
use crate::store_pg::PgPriceStore;

/// 予測を 1 つも作れなかったときの文。
pub const NO_HISTORY: &str = "予測に必要な価格履歴データがありません。";
/// Web が Groq に名乗る送り手の名前（Bot・管理画面の名前と分ける）。
pub const WEB_GROQ_USER_AGENT: &str = "sycs-web (groq)";

/// 予測の設定（材料・計算の係数・履歴の長さ）。
#[derive(Clone, Debug, PartialEq)]
pub struct ForecastSettings {
    /// 材料（`webapp/forecast_signals.py` の定数）。
    pub signals: SignalsConfig,
    /// 計算の係数（W3-4 の `ForecastConfig`）。
    pub model: ForecastConfig,
    /// `FORECAST_HISTORY_WINDOW_MIN_DAYS`（既定 120・下限 45）。
    pub history_window_min_days: i64,
    /// `FORECAST_LEARN_WEIGHTS`（既定 true）。材料の重みを過去の実績から決めるか。
    pub learn_weights: bool,
}

impl ForecastSettings {
    /// 環境変数の引き方から読む。
    pub fn from_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String> + Clone + Send + Sync + 'static,
    {
        let env = Env::from_fn(lookup.clone());
        Self {
            signals: SignalsConfig::from_lookup(lookup),
            model: ForecastConfig::from_env(&env),
            history_window_min_days: env.int(
                "FORECAST_HISTORY_WINDOW_MIN_DAYS",
                120,
                Some(45),
                None,
            ),
            learn_weights: env.boolean("FORECAST_LEARN_WEIGHTS", true),
        }
    }

    /// このプロセスの環境変数から読む。
    pub fn from_process() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// 保存と読み出しの既定（区間の確率・傾きの上限・モデルの名前）。
    pub fn defaults(&self) -> StoreDefaults {
        StoreDefaults::new(&self.model, &self.signals)
    }
}

/// いまの JST（マイクロ秒まで。Python の `datetime.now(JST)`）。
fn now_jst(clock: &dyn Clock) -> DateTime<FixedOffset> {
    let now = clock.now().with_timezone(&jst());
    let nanos = now.nanosecond();
    now.with_nanosecond(nanos - nanos % 1_000).unwrap_or(now)
}

/// Python の `datetime.isoformat()`（マイクロ秒が 0 でなければ `.ffffff`）。
fn isoformat(time: &DateTime<FixedOffset>) -> String {
    let micros = time.nanosecond() / 1_000;
    let fraction = if micros > 0 {
        format!(".{micros:06}")
    } else {
        String::new()
    };
    format!(
        "{}{fraction}{}",
        time.format("%Y-%m-%dT%H:%M:%S"),
        time.format("%:z")
    )
}

/// `load_history` の答えを、予測が読む辞書の並びにする（`{"date", "price_per_gram", "delta_from_previous"}`）。
fn history_dicts(history: &History) -> HistoryByMetal {
    history
        .iter()
        .map(|(metal, points)| {
            let points = points
                .iter()
                .map(|point| {
                    json!({
                        "date": iso(point.date),
                        "price_per_gram": point.price_per_gram,
                        "delta_from_previous": point.delta_from_previous,
                    })
                })
                .collect();
            (metal.clone(), points)
        })
        .collect()
}

/// 作った予測と、材料を残すのに要るもの。
struct Built {
    payload: PyJson,
    as_of: NaiveDate,
    generated_at: String,
    history: HistoryByMetal,
    accuracy: RecentAccuracy,
    gathered: Gathered,
    /// 金属ごとの重み（重みを使わなければ空）。
    weights: Weights,
    made: Vec<(&'static str, MetalForecast)>,
}

/// 金属 → 材料の重み。
type Weights = IndexMap<&'static str, PerSignal>;

/// 集めた材料（為替・ニュース・AI の判定）。
struct Gathered {
    fx: FxSignal,
    news: NewsSignal,
    llm: LlmSignal,
}

/// `_live_signals_payload(...)`（payload の signals。保存したものを読み直す形と同じ並び）。
fn live_signals_payload(
    gathered: &Gathered,
    accuracy: &RecentAccuracy,
    model: &ForecastConfig,
) -> PyJson {
    let Gathered { fx, news, llm } = gathered;
    let accuracy_py = accuracy.to_py();
    let pick = |key: &str| accuracy_py.get(key).cloned().unwrap_or(PyJson::None);
    PyJson::dict(vec![
        (
            "usd_jpy",
            PyJson::dict(vec![
                ("available", PyJson::Bool(fx.available)),
                ("source", PyJson::text(fx.source.clone())),
                ("latest", PyJson::optional_float(fx.latest)),
                ("weekly_change_pct", PyJson::Float(fx.weekly_change_pct)),
            ]),
        ),
        // news・llm の鍵の並びは、それぞれの to_py が Python の `_live_signals_payload` と同じ。
        ("news", news.to_py()),
        ("llm", llm.to_py()),
        (
            "interval",
            PyJson::dict(vec![
                ("prob", PyJson::Float(model.interval_prob)),
                (
                    "tilt_max_pct_per_day",
                    PyJson::Float(model.tilt_max_per_day * 100.0),
                ),
            ]),
        ),
        (
            "accuracy",
            PyJson::dict(vec![
                (
                    "available",
                    PyJson::Bool(
                        !accuracy.mean_abs_error_pct.is_empty() || !accuracy.coverage.is_empty(),
                    ),
                ),
                ("lookback_days", PyJson::Int(accuracy.lookback_days)),
                (
                    "mean_abs_error_pct",
                    float_dict(&accuracy.mean_abs_error_pct),
                ),
                (
                    "baseline_mean_abs_error_pct",
                    pick("baseline_mean_abs_error_pct"),
                ),
                ("tilt_effect", pick("tilt_effect")),
                ("coverage", float_dict(&accuracy.coverage)),
            ]),
        ),
    ])
}

/// 予測を作り直す口の本物（Postgres・Frankfurter・Google News・Workers AI・Groq）。
pub struct WeeklyForecasts {
    pool: PgPool,
    clock: Arc<dyn Clock>,
    /// Groq（`chat`）の先に尋ねる Workers AI（設定が無ければ使わない）。
    workers_ai: Option<ForecastAi>,
    chat: Arc<dyn JsonChat>,
    http: reqwest::Client,
    settings: ForecastSettings,
    defaults: StoreDefaults,
}

impl std::fmt::Debug for WeeklyForecasts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WeeklyForecasts")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl WeeklyForecasts {
    /// 作る（為替とニュースの HTTP は、Python の `_gather_signals` の aiohttp と同じ送り手の名前と上限: 全体
    /// max(AI の秒数 + 10, 30) 秒・接続 8 秒）。
    pub fn new(
        pool: PgPool,
        clock: Arc<dyn Clock>,
        chat: Arc<dyn JsonChat>,
        settings: ForecastSettings,
    ) -> Self {
        let total = (settings.signals.llm_timeout_seconds + 10).max(30);
        let http = reqwest::Client::builder()
            .user_agent(BROWSER_USER_AGENT)
            .timeout(Duration::from_secs(u64::try_from(total).unwrap_or(30)))
            .connect_timeout(Duration::from_secs(8))
            .build()
            .unwrap_or_default();
        let defaults = settings.defaults();
        Self {
            pool,
            clock,
            workers_ai: None,
            chat,
            http,
            settings,
            defaults,
        }
    }

    /// Groq の先に尋ねる Workers AI を渡す（`None` なら Groq だけ）。
    #[must_use]
    pub fn with_workers_ai(mut self, workers_ai: Option<ForecastAi>) -> Self {
        self.workers_ai = workers_ai;
        self
    }

    /// このプロセスの環境変数から作る（Workers AI は `WORKERS_AI_*`、Groq は `GROQ_*`。どちらの鍵も無ければ AI の判定と
    /// 要約は使わない）。`reporter` には Workers AI を呼んだ回数を数える。
    pub fn from_process(pool: PgPool, clock: Arc<dyn Clock>, reporter: Arc<Reporter>) -> Self {
        let env = Env::from_process();
        let groq = Groq::with_user_agent(GroqConfig::from_env(&env), WEB_GROQ_USER_AGENT);
        let chat: Arc<dyn JsonChat> = Arc::new(GroqChat::new(Arc::new(groq)));
        Self::new(pool, clock, chat, ForecastSettings::from_process())
            .with_workers_ai(ForecastAi::from_env(&env, reporter))
    }

    /// 設定。
    pub fn settings(&self) -> &ForecastSettings {
        &self.settings
    }

    /// `_gather_signals(history_by_metal, mae_by_metal)`（為替とニュースを同時に取り、そのあとで AI の判定）。
    async fn gather_signals(
        &self,
        history: &HistoryByMetal,
        mae_by_metal: &IndexMap<String, f64>,
    ) -> Result<Gathered, JobError> {
        let signals = &self.settings.signals;
        let today_utc = self.clock.now().date_naive();
        let (fx, news) = tokio::join!(
            fetch_usdjpy_signal(&self.http, &signals.fx_base_url, today_utc),
            fetch_news_signals(&self.http, &signals.news_url_template),
        );
        let fx = fx?;
        let first = match &self.workers_ai {
            Some(ai) => {
                ai.signal(signals, history, &fx, &news, mae_by_metal)
                    .await?
            }
            None => None,
        };
        let llm = match first {
            Some(llm) => llm,
            None => {
                fetch_llm_signal(
                    self.chat.as_ref(),
                    signals,
                    history,
                    &fx,
                    &news,
                    mae_by_metal,
                )
                .await?
            }
        };
        Ok(Gathered { fx, news, llm })
    }

    /// 過去の実績から決めた、金属ごとの重み（使わない設定なら空）。読めない間は、当たるか分からない材料で傾けない。
    async fn weights(&self, today: NaiveDate) -> Weights {
        if !self.settings.learn_weights {
            return Weights::new();
        }
        let tilt_max = self.settings.model.tilt_max_per_day;
        let learned = match learning::load_weights(&self.pool, today, tilt_max).await {
            Ok(learned) => learned,
            Err(e) => {
                error!("予測の実績を DB から読めなかった（材料で傾けずに予測を作る）: {e}");
                return METALS
                    .iter()
                    .map(|metal| (metal.key, PerSignal::all(0.0)))
                    .collect();
            }
        };
        for (metal, Learned { weights, days }) in &learned {
            info!(
                "予測の材料の重みを実績から決めました {metal} 為替={:.2} ニュース={:.2} AI={:.2}（答えの出た {days} 日分）",
                weights.fx, weights.news, weights.llm
            );
        }
        learned
            .into_iter()
            .map(|(metal, learned)| (metal, learned.weights))
            .collect()
    }

    /// `_forecast_all_metals(...)`（作れた金属だけ。並びは金属の表の順）。
    fn forecast_all_metals(
        &self,
        history: &HistoryByMetal,
        horizon_days: i64,
        today: NaiveDate,
        gathered: &Gathered,
        accuracy: &RecentAccuracy,
        weights: &Weights,
    ) -> Result<Vec<(&'static str, MetalForecast)>, JobError> {
        let Gathered { fx, news, llm } = gathered;
        // {str(key): safe_float(value) or 0.0}（有限でない・0 は 0.0）。
        let fx_returns: ReturnsByDate = fx
            .daily_returns_by_date
            .iter()
            .map(|(date, value)| {
                let value = if value.is_finite() && *value != 0.0 {
                    *value
                } else {
                    0.0
                };
                (date.clone(), value)
            })
            .collect();
        let mut forecast = Vec::new();
        for metal in METALS {
            let key = metal.key;
            let input = MetalInputs {
                metal_key: key,
                history_items: history.get(key).map_or(&[][..], Vec::as_slice),
                horizon_days,
                today,
                fx_daily_factor: fx.daily_factor,
                news_score: news.sentiment.get(key).copied().unwrap_or(0.0),
                article_count: news.article_counts.get(key).copied().unwrap_or(0),
                fx_available: fx.available,
                llm_score: llm.scores.get(key).copied().unwrap_or(0.0),
                llm_confidence: llm.confidences.get(key).copied().unwrap_or(0.0),
                llm_rationale: llm.rationales.get(key).map_or("", String::as_str),
                llm_available: llm.available,
                fx_returns_by_date: &fx_returns,
                recent_mae_pct: accuracy.mean_abs_error_pct.get(key).copied(),
                recent_coverage: accuracy.coverage.get(key).copied(),
                tilt_effect: accuracy.tilt_effect.get(key),
                weights: weights.get(key).copied(),
            };
            if let Some(made) = forecast_for_metal(&input, &self.settings.model)? {
                forecast.push((key, made));
            }
        }
        Ok(forecast)
    }

    /// `build_weekly_forecast(session, horizon_days=…)`（材料を集めて金属ごとに新しく計算する。保存は別）。
    async fn build_weekly_forecast(&self, horizon_days: i64) -> Result<Built, JobError> {
        let window = self.settings.history_window_min_days.max(horizon_days * 20);
        let today = self.clock.today_jst();
        let history = PgPriceStore::new(self.pool.clone())
            .history(window, today)
            .await?;
        let history = history_dicts(&history);
        let accuracy = load_recent_forecast_error(&self.pool, today, LOOKBACK_DAYS).await?;
        let gathered = self
            .gather_signals(&history, &accuracy.mean_abs_error_pct)
            .await?;
        let now = now_jst(self.clock.as_ref());
        let as_of = now.date_naive();
        let weights = self.weights(as_of).await;
        let made = self.forecast_all_metals(
            &history,
            horizon_days,
            as_of,
            &gathered,
            &accuracy,
            &weights,
        )?;
        if made.is_empty() {
            return Err(JobError::new("RuntimeError", NO_HISTORY));
        }
        let mut forecast = PyJson::Dict(Vec::new());
        for (key, made) in &made {
            forecast.set(key, pyjson::from_py(&made.to_py()));
        }
        // _fill_summaries: 予測のある金属にだけ、空でない要約を入れる。
        let signals = &self.settings.signals;
        let first = match &self.workers_ai {
            Some(ai) => ai.summaries(signals, &forecast).await?,
            None => None,
        };
        let summaries = match first {
            Some(summaries) => summaries,
            None => fetch_forecast_summaries(self.chat.as_ref(), signals, &forecast).await?,
        };
        for (metal, text) in summaries {
            if !text.is_empty()
                && let Some(item) = forecast.get_mut(&metal)
            {
                item.set("summary", PyJson::text(text));
            }
        }
        let description = format!(
            "現在価格を中心に、過去の7日変動分布から求めた{}予測区間を示すモデル。\
             USD/JPY・ニュース・AI判定は中心をわずかに傾けるだけに留める。",
            format_percent(self.settings.model.interval_prob, 0)
        );
        let generated_at = isoformat(&now);
        let payload = PyJson::dict(vec![
            ("timezone", PyJson::text("Asia/Tokyo")),
            ("as_of_date", PyJson::text(iso(as_of))),
            ("generated_at", PyJson::text(generated_at.clone())),
            ("horizon_days", PyJson::Int(horizon_days)),
            (
                "model",
                PyJson::dict(vec![
                    ("name", PyJson::text(MODEL_VARIANT)),
                    ("description", PyJson::text(description)),
                ]),
            ),
            (
                "signals",
                live_signals_payload(&gathered, &accuracy, &self.settings.model),
            ),
            ("forecast", forecast),
        ]);
        Ok(Built {
            payload,
            as_of,
            generated_at,
            history,
            accuracy,
            gathered,
            weights,
            made,
        })
    }

    /// 使った材料を残す（次からの重みを決めるのに使う）。
    async fn record_signals(&self, built: &Built) -> Result<(), JobError> {
        let Gathered { fx, news, llm } = &built.gathered;
        let errors = &built.accuracy.mean_abs_error_pct;
        let seen = pyjson::to_value(&llm_inputs(&built.history, fx, news, errors)?)?;
        let records: Vec<Record> = built
            .made
            .iter()
            .map(|&(metal_key, ref made)| Record {
                metal_key,
                start_price: made.start_price_per_gram,
                parts: made.signals,
                weights: built
                    .weights
                    .get(metal_key)
                    .copied()
                    .unwrap_or(PerSignal::all(1.0)),
                tilt_pct_per_day: made.implied_daily_return_pct,
                inputs: json!({
                    "fx": seen["fx"],
                    "fx_beta": made.fx_beta,
                    "metal": seen["metals"][metal_key],
                    "daily_sigma_pct": made.daily_sigma_pct,
                    "llm": {
                        "available": llm.available,
                        "source": llm.source,
                        "model": llm.model,
                        "score": llm.scores.get(metal_key),
                        "confidence": llm.confidences.get(metal_key),
                        "rationale": llm.rationales.get(metal_key),
                    },
                }),
            })
            .collect();
        learning::record(&self.pool, built.as_of, &built.generated_at, &records).await
    }

    /// `refresh_weekly_forecast_cache(session, horizon_days=…)`（作る → 保存 → 答え合わせの控え。控えの失敗はログだけ）。
    pub async fn refresh_weekly_forecast_cache(
        &self,
        horizon_days: i64,
    ) -> Result<PyJson, JobError> {
        let built = self.build_weekly_forecast(horizon_days).await?;
        store_weekly_forecast(
            &self.pool,
            &built.payload,
            horizon_days,
            self.clock.as_ref(),
            &self.defaults,
        )
        .await?;
        if let Err(e) = record_forecast_snapshot(&self.pool, &built.payload).await {
            // 精度の記録の失敗は、予測の配信そのものの失敗にしない（Python の logger.exception）。
            error!("予測精度の記録を DB に書けなかった（予測はそのまま返す）: {e}");
        }
        if let Err(e) = self.record_signals(&built).await {
            error!("予測の材料を DB に残せなかった（予測はそのまま返す）: {e}");
        }
        Ok(built.payload)
    }

    /// `reconcile_forecast_accuracy_job` の中身（答え合わせ → 数のログ → 傾きの実績のログ）。
    pub async fn reconcile_forecast_accuracy_job(&self) -> Result<(), JobError> {
        let today = self.clock.today_jst();
        let stats = reconcile_forecast_accuracy(&self.pool, today, RECONCILE_MAX_ROWS).await?;
        info!(
            "予測精度の答え合わせを実行した。checked={} matched={} unmatched={}",
            stats.checked, stats.matched, stats.unmatched
        );
        let accuracy = load_recent_forecast_error(&self.pool, today, LOOKBACK_DAYS).await?;
        for (metal, effect) in &accuracy.tilt_effect {
            let number = |key: &str| effect.get(key).and_then(Value::as_f64).unwrap_or(0.0);
            let samples = effect
                .get("samples")
                .map_or_else(|| "0".to_string(), Value::to_string);
            info!(
                "シグナル有効性 metal={metal} 予測MAE={}% 何もしない場合={}% 改善={}% (n={samples})",
                format_fixed(number("model_mae_pct"), 3, false),
                format_fixed(number("baseline_mae_pct"), 3, false),
                format_fixed(number("improvement_pct"), 1, true),
            );
        }
        Ok(())
    }
}

impl Forecasts for WeeklyForecasts {
    fn load_stored(&self, days: u32) -> JobFuture<'_, Option<Value>> {
        Box::pin(async move {
            let stored =
                load_stored_weekly_forecast(&self.pool, i64::from(days), &self.defaults).await?;
            match stored {
                Some(payload) => Ok(Some(pyjson::to_value(&payload)?)),
                None => Ok(None),
            }
        })
    }

    fn refresh(&self, horizon_days: u32) -> JobFuture<'_, ()> {
        Box::pin(async move {
            self.refresh_weekly_forecast_cache(i64::from(horizon_days))
                .await
                .map(|_| ())
        })
    }

    fn reconcile(&self) -> JobFuture<'_, ()> {
        Box::pin(self.reconcile_forecast_accuracy_job())
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::clock::FixedClock;

    /// 生成の時刻は JST のマイクロ秒まで（0 なら書かない）。Python の isoformat と同じ形。
    #[test]
    fn generated_at_is_written_like_isoformat() {
        let at = |text: &str| FixedClock {
            now: DateTime::parse_from_rfc3339(text)
                .unwrap()
                .with_timezone(&Utc),
            monotonic: 0.0,
        };
        let clock = at("2026-11-29T21:05:00.1234567Z");
        assert_eq!(
            isoformat(&now_jst(&clock)),
            "2026-11-30T06:05:00.123456+09:00"
        );
        let whole = at("2026-11-29T15:00:00Z");
        assert_eq!(isoformat(&now_jst(&whole)), "2026-11-30T00:00:00+09:00");
    }

    /// 設定の既定（履歴の長さの下限は 45、既定は 120。区間の説明の % は 80%）。
    #[test]
    fn settings_follow_forecast_service() {
        let defaults = ForecastSettings::from_lookup(|_| None);
        assert_eq!(defaults.history_window_min_days, 120);
        assert_eq!(format_percent(defaults.model.interval_prob, 0), "80%");
        let low = ForecastSettings::from_lookup(|key| {
            (key == "FORECAST_HISTORY_WINDOW_MIN_DAYS").then(|| "10".to_string())
        });
        assert_eq!(low.history_window_min_days, 45);
        let store = defaults.defaults();
        assert_eq!(store.tilt_max_pct_per_day, 0.0015 * 100.0);
    }
}
