//! 予測の材料の読み方とプロンプトの文字（`sycs_webapp::forecast::signals`・`pyjson`・`store::as_decimal`）が、本物の
//! Python の `webapp/forecast_signals.py`・`webapp/forecast_utils.py` と同じ答えを返すこと（W3-6。計画 5.6 の 2.）。
//!
//! 基準は `fixtures/forecast_signals/expected.json`（generate.py が本物の関数を、偽の Frankfurter・Google News と、
//! 差し替えた Groq の呼び出しで回した答え。例は cases.json）。為替とニュースは同じ答え方の偽物
//! （`forecast_support::FakeRemote`）に向けて取り、Groq は呼び出しを控える偽物（[`FakeChat`]）が答える。比べるのは、
//! 答え（Python の `json.dumps` と同じ書き方の文字。鍵の並び・小数の repr まで）、偽物に届いた要求のパスと問い合わせ、
//! Groq への呼び出し（秒数・モデル・プロンプトの文字そのもの・temperature・枠・推論の深さ）。
//!
//! ニュースの検索語は 2026-12-23 に Python の頃から変えたので、基準の要求の検索語は手で直してある。

mod forecast_support;

use std::sync::Mutex;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde_json::{Value, json};
use sycs_core::python_repr::repr_float;
use sycs_webapp::forecast::pyjson::{self, PyJson};
use sycs_webapp::forecast::signals::{
    self, ChatCall, ChatFuture, FxSignal, HistoryByMetal, JsonChat, NEWS_QUERY_BY_METAL,
    NewsSignal, SignalsConfig,
};
use sycs_webapp::forecast::store::as_decimal;

use forecast_support::{
    Differ, FakeRemote, apply_settings, dec, enc, error_json, float_map, read, text_of,
};

const FIXTURE: &str = "forecast_signals";

/// 呼び出しを Python の道具と同じ形で控え、例の answer を返す偽の Groq。
struct FakeChat {
    has_key: bool,
    answer: Value,
    calls: Mutex<Vec<Value>>,
}

impl FakeChat {
    fn new(case: &Value) -> Self {
        Self {
            has_key: case.get("has_key").and_then(Value::as_bool).unwrap_or(true),
            answer: case["answer"].clone(),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Value {
        Value::Array(self.calls.lock().unwrap().clone())
    }
}

impl JsonChat for FakeChat {
    fn has_key(&self) -> bool {
        self.has_key
    }

    fn complete(&self, call: ChatCall) -> ChatFuture<'_> {
        let messages: Vec<Value> = call
            .request
            .messages
            .iter()
            .map(|(role, content)| json!({"role": role, "content": content}))
            .collect();
        let temperature = call
            .request
            .temperature
            .map_or(Value::Null, |t| json!({"$float": repr_float(t)}));
        self.calls.lock().unwrap().push(json!({
            "timeout": {"$float": repr_float(call.timeout_seconds)},
            "bucket": call.bucket,
            "model": call.request.model,
            "messages": messages,
            "temperature": temperature,
            "max_completion_tokens": call.request.max_completion_tokens,
            "reasoning_effort": call.request.reasoning_effort,
        }));
        let answer = match self.answer.get("raise") {
            Some(message) => Err(message.as_str().unwrap().to_string()),
            None => Ok((
                self.answer
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                self.answer
                    .get("finish_reason")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            )),
        };
        Box::pin(async move { answer })
    }
}

/// 例の値（辞書）の小数（Python の `float(x)`）。
fn float_of(value: Option<&PyJson>) -> Option<f64> {
    value.and_then(|value| pyjson::py_float(value).unwrap())
}

/// 例の為替の材料（辞書）を、型にする（`fetch_llm_signal` が読む鍵だけ）。
fn fx_of(value: &PyJson) -> FxSignal {
    let mut fx = FxSignal::empty();
    fx.available = value.get("available").is_some_and(PyJson::truthy);
    fx.latest = float_of(value.get("latest"));
    fx.weekly_change_pct = float_of(value.get("weekly_change_pct")).unwrap_or(0.0);
    fx
}

/// 例のニュースの材料（辞書）を、型にする。
fn news_of(value: &PyJson) -> NewsSignal {
    let counts = value
        .get("article_counts")
        .and_then(PyJson::as_dict)
        .unwrap_or(&[])
        .iter()
        .map(|(key, count)| {
            let count = i64::try_from(pyjson::py_int(count).unwrap()).unwrap();
            (key.clone(), count)
        })
        .collect();
    let headlines = value
        .get("sample_headlines")
        .and_then(PyJson::as_dict)
        .unwrap_or(&[])
        .iter()
        .map(|(key, titles)| {
            let titles = titles
                .as_list()
                .unwrap()
                .iter()
                .map(|title| title.as_str().unwrap().to_string())
                .collect();
            (key.clone(), titles)
        })
        .collect();
    NewsSignal {
        available: value.get("available").is_some_and(PyJson::truthy),
        source: "Google News RSS".to_string(),
        sentiment: float_map(value.get("sentiment")),
        article_counts: counts,
        sample_headlines: headlines,
    }
}

/// 例の履歴（金属 → 辞書の並び）を、予測が読む形にする。
fn history_of(value: &PyJson) -> HistoryByMetal {
    value
        .as_dict()
        .unwrap_or(&[])
        .iter()
        .map(|(metal, items)| {
            let items = items
                .as_list()
                .unwrap()
                .iter()
                .map(|item| pyjson::to_value(item).unwrap())
                .collect();
            (metal.clone(), items)
        })
        .collect()
}

/// 例の名前の並び。
fn names(list: &[Value]) -> Vec<String> {
    list.iter()
        .map(|case| case["name"].as_str().unwrap().to_string())
        .collect()
}

/// 節の例と基準の答えを、名前を確かめながら組にする（例の文書と基準の片方だけを手で直したら止める）。
fn pairs<'a>(cases: &'a Value, expected: &'a Value, section: &str) -> Vec<(&'a Value, &'a Value)> {
    let cases = cases[section].as_array().unwrap();
    let results = expected[section].as_array().unwrap();
    assert_eq!(
        names(cases),
        names(results),
        "{section}: 基準が例の文書と違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
    );
    cases.iter().zip(results).collect()
}

