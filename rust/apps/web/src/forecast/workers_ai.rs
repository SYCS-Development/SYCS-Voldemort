//! 予測の AI を、Groq の先に Cloudflare Workers AI へ尋ねる。
//!
//! - 金属ごとの判定（[`ForecastAi::signal`]）は、判定専用のモデル Clef 2。材料は Groq に渡すものと同じで、向きを
//!   5 段階で答えさせる。段階の平均をスコアに、答えの確かさを確信度にする。文章は書けないので、理由の欄には確からしさを
//!   並べる
//! - 「予測の根拠」の要約（[`ForecastAi::summaries`]）は、文章のモデル。指示は Groq に渡すものと同じ
//!
//! どちらも、使えなければ `None` を返す（呼ぶ側が Groq に尋ね直す）。

use std::sync::Arc;
use std::time::Duration;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use sycs_core::env::Env;
use sycs_core::metrics::Reporter;
use sycs_core::workers_ai::{
    DECISION_MODEL, TEXT_MODEL, WorkersAi, WorkersAiConfig, WorkersAiError, Writing, decision_body,
};
use tracing::{info, warn};

use super::pyjson::{self, PyJson};
use super::pymath::py_round;
use super::signals::{
    FxSignal, HistoryByMetal, LlmSignal, NewsSignal, SUMMARY_TEMPERATURE, SignalsConfig,
    accepted_summaries, llm_inputs, summary_question,
};
use super::utils::clamp;
use crate::errors::Crash;
use crate::metals::METALS;

/// 判定に使うモデルを決める環境変数（Clef のモデルだけが使える）。
pub const MODEL_ENV: &str = "FORECAST_WORKERS_AI_MODEL";
/// 要約に使うモデルを決める環境変数。
pub const SUMMARY_MODEL_ENV: &str = "FORECAST_SUMMARY_WORKERS_AI_MODEL";
/// 判定の出どころの名前（画面と表に残る）。
pub const SOURCE: &str = "Workers AI";
/// Web が名乗る送り手の名前。
const USER_AGENT: &str = "sycs-web (workers-ai)";

/// 向きの段階（0 から数える。真ん中の 2 が「どちらとも言えない」）。
const LEVELS: [&str; 5] = [
    "Strongly bearish: the inputs clearly and consistently point to a falling price",
    "Bearish: the inputs lean towards a falling price",
    "Neutral: mixed, weak, or missing evidence",
    "Bullish: the inputs lean towards a rising price",
    "Strongly bullish: the inputs clearly and consistently point to a rising price",
];
/// 真ん中の段階。
const MIDDLE: f64 = 2.0;

/// 金属ごとの問い。
fn questions() -> Value {
    let questions: Map<String, Value> = METALS
        .iter()
        .map(|metal| {
            let key = metal.key;
            let instructions = format!(
                "As a conservative analyst, rate the direction of the {key} price (JPY per gram) \
                 over the next 7 days, using only metals.{key} and fx in the state. If \
                 recent_forecast_mean_abs_error_pct is high, stay closer to neutral."
            );
            let question =
                json!({"type": "score", "instructions": instructions, "criteria": LEVELS});
            (key.to_string(), question)
        })
        .collect();
    Value::Object(questions)
}

