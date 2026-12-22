//! 予測の判定と要約を Workers AI に尋ねる口（`sycs_webapp::forecast::workers_ai`）を、偽物に当てて確かめる。
//!
//! Groq との順番は、作り直しの通し（`forecast_e2e_golden.rs` の `workers_ai_is_asked_before_groq`）が見る。

mod forecast_support;

use indexmap::IndexMap;
use serde_json::{Value, json};
use sycs_webapp::forecast::pyjson::{self, PyJson};
use sycs_webapp::forecast::signals::{
    FxSignal, HistoryByMetal, NewsSignal, SignalsConfig, llm_inputs, summary_question,
};

use forecast_support::{ACCOUNT, FakeRemote, decided, workers_reply, written};

/// 既定の設定。
fn config() -> SignalsConfig {
    SignalsConfig::from_lookup(|_| None)
}

/// 金は上がる向き、銀はどちらとも言えない予測。
fn forecast() -> PyJson {
    let item = |lower: f64, upper: f64| {
        json!({
            "drivers": ["ニュース感応: +0.080%/日"],
            "projected_lower_change_pct": lower,
            "projected_upper_change_pct": upper,
            "interval_prob": 0.8,
            "confidence": 0.7,
        })
    };
    pyjson::from_value(&json!({"gold": item(0.8, 5.2), "silver": item(-3.0, 3.1)}))
}

/// 要約の答え。
fn summarised(gold: &str, silver: &str) -> Value {
    written(&json!({"summaries": {"gold": gold, "silver": silver}}).to_string())
}

/// 判定は判断のモデルに、Groq に渡すのと同じ材料で尋ねること。
#[tokio::test]
async fn the_signal_comes_from_the_decision_model() {
    let fake = FakeRemote::start().await;
    fake.script(json!({"workers": {"signal": decided(2.5, 0.5084)}}));
    let (history, fx) = (HistoryByMetal::new(), FxSignal::empty());
    let (news, accuracy) = (NewsSignal::empty(), IndexMap::new());
    let signal = fake
        .workers_ai()
        .signal(&config(), &history, &fx, &news, &accuracy)
        .await
        .unwrap()
        .unwrap();
    assert!(signal.available);
    assert_eq!(
        (signal.source.as_str(), signal.model.as_str()),
        ("Workers AI", "@cf/cloudflare/clef-2")
    );
    assert_eq!(signal.scores["silver"], 0.25);
    assert_eq!(signal.confidences["silver"], 0.5084);
    assert_eq!(
        signal.rationales["silver"],
        "下げ寄り 10%・どちらとも言えない 30%・上げ寄り 60%"
    );
    let records = fake.sorted_records();
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0]["target"],
        format!("/client/v4/accounts/{ACCOUNT}/ai/run/@cf/cloudflare/clef-2")
    );
    assert_eq!(records[0]["authorization"], "Bearer cf-token");
    let body = &records[0]["json"];
    assert_eq!(body["model"], "clef-2");
    let inputs = llm_inputs(&history, &fx, &news, &accuracy).unwrap();
    assert_eq!(body["state"], pyjson::to_value(&inputs).unwrap());
    assert_eq!(body["questions"].as_object().unwrap().len(), 3);
}

/// 要約は文章のモデルに、Groq に渡すのと同じ指示で書かせること。向きと矛盾する文は捨てること。
#[tokio::test]
async fn the_summaries_come_from_the_text_model() {
    let fake = FakeRemote::start().await;
    fake.script(json!({"workers": {"summary": summarised("値上がり方向です。", "下落します。")}}));
    let summaries = fake
        .workers_ai()
        .summaries(&config(), &forecast())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(summaries["gold"], "値上がり方向です。");
    assert_eq!(summaries["silver"], "");
    let records = fake.sorted_records();
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0]["target"],
        format!("/client/v4/accounts/{ACCOUNT}/ai/run/@cf/openai/gpt-oss-120b")
    );
    let body = &records[0]["json"];
    let question = summary_question(&forecast()).unwrap().unwrap();
    assert_eq!(body["messages"][0]["content"], question.system);
    assert_eq!(body["messages"][1]["content"], question.user);
    assert_eq!(body["response_format"], json!({"type": "json_object"}));
    assert_eq!(body["max_completion_tokens"], 3000);
}

/// 使えない答えは `None`（呼ぶ側が Groq に尋ね直す）。
#[tokio::test]
async fn an_unusable_answer_is_left_to_groq() {
    let fake = FakeRemote::start().await;
    let broken = json!({"status": 500, "content_type": "application/json", "body": "{}"});
    let steps = [
        (broken.clone(), broken),
        (
            workers_reply(&json!({"response": "?"})),
            written("要約できません。"),
        ),
        // どの金属の文も使えない（向きと矛盾する）。
        (
            workers_reply(&json!({"answers": {}})),
            summarised("下落します。", "上昇します。"),
        ),
    ];
    for (signal, summary) in steps {
        fake.script(json!({"workers": {"signal": signal, "summary": summary}}));
        let ai = fake.workers_ai();
        let (history, fx) = (HistoryByMetal::new(), FxSignal::empty());
        let answer = ai
            .signal(
                &config(),
                &history,
                &fx,
                &NewsSignal::empty(),
                &IndexMap::new(),
            )
            .await;
        assert_eq!(answer.unwrap(), None, "{signal}");
        let answer = ai.summaries(&config(), &forecast()).await;
        assert_eq!(answer.unwrap(), None, "{summary}");
        assert_eq!(fake.sorted_records().len(), 2);
    }
}

/// 切ってある・尋ねる金属が無いときは送らないこと。
#[tokio::test]
async fn nothing_is_sent_when_turned_off() {
    let fake = FakeRemote::start().await;
    let ai = fake.workers_ai();
    let empty = PyJson::Dict(Vec::new());
    assert_eq!(ai.summaries(&config(), &empty).await.unwrap(), None);
    let mut off = config();
    off.llm_enabled = false;
    off.summary_enabled = false;
    let (history, fx) = (HistoryByMetal::new(), FxSignal::empty());
    let signal = ai
        .signal(&off, &history, &fx, &NewsSignal::empty(), &IndexMap::new())
        .await;
    assert_eq!(signal.unwrap(), None);
    assert_eq!(ai.summaries(&off, &forecast()).await.unwrap(), None);
    assert!(fake.sorted_records().is_empty());
}