/// UTC の今（例の文書の now）。
fn now_utc(cases: &Value) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(cases["now"].as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc)
}

/// 偽物に届いた要求のパスと問い合わせ（役の順）。
fn targets(fake: &FakeRemote) -> Value {
    Value::Array(
        fake.sorted_records()
            .iter()
            .map(|record| record["target"].clone())
            .collect(),
    )
}

/// 為替・ニュースの節（偽の受け口に向けて取る）。
async fn check_fetches(cases: &Value, expected: &Value, differ: &mut Differ) -> usize {
    let fake = FakeRemote::start().await;
    let http = reqwest::Client::new();
    let now = now_utc(cases);
    let mut count = 0;
    for (case, want) in pairs(cases, expected, "fx") {
        let name = case["name"].as_str().unwrap();
        fake.script(json!({"fx": case["response"]}));
        let result =
            match signals::fetch_usdjpy_signal(&http, &fake.fx_base(), now.date_naive()).await {
                Ok(signal) => enc(&signal.to_py()),
                Err(e) => error_json(&e.kind, &e.message),
            };
        differ.check(&format!("fx「{name}」の答え"), &want["result"], &result);
        differ.check(
            &format!("fx「{name}」の要求"),
            &want["targets"],
            &targets(&fake),
        );
        count += 1;
    }
    for (case, want) in pairs(cases, expected, "news") {
        let name = case["name"].as_str().unwrap();
        let metal = case.get("metal").and_then(Value::as_str).unwrap_or("gold");
        let query = NEWS_QUERY_BY_METAL
            .iter()
            .find(|(key, _)| *key == metal)
            .unwrap()
            .1;
        fake.script(json!({"news": {metal: case["response"]}}));
        let (titles, score) =
            signals::fetch_news_for_query(&http, &fake.news_template(), query, now).await;
        let result = json!({"titles": titles, "score": {"$float": repr_float(score)}});
        differ.check(&format!("news「{name}」の答え"), &want["result"], &result);
        differ.check(
            &format!("news「{name}」の要求"),
            &want["targets"],
            &targets(&fake),
        );
        count += 1;
    }
    for (case, want) in pairs(cases, expected, "news_signals") {
        let name = case["name"].as_str().unwrap();
        fake.script(json!({"news": case["responses"]}));
        let signal = signals::fetch_news_signals(&http, &fake.news_template(), now).await;
        differ.check(
            &format!("news_signals「{name}」の答え"),
            &want["result"],
            &enc(&signal.to_py()),
        );
        differ.check(
            &format!("news_signals「{name}」の要求"),
            &want["targets"],
            &targets(&fake),
        );
        count += 1;
    }
    count
}

