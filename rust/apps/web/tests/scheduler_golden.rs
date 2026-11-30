//! 定期の仕事の時刻（`sycs_webapp::scheduler`）と仕事の表（`sycs_webapp::jobs::scheduled_jobs`）が、本物の
//! APScheduler 3.11.3 と Python の `webapp/app.py` の `_build_scheduler()` と同じ答えを返すこと。
//!
//! 基準は `fixtures/scheduler/expected.json`（generate.py が本物の APScheduler で作った）。例の文書（cases.json）の
//! 入力から同じものを Rust で求め、JSON にして比べる（時刻は Python の `isoformat`）。例の数は基準と同じであること
//! （決め打ちの件数は書かない）。

use std::collections::HashMap;

use chrono::DateTime;
use serde_json::{Value, json};
use sycs_webapp::clock::jst;
use sycs_webapp::jobs::{JobsConfig, scheduled_jobs};
use sycs_webapp::scheduler::{
    CronTrigger, IntervalTrigger, Jst, Trigger, coalesced, isoformat, missed, run_times,
};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/scheduler");

fn read(name: &str) -> Value {
    let path = format!("{DIR}/{name}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{path} が読めません: {e}。基準はリポジトリに固定してある（作り直す道具は無い。docs/CI.ja.md の 3.）"
        )
    });
    serde_json::from_str(&text).unwrap()
}

fn at(text: &str) -> Jst {
    DateTime::parse_from_rfc3339(text)
        .unwrap_or_else(|e| panic!("{text}: {e}"))
        .with_timezone(&jst())
}

fn maybe(value: &Value) -> Option<Jst> {
    value.as_str().map(at)
}

fn iso(value: Option<Jst>) -> Value {
    value.map_or(Value::Null, |time| Value::String(isoformat(&time)))
}

fn cron_of(spec: &Value) -> Result<CronTrigger, String> {
    CronTrigger::new(
        spec["hour"].as_str().unwrap(),
        spec["minute"].as_str().unwrap(),
    )
    .map_err(|e| e.to_string())
}

fn interval_of(spec: &Value) -> IntervalTrigger {
    IntervalTrigger::minutes(
        spec["minutes"].as_i64().unwrap(),
        at(spec["created"].as_str().unwrap()),
    )
}

fn trigger_of(spec: &Value) -> Trigger {
    match spec["kind"].as_str().unwrap() {
        "cron" => Trigger::Cron(cron_of(spec).unwrap()),
        "interval" => Trigger::Interval(interval_of(spec)),
        other => panic!("知らないトリガ: {other}"),
    }
}

/// 種類ごとに、例を Rust で求めて基準と比べ、違うものを並べる。
fn compare(kind: &str, answer: impl Fn(&Value) -> Value) -> Vec<String> {
    let cases = read("cases.json");
    let expected = read("expected.json");
    let cases = cases[kind].as_array().unwrap();
    let wanted = expected[kind].as_array().unwrap();
    assert_eq!(cases.len(), wanted.len(), "{kind}: 基準と例の数が違う");
    let mut wrong = Vec::new();
    for (case, want) in cases.iter().zip(wanted) {
        assert_eq!(
            case["name"], want["name"],
            "{kind}: 基準の並びが例の文書と違う"
        );
        let got = answer(case);
        if &got != want {
            wrong.push(format!(
                "{kind} 「{}」:\n    Python {want}\n    Rust   {got}",
                case["name"]
            ));
        }
    }
    wrong
}

fn assert_none_wrong(wrong: &[String]) {
    assert!(
        wrong.is_empty(),
        "Python と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// CronTrigger の次の時刻と、作れない式の文。
#[test]
fn cron_matches_apscheduler() {
    let wrong = compare("cron", |case| match cron_of(case) {
        Err(error) => json!({"name": case["name"], "error": error}),
        Ok(trigger) => {
            let next =
                trigger.next_fire_time(maybe(&case["previous"]), at(case["now"].as_str().unwrap()));
            json!({"name": case["name"], "next": iso(next)})
        }
    });
    assert_none_wrong(&wrong);
}

/// IntervalTrigger の最初の時刻と次の時刻（小数の足し算と丸め）。
#[test]
fn interval_matches_apscheduler() {
    let wrong = compare("interval", |case| {
        let trigger = interval_of(case);
        let next =
            trigger.next_fire_time(maybe(&case["previous"]), at(case["now"].as_str().unwrap()));
        json!({
            "name": case["name"],
            "start_date": isoformat(&trigger.start_date()),
            "next": iso(next),
        })
    });
    assert_none_wrong(&wrong);
}

/// 来ている時刻・まとめたもの・走ったか取りこぼしたか・次の時刻。
#[test]
fn runs_match_apscheduler() {
    let wrong = compare("runs", |case| {
        let trigger = trigger_of(&case["trigger"]);
        let now = at(case["now"].as_str().unwrap());
        let times = run_times(&trigger, maybe(&case["next_run_time"]), now);
        let submitted = coalesced(times.clone(), case["coalesce"].as_bool().unwrap());
        let started = maybe(&case["started"]).unwrap_or(now);
        let grace = case["misfire_grace_time"].as_i64().unwrap();
        let events: Vec<Value> = submitted
            .iter()
            .map(|time| {
                let code = if missed(*time, started, grace) {
                    "missed"
                } else {
                    "executed"
                };
                json!([isoformat(time), code])
            })
            .collect();
        let following = submitted
            .last()
            .and_then(|last| trigger.next_fire_time(Some(*last), now));
        json!({
            "name": case["name"],
            "run_times": times.iter().map(isoformat).collect::<Vec<_>>(),
            "submitted": submitted.iter().map(isoformat).collect::<Vec<_>>(),
            "events": events,
            "next_run_time": iso(following),
        })
    });
    assert_none_wrong(&wrong);
}

/// Python の `_build_scheduler()` が登録する仕事の表（id・関数・kwargs・猶予・coalesce・max_instances・トリガの種類と
/// 次の時刻 3 つずつ）。設定は基準の `env`（Python の定数と同じ値の環境変数）から読む。
#[test]
fn jobs_match_webapp() {
    let expected = read("expected.json");
    let wrong = compare("jobs", |case| {
        let want = expected["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|want| want["name"] == case["name"])
            .unwrap();
        let env: HashMap<String, String> = want["env"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, value)| (key.clone(), value.as_str().unwrap().to_string()))
            .collect();
        let config = JobsConfig::from_lookup(move |key| env.get(key).cloned()).unwrap();
        let created = at(case["created"].as_str().unwrap());
        let jobs: Vec<Value> = scheduled_jobs(&config, created)
            .iter()
            .map(|job| {
                let fires: Vec<Value> = case["probes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|probe| {
                        let probe_text = probe.as_str().unwrap();
                        let mut chain = Vec::new();
                        let mut previous = None;
                        let mut now = at(probe_text);
                        for _ in 0..3 {
                            let following = job.trigger.next_fire_time(previous, now);
                            chain.push(iso(following));
                            let Some(following) = following else {
                                break;
                            };
                            previous = Some(following);
                            now = following;
                        }
                        json!([probe_text, chain])
                    })
                    .collect();
                json!({
                    "id": job.id,
                    "func": job.func,
                    "kwargs": job.kwargs,
                    "misfire_grace_time": job.misfire_grace_seconds,
                    "coalesce": job.coalesce,
                    "max_instances": job.max_instances,
                    "trigger": job.trigger.kind(),
                    "fires": fires,
                })
            })
            .collect();
        json!({"name": case["name"], "created": case["created"], "env": want["env"], "jobs": jobs})
    });
    assert_none_wrong(&wrong);
}
