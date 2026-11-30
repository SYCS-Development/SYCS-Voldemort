//! ステータス欄（B12）が、本物の Python（`events/background_tasks.py`・discord.py 2.7.1・psutil 7.2.2）と同じことを
//! すること。
//!
//! 基準は `fixtures/status_text/expected.json`（generate.py が本物の Python で作った。例は cases.json）。2 つの節を比べる:
//!
//! - texts: `_format_status_text(cpu, mem, latency)` の文字（OverflowError も）と、その文字で discord.py が
//!   ゲートウェイへ送る op 3 の文字（[`status::presence_payload`]）。バイトまで同じこと
//! - cpu_sequences: 偽物の `/proc` を手順ごとに書き換えて、[`ProcGauges`] で CPU（前に測ってからの差）とメモリの
//!   使用率を測った答え。psutil の引数なしの `cpu_percent()` と同じ差の起点（import したとき・読めなかったとき・
//!   途中で読めなかったとき）になること

use std::path::Path;

use serde_json::{Value, json};
use sycs_bot::status::{self, Gauges, Number, ProcGauges};
use sycs_core::host::ProcFs;
use sycs_core::python_error::Crash;
use sycs_core::python_repr::repr_float;

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/status_text");

fn read(name: &str) -> Value {
    let path = format!("{DIR}/{name}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{path} が読めません: {e}。基準はリポジトリに固定してある（作り直す道具は無い。docs/CI.ja.md の 3.）"
        )
    });
    serde_json::from_str(&text).unwrap()
}

/// 例の数（`{"float": repr の文字}`・`{"int": 整数}`・null）。
fn number(spec: &Value) -> Option<Number> {
    if spec.is_null() {
        return None;
    }
    if let Some(text) = spec.get("float").and_then(Value::as_str) {
        return Some(Number::Float(text.parse().unwrap()));
    }
    Some(Number::Int(spec["int"].as_i64().unwrap()))
}

/// 例と答えの並びが同じであること（名前で突き合わせる。数は例の文書と同じ）。
fn paired<'a>(cases: &'a Value, expected: &'a Value) -> Vec<(&'a Value, &'a Value)> {
    let cases = cases.as_array().unwrap();
    let expected = expected.as_array().unwrap();
    assert_eq!(
        cases.len(),
        expected.len(),
        "例と基準の数が違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
    );
    for (case, answer) in cases.iter().zip(expected) {
        assert_eq!(case["name"], answer["name"], "例と基準の並びが違う");
    }
    cases.iter().zip(expected).collect()
}

/// 食い違いをまとめて出す（1 つ目で止めない）。
fn finish(wrong: &[String]) {
    assert!(
        wrong.is_empty(),
        "{} 件食い違い:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn texts_and_payloads_match_python() {
    let cases = read("cases.json");
    let expected = read("expected.json");
    let mut wrong = Vec::new();
    for (case, answer) in paired(&cases["texts"], &expected["texts"]) {
        let name = case["name"].as_str().unwrap();
        let got = status::format_status_text(
            number(&case["cpu"]).unwrap(),
            number(&case["mem"]).unwrap(),
            number(&case["latency"]),
        );
        let got = match got {
            Ok(text) => json!({
                "name": name,
                "text": text,
                "payload": status::presence_payload(&text),
            }),
            // Python の round(inf) と同じ OverflowError。
            Err(status::Overflow) => json!({"name": name, "error": "OverflowError"}),
        };
        if &got != answer {
            wrong.push(format!("「{name}」: Python {answer} / Rust {got}"));
        }
    }
    finish(&wrong);
}

/// ファイルを書く（null なら消す）。generate.py の put。
fn put(path: &Path, spec: &Value) {
    match spec.as_str() {
        Some(text) => std::fs::write(path, text).unwrap(),
        None => {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 測った答えを、基準と同じ `{"value": repr}`・`{"error": 型}` の形にする。
fn outcome(result: Result<f64, Crash>) -> Value {
    match result {
        Ok(value) => json!({"value": repr_float(value)}),
        Err(crash) => json!({"error": crash.kind}),
    }
}

#[test]
fn cpu_and_memory_sequences_match_psutil() {
    let cases = read("cases.json");
    let expected = read("expected.json");
    let mut wrong = Vec::new();
    for (case, answer) in paired(&cases["cpu_sequences"], &expected["cpu_sequences"]) {
        let name = case["name"].as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let proc = ProcFs::new(dir.path(), dir.path().join("cpu-online"));
        // psutil を import したときに読む差の起点（null なら、読めなかったとき）。
        put(&dir.path().join("stat"), &case["baseline"]);
        let mut gauges = ProcGauges::start(proc);
        let steps = case["steps"].as_array().unwrap();
        let want = answer["steps"].as_array().unwrap();
        assert_eq!(steps.len(), want.len(), "「{name}」の手順の数");
        for (index, (step, want)) in steps.iter().zip(want).enumerate() {
            put(&dir.path().join("stat"), &step["stat"]);
            put(&dir.path().join("meminfo"), &step["meminfo"]);
            let got = json!({
                "cpu_percent": outcome(gauges.cpu_percent()),
                "memory_percent": outcome(gauges.memory_percent()),
            });
            if &got != want {
                wrong.push(format!(
                    "「{name}」の {} 手順目: Python {want} / Rust {got}",
                    index + 1
                ));
            }
        }
    }
    finish(&wrong);
}