/// Clef 2 の答えを判定にする（スコアは -1〜1、確信度は 0〜1）。金属が 1 つでも読めなければ `None`。
pub fn signal_of(result: &Value, model: &str) -> Option<LlmSignal> {
    let mut signal = LlmSignal::empty(model, "");
    signal.available = true;
    signal.source = SOURCE.to_string();
    for metal in METALS {
        let answer = &result["answers"][metal.key];
        let level = answer["score"].as_f64()?;
        let confidence = answer["confidence"].as_f64()?;
        let percent = |levels: &[&str]| -> Option<f64> {
            levels
                .iter()
                .map(|level| answer["probabilities"][*level].as_f64())
                .sum::<Option<f64>>()
                .map(|sum| sum * 100.0)
        };
        let rationale = format!(
            "下げ寄り {:.0}%・どちらとも言えない {:.0}%・上げ寄り {:.0}%",
            percent(&["0", "1"])?,
            percent(&["2"])?,
            percent(&["3", "4"])?,
        );
        let key = metal.key.to_string();
        let score = clamp(level / MIDDLE - 1.0, -1.0, 1.0);
        signal.scores.insert(key.clone(), py_round(score, 4));
        signal
            .confidences
            .insert(key.clone(), py_round(clamp(confidence, 0.0, 1.0), 4));
        signal.rationales.insert(key, rationale);
    }
    Some(signal)
}

/// 秒数の設定を長さにする。
fn seconds(value: i64) -> Duration {
    Duration::from_secs(u64::try_from(value).unwrap_or(20))
}

/// 予測が使う Workers AI。
pub struct ForecastAi {
    ai: WorkersAi,
    model: String,
    summary_model: String,
}

impl ForecastAi {
    /// 作る（モデルは既定）。
    pub fn new(ai: WorkersAi) -> Self {
        Self {
            ai,
            model: DECISION_MODEL.to_string(),
            summary_model: TEXT_MODEL.to_string(),
        }
    }

    /// 環境変数から作る（トークンとアカウント ID がそろっていなければ `None`）。
    pub fn from_env(env: &Env, reporter: Arc<Reporter>) -> Option<Self> {
        let config = WorkersAiConfig::from_env(env)?;
        let ai = WorkersAi::with_user_agent(config, USER_AGENT).with_reporter(reporter);
        Some(Self {
            ai,
            model: env.string(MODEL_ENV, DECISION_MODEL),
            summary_model: env.string(SUMMARY_MODEL_ENV, TEXT_MODEL),
        })
    }

    /// 金属ごとの判定（材料は [`super::signals::fetch_llm_signal`] と同じ）。
    pub async fn signal(
        &self,
        config: &SignalsConfig,
        history: &HistoryByMetal,
        fx: &FxSignal,
        news: &NewsSignal,
        recent_accuracy: &IndexMap<String, f64>,
    ) -> Result<Option<LlmSignal>, Crash> {
        if !config.llm_enabled {
            return Ok(None);
        }
        let state = pyjson::to_value(&llm_inputs(history, fx, news, recent_accuracy)?)?;
        let body = decision_body(&self.model, state, questions());
        let timeout = seconds(config.llm_timeout_seconds);
        let result = match self.ai.run(&self.model, timeout, &body).await {
            Ok(result) => result,
            // 使い切ったことは、止めたときに 1 回ログに出してある。
            Err(WorkersAiError::Held) => return Ok(None),
            Err(e) => {
                warn!("Workers AI の予測の判定に失敗しました（Groq に尋ねます）: {e}");
                return Ok(None);
            }
        };
        let signal = signal_of(&result, &self.model);
        match &signal {
            Some(signal) => {
                let scores: Vec<String> = signal
                    .scores
                    .iter()
                    .map(|(metal, score)| {
                        format!(
                            "{metal}={score:+.2}（確信度 {:.2}）",
                            signal.confidences[metal]
                        )
                    })
                    .collect();
                info!("Workers AI に尋ねました 予測の判定 {}", scores.join(" "));
            }
            None => warn!(
                "Workers AI の予測の判定に失敗しました（Groq に尋ねます）: 応答に判定がありません"
            ),
        }
        Ok(signal)
    }

