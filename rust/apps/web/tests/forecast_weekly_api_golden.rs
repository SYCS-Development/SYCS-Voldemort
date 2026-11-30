//! 予測の API（`GET /api/prices/forecast-weekly`）と、その前後で効く層（int の検証と 422 の言葉・予測のキャッシュ・
//! no-store・503・405・500・既定の枠のレート制限）が、本物の Python の Web と同じ答えを返すこと（W3-6）。
//!
//! 基準は `fixtures/forecast_weekly_api/expected.json`（generate.py が本物の `webapp.app` を TestClient で叩いて
//! 作った。例は cases.json）。比べ方は `support` の説明のとおり。置き場は、例の service の
//! `load_stored_weekly_forecast` を返して呼び出し（日数まで）を控える偽物（[`FakeStored`]）。

mod support;

use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};
use sycs_webapp::app::WebApp;
use sycs_webapp::errors::Crash;
use sycs_webapp::shared::SharedCache;
use sycs_webapp::store::{LatestRows, PriceStore, StoreFuture};

/// 例の service の `load_stored_weekly_forecast` を返し、呼び出しを Python の道具と同じ形で控える置き場。
struct FakeStored {
    answer: Result<Option<Value>, Crash>,
    calls: Mutex<Vec<Value>>,
}

impl FakeStored {
    /// 例の service から作る（null なら保存済みが無い、`{"$raise": 型, "message": 文}` ならその例外）。
    fn from_service(service: &Value) -> Self {
        let answer = match service.get("load_stored_weekly_forecast") {
            None => Err(Crash::new(
                "NotInTheCase",
                "例に書いていない load_stored_weekly_forecast",
            )),
            Some(Value::Null) => Ok(None),
            Some(spec) if spec.get("$raise").is_some() => Err(Crash::new(
                spec["$raise"].as_str().unwrap(),
                spec["message"].as_str().unwrap_or_default(),
            )),
            Some(payload) => Ok(Some(payload.clone())),
        };
        Self {
            answer,
            calls: Mutex::new(Vec::new()),
        }
    }

    fn take_calls(&self) -> Vec<Value> {
        std::mem::take(&mut *self.calls.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl PriceStore for FakeStored {
    fn load_latest_rows(&self) -> StoreFuture<'_, LatestRows> {
        Box::pin(async {
            Err(Crash::new(
                "NotInTheCase",
                "例に書いていない load_latest_rows",
            ))
        })
    }

    fn load_stored_weekly_forecast(&self, days: i64) -> StoreFuture<'_, Option<Value>> {
        let call = json!({
            "fn": "load_stored_weekly_forecast",
            "args": [{"$session": true}],
            "kwargs": {"days": days},
        });
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call);
        let answer = self.answer.clone();
        Box::pin(async move { answer })
    }
}

/// 基準の例を 1 つ残らず回して、Python と同じ答え（状態・見出し・本文・置き場への呼び出し）になること。
#[tokio::test]
async fn forecast_weekly_answers_like_python() {
    let data = support::expected("forecast_weekly_api");
    assert_eq!(
        support::case_names(&data),
        support::document_names("forecast_weekly_api"),
        "基準が例の文書（cases.json）と違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
    );
    let mut wrong = Vec::new();
    let mut cases = 0;
    let mut steps = 0;
    for case in data["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let note = case["note"].as_str().unwrap_or_default();
        let store = Arc::new(FakeStored::from_service(&case["service"]));
        let app = WebApp::new(
            support::config(&data),
            Arc::new(support::clock(&data)),
            Arc::new(SharedCache::disabled()),
        );
        let app = Arc::new(app.with_prices(Arc::clone(&store) as Arc<dyn PriceStore>));
        for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
            let request = &step["request"];
            let head = request["method"] == "HEAD";
            let reply = app.respond(support::incoming(&data, request)).await;
            let mut problems = support::compare_reply(&step["response"], &reply, head);
            let want_calls = Value::Array(step["calls"].as_array().unwrap().clone());
            let got_calls = Value::Array(store.take_calls());
            if got_calls != want_calls {
                problems.push(format!(
                    "置き場への呼び出し:\n    Python {want_calls}\n    Rust   {got_calls}"
                ));
            }
            for problem in problems {
                wrong.push(format!(
                    "「{name}」の {} 回目（{} {}）{note}\n  {problem}",
                    index + 1,
                    request["method"].as_str().unwrap(),
                    request["target"].as_str().unwrap()
                ));
            }
            steps += 1;
        }
        cases += 1;
    }
    assert_eq!((cases, steps), support::counts(&data));
    assert!(cases > 0 && steps >= cases, "基準に例が無い");
    support::finish(&wrong);
}