/// AI の判定と要約の節（呼び出しを控える偽の Groq）。
async fn check_chats(cases: &Value, expected: &Value, differ: &mut Differ) -> usize {
    let library = &cases["library"];
    let mut count = 0;
    for (case, want) in pairs(cases, expected, "llm") {
        let name = case["name"].as_str().unwrap();
        let inputs = dec(&case["inputs"], library);
        let history = history_of(inputs.get("history_by_metal").unwrap());
        let fx = fx_of(inputs.get("fx_signal").unwrap());
        let news = news_of(inputs.get("news_signal").unwrap());
        let recent: IndexMap<String, f64> = float_map(inputs.get("recent_accuracy"));
        let mut config = SignalsConfig::from_lookup(|_| None);
        apply_settings(&mut config, &case["settings"]);
        let chat = FakeChat::new(case);
        let result =
            match signals::fetch_llm_signal(&chat, &config, &history, &fx, &news, &recent).await {
                Ok(signal) => enc(&signal.to_py()),
                Err(e) => error_json(&e.kind, &e.message),
            };
        differ.check(&format!("llm「{name}」の答え"), &want["result"], &result);
        differ.check(
            &format!("llm「{name}」の呼び出し"),
            &want["calls"],
            &chat.calls(),
        );
        count += 1;
    }
    for (case, want) in pairs(cases, expected, "summaries") {
        let name = case["name"].as_str().unwrap();
        let forecast = dec(&case["forecast"], library);
        let mut config = SignalsConfig::from_lookup(|_| None);
        apply_settings(&mut config, &case["settings"]);
        let chat = FakeChat::new(case);
        let result = match signals::fetch_forecast_summaries(&chat, &config, &forecast).await {
            Ok(summaries) => Value::Object(
                summaries
                    .into_iter()
                    .map(|(metal, text)| (metal, Value::String(text)))
                    .collect(),
            ),
            Err(e) => error_json(&e.kind, &e.message),
        };
        differ.check(
            &format!("summaries「{name}」の答え"),
            &want["result"],
            &result,
        );
        differ.check(
            &format!("summaries「{name}」の呼び出し"),
            &want["calls"],
            &chat.calls(),
        );
        count += 1;
    }
    count
}

/// forecast_utils の純粋な関数の節。
fn check_utils(cases: &Value, expected: &Value, differ: &mut Differ) -> usize {
    let library = &cases["library"];
    let mut count = 0;
    for section in ["extract", "json_loads", "json_dumps", "as_decimal"] {
        for (case, want) in pairs(cases, expected, section) {
            let name = case["name"].as_str().unwrap();
            let result = match section {
                "extract" => {
                    let text = text_of(&case["text"]).unwrap();
                    match pyjson::extract_first_json_object(&text) {
                        Ok(found) => found.as_ref().map_or(Value::Null, enc),
                        Err(e) => error_json(&e.kind, &e.message),
                    }
                }
                "json_loads" => {
                    let text = text_of(&case["text"]);
                    match pyjson::json_loads(text.as_deref(), dec(&case["default"], library)) {
                        Ok(value) => enc(&value),
                        Err(e) => error_json(&e.kind, &e.message),
                    }
                }
                "json_dumps" => Value::String(pyjson::dumps(&dec(&case["value"], library))),
                _ => {
                    let scale = match case["scale"].as_str().unwrap() {
                        "0.0001" => 4,
                        "0.000001" => 6,
                        other => panic!("知らない桁: {other}"),
                    };
                    match as_decimal(Some(&dec(&case["value"], library)), scale) {
                        Ok(Some(text)) => json!({"$decimal": text}),
                        Ok(None) => Value::Null,
                        Err(e) => error_json(&e.kind, &e.message),
                    }
                }
            };
            differ.check(
                &format!("{section}「{name}」の答え"),
                &want["result"],
                &result,
            );
            count += 1;
        }
    }
    count
}

/// 例を 1 つ残らず回して、Python と同じ答え・同じ要求・同じ呼び出しになること。news_score も。
#[tokio::test]
async fn signals_match_python() {
    let cases = read(FIXTURE, "cases.json");
    let expected = read(FIXTURE, "expected.json");
    assert_eq!(expected["now"], cases["now"], "基準が例の文書と違う");
    let mut differ = Differ::default();
    let mut count = check_fetches(&cases, &expected, &mut differ).await;
    count += check_chats(&cases, &expected, &mut differ).await;
    count += check_utils(&cases, &expected, &mut differ);
    for (case, want) in pairs(&cases, &expected, "news_score") {
        let name = case["name"].as_str().unwrap();
        let score = signals::news_score(case["text"].as_str().unwrap());
        differ.check(
            &format!("news_score「{name}」"),
            &want["result"],
            &json!(score),
        );
        count += 1;
    }
    let total: usize = [
        "fx",
        "news",
        "news_signals",
        "news_score",
        "llm",
        "summaries",
        "extract",
        "json_loads",
        "json_dumps",
        "as_decimal",
    ]
    .iter()
    .map(|section| cases[*section].as_array().unwrap().len())
    .sum();
    assert_eq!(count, total, "回していない節がある");
    differ.finish();
}