    /// 予測の根拠の要約（指示は [`super::signals::fetch_forecast_summaries`] と同じ）。
    pub async fn summaries(
        &self,
        config: &SignalsConfig,
        forecast: &PyJson,
    ) -> Result<Option<IndexMap<String, String>>, Crash> {
        if !config.summary_enabled {
            return Ok(None);
        }
        let Some(question) = summary_question(forecast)? else {
            return Ok(None);
        };
        let ask = Writing {
            model: &self.summary_model,
            timeout: seconds(config.summary_timeout_seconds),
            messages: json!([
                {"role": "system", "content": question.system},
                {"role": "user", "content": question.user},
            ]),
            temperature: SUMMARY_TEMPERATURE,
            max_tokens: Some(config.summary_max_completion_tokens),
            json: true,
        };
        let text = match self.ai.write(&ask).await {
            Ok(text) => text,
            Err(WorkersAiError::Held) => return Ok(None),
            Err(e) => {
                warn!("Workers AI の予測の要約に失敗しました（Groq に尋ねます）: {e}");
                return Ok(None);
            }
        };
        let summaries = pyjson::extract_first_json_object(&text)?
            .map(|parsed| accepted_summaries(&parsed, &question.directions))
            .filter(|summaries| summaries.values().any(|text| !text.is_empty()));
        if summaries.is_none() {
            warn!(
                "Workers AI の予測の要約に失敗しました（Groq に尋ねます）: 応答に使える要約がありません"
            );
        }
        Ok(summaries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 本物の Clef 2 と同じ形の答え（2026-12-22 に受けたもの）。
    fn answer(score: f64, probabilities: [f64; 5]) -> Value {
        let [a, b, c, d, e] = probabilities;
        json!({
            "type": "score",
            "score": score,
            "probabilities": {"0": a, "1": b, "2": c, "3": d, "4": e},
            "confidence": 0.3251,
        })
    }

    /// 段階の平均が -1〜1 のスコアになること。理由の欄には確からしさが並ぶこと。
    #[test]
    fn the_levels_become_scores() {
        let result = json!({"answers": {
            "gold": answer(1.598, [0.02, 0.40, 0.54, 0.03, 0.01]),
            "silver": answer(0.0, [1.0, 0.0, 0.0, 0.0, 0.0]),
            "platinum": answer(4.0, [0.0, 0.0, 0.0, 0.25, 0.75]),
        }});
        let signal = signal_of(&result, "@cf/cloudflare/clef-2").unwrap();
        assert!(signal.available);
        assert_eq!(signal.source, "Workers AI");
        assert_eq!(signal.model, "@cf/cloudflare/clef-2");
        assert_eq!(signal.scores["gold"], -0.201);
        assert_eq!(signal.scores["silver"], -1.0);
        assert_eq!(signal.scores["platinum"], 1.0);
        assert_eq!(signal.confidences["gold"], 0.3251);
        assert_eq!(
            signal.rationales["gold"],
            "下げ寄り 42%・どちらとも言えない 54%・上げ寄り 4%"
        );
    }

    /// 金属が 1 つでも欠けた答えは使わないこと（欠けた金属が 0 のまま残ると、材料があったように見える）。
    #[test]
    fn an_incomplete_answer_is_not_used() {
        let result = json!({"answers": {
            "gold": answer(2.0, [0.0, 0.0, 1.0, 0.0, 0.0]),
            "silver": answer(2.0, [0.0, 0.0, 1.0, 0.0, 0.0]),
        }});
        assert_eq!(signal_of(&result, "m"), None);
        assert_eq!(signal_of(&json!({"response": "x"}), "m"), None);
    }

    /// 問いは金属ごとに 1 つで、見る場所の名前が材料の鍵と合うこと。
    #[test]
    fn every_metal_has_its_own_question() {
        let questions = questions();
        assert_eq!(questions.as_object().unwrap().len(), METALS.len());
        for metal in METALS {
            let question = &questions[metal.key];
            assert_eq!(question["type"], "score");
            assert_eq!(question["criteria"].as_array().unwrap().len(), 5);
            let text = question["instructions"].as_str().unwrap();
            assert!(
                text.contains(&format!("metals.{} and fx", metal.key)),
                "{text}"
            );
        }
    }
}
