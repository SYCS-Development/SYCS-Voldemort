//! SQL エディタの純粋な関数が、本物の Python の `webapp_admin/api/sql.py` と同じ答えを返すこと。
//!
//! 基準は `fixtures/sql_split/expected.json`（generate.py が cases.json の例を本物の Python に通した答え）。
//! **手で直したところ**: パスワードを設定していない例（`sources` の 3 つ）の DSN。Python は決め打ちのパスワード
//! `postgres` を入れていたが、2026-12-21 に外した（CodeQL の rust/hard-coded-cryptographic-value。本人が了承）。
//! パスワードが無ければ `:パスワード` ごと書かない（`postgresql+asyncpg://postgres@localhost:5432/…`）。
//! 比べるもの:
//!
//! - 文の分け方（`split_statements`）・コメントを落とす正規表現・トランザクションの外で流す文の見分け方
//!   （`_NON_TRANSACTIONAL`・`_is_non_transactional`）。書き込みを通さない守りの入口なので、例は多く、Python の
//!   `re` の見方（空白・語の文字・大文字小文字）は全部の文字（U+0000〜U+10FFFF）について比べる
//! - `_affected`・`_clamp`（行数と打ち切りの秒の範囲）・`_quote_ident`
//! - 1 セルの JSON（`_cell` を `SafeJSONResponse` で書いた本文）・`Decimal` と `timedelta` の `str()`
//! - 接続先の組み立て（環境変数 → `_sources()` → `_servers()`）

mod sql_support;

use std::collections::HashMap;
use std::collections::HashSet;

use serde_json::{Value, json};
use sql_support::py_value;
use sycs_admin::jsonsafe;
use sycs_admin::sql::{self, PyValue, cell, pg, split};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/sql_split");

fn read(name: &str) -> Value {
    let path = format!("{DIR}/{name}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{path} が読めません: {e}。基準はリポジトリに固定してある（作り直す道具は無い。docs/CI.ja.md の 3.）"
        )
    });
    serde_json::from_str(&text).unwrap()
}

fn rows<'a>(data: &'a Value, key: &str) -> &'a Vec<Value> {
    data[key]
        .as_array()
        .unwrap_or_else(|| panic!("{key} が無い"))
}

fn finish(wrong: &[String]) {
    assert!(
        wrong.is_empty(),
        "Python と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// 基準が例の文書と同じ数だけ書かれていること（例を足して基準に足し忘れると、比べない例が出る）。
#[test]
fn the_golden_covers_every_case() {
    let data = read("expected.json");
    let document = read("cases.json");
    for key in [
        "statements",
        "comments",
        "non_transactional",
        "is_non_transactional",
        "affected",
        "clamp",
        "quote_ident",
        "cells",
        "decimals",
        "timedeltas",
        "sources",
        "servers",
    ] {
        assert_eq!(
            rows(&data, key).len(),
            rows(&document, key).len(),
            "{key}: 基準が例の文書と食い違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
        );
    }
}

#[test]
fn statements_are_split_like_python() {
    let data = read("expected.json");
    let mut wrong = Vec::new();
    for entry in rows(&data, "statements") {
        let script = entry[0].as_str().unwrap();
        let want: Vec<String> = entry[1]
            .as_array()
            .unwrap()
            .iter()
            .map(|text| text.as_str().unwrap().to_string())
            .collect();
        let got = split::split_statements(script);
        if got != want {
            wrong.push(format!(
                "{script:?}\n    Python {want:?}\n    Rust   {got:?}"
            ));
        }
    }
    assert!(rows(&data, "statements").len() >= 30);
    finish(&wrong);
}

#[test]
fn comments_are_dropped_like_python() {
    let data = read("expected.json");
    let mut wrong = Vec::new();
    for entry in rows(&data, "comments") {
        let text = entry[0].as_str().unwrap();
        let want = entry[1].as_str().unwrap();
        let got = split::strip_comments(text);
        if got != want {
            wrong.push(format!("{text:?}\n    Python {want:?}\n    Rust   {got:?}"));
        }
    }
    finish(&wrong);
}

/// 書き込みのときだけ、トランザクションの外へ逃がす文の見分け方。多く通すと、読み取り専用の守りの外で流れる文が増える。
#[test]
fn non_transactional_statements_are_recognised_like_python() {
    let data = read("expected.json");
    let mut wrong = Vec::new();
    let mut yes = 0;
    for entry in rows(&data, "non_transactional") {
        let text = entry[0].as_str().unwrap();
        let want = entry[1].as_bool().unwrap();
        yes += usize::from(want);
        let got = split::non_transactional(text);
        if got != want {
            wrong.push(format!("{text:?}: Python {want} / Rust {got}"));
        }
    }
    assert!(yes >= 15, "真の例が足りない（{yes}）");
    for entry in rows(&data, "is_non_transactional") {
        let statements: Vec<String> = entry[0]
            .as_array()
            .unwrap()
            .iter()
            .map(|text| text.as_str().unwrap().to_string())
            .collect();
        let write = entry[1].as_bool().unwrap();
        let want = entry[2].as_bool().unwrap();
        let got = split::is_non_transactional(&statements, write);
        if got != want {
            wrong.push(format!(
                "{statements:?} write={write}: Python {want} / Rust {got}"
            ));
        }
    }
    finish(&wrong);
}

/// Python の `re` の見方（`\s`・`\w`・大文字小文字を無視する）を、全部の文字について比べる。
#[test]
fn regex_character_classes_match_python_for_every_char() {
    let data = read("expected.json");
    let ranges = |key: &str| -> Vec<(u32, u32)> {
        data[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| {
                (
                    pair[0].as_u64().unwrap() as u32,
                    pair[1].as_u64().unwrap() as u32,
                )
            })
            .collect()
    };
    let inside = |ranges: &[(u32, u32)], code: u32| {
        let after = ranges.partition_point(|(start, _)| *start <= code);
        after > 0 && code <= ranges[after - 1].1
    };
    let space = ranges("space");
    let word = ranges("word");
    let mut wrong = Vec::new();
    let ignorecase = data["ignorecase"].as_object().unwrap();
    let tables: Vec<(char, HashSet<u32>)> = ignorecase
        .iter()
        .map(|(letter, codes)| {
            let codes = codes
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c.as_u64().unwrap() as u32)
                .collect();
            (letter.chars().next().unwrap(), codes)
        })
        .collect();
    assert!(!tables.is_empty());
    let mut found: HashMap<char, HashSet<u32>> = HashMap::new();
    for code in 0..=0x10_FFFF_u32 {
        let Some(c) = char::from_u32(code) else {
            // サロゲートは Rust の char にできない（Python の `\s`・`\w` も、`re.IGNORECASE` も当たらない）。
            assert!(!inside(&space, code) && !inside(&word, code), "{code:#x}");
            continue;
        };
        if split::is_space(c) != inside(&space, code) {
            wrong.push(format!("\\s U+{code:04X}: Python {}", inside(&space, code)));
        }
        if split::is_word(c) != inside(&word, code) {
            wrong.push(format!("\\w U+{code:04X}: Python {}", inside(&word, code)));
        }
        for (letter, _) in &tables {
            if c != *letter
                && c != letter.to_ascii_uppercase()
                && split::ignorecase_matches(*letter, c)
            {
                found.entry(*letter).or_default().insert(code);
            }
        }
        if wrong.len() > 50 {
            break;
        }
    }
    for (letter, want) in &tables {
        let got = found.remove(letter).unwrap_or_default();
        if *want != got {
            let mut extra: Vec<_> = got.difference(want).collect();
            let mut missing: Vec<_> = want.difference(&got).collect();
            extra.sort_unstable();
            missing.sort_unstable();
            wrong.push(format!(
                "ignorecase {letter}: Rust だけ {extra:?} / Python だけ {missing:?}"
            ));
        }
    }
    finish(&wrong);
}

#[test]
fn affected_rows_and_clamp_follow_python() {
    let data = read("expected.json");
    let mut wrong = Vec::new();
    for entry in rows(&data, "affected") {
        let status = entry[0].as_str();
        let want = entry[1].as_i64().unwrap();
        let got = sql::affected(status);
        if got != want {
            wrong.push(format!("_affected({status:?}): Python {want} / Rust {got}"));
        }
    }
    for entry in rows(&data, "clamp") {
        let args = entry[0].as_array().unwrap();
        let (low, high, fallback) = (
            args[1].as_i64().unwrap(),
            args[2].as_i64().unwrap(),
            args[3].as_i64().unwrap(),
        );
        let want = entry[1]
            .as_i64()
            .unwrap_or_else(|| panic!("clamp に例外の例は無い: {entry}"));
        let got = sql::clamp(Some(&args[0]), low, high, fallback);
        if got != want {
            wrong.push(format!("_clamp({}): Python {want} / Rust {got}", entry[0]));
        }
    }
    finish(&wrong);
}

#[test]
fn identifiers_are_quoted_like_python() {
    let data = read("expected.json");
    let mut wrong = Vec::new();
    for entry in rows(&data, "quote_ident") {
        let name = entry[0].as_str().unwrap();
        let want = entry[1].as_str().unwrap();
        let got = sql::quote_ident(&PyValue::Str(name.to_string())).unwrap();
        if got != want {
            wrong.push(format!("{name:?}: Python {want:?} / Rust {got:?}"));
        }
    }
    finish(&wrong);
}

/// 1 セルの JSON（本文の文字まで）。
#[test]
fn cells_are_written_like_python() {
    let data = read("expected.json");
    let mut wrong = Vec::new();
    for entry in rows(&data, "cells") {
        let value = py_value(&entry[0]);
        let want = entry[1].as_str().unwrap();
        let reply = jsonsafe::reply(200, Value::Array(vec![cell::cell(&value)]));
        let got = String::from_utf8(reply.body).unwrap();
        if got != want {
            let shown: String = entry[0].to_string().chars().take(80).collect();
            let want_short: String = want.chars().take(120).collect();
            let got_short: String = got.chars().take(120).collect();
            wrong.push(format!(
                "{shown}\n    Python {want_short}\n    Rust   {got_short}"
            ));
        }
    }
    finish(&wrong);
}

#[test]
fn decimals_and_timedeltas_are_written_like_python() {
    let data = read("expected.json");
    let mut wrong = Vec::new();
    for entry in rows(&data, "decimals") {
        let text = entry[0].as_str().unwrap();
        let want = entry[1].as_str().unwrap();
        let got = cell::python_decimal_str(text);
        if got.as_deref() != Some(want) {
            wrong.push(format!("Decimal({text:?}): Python {want:?} / Rust {got:?}"));
        }
    }
    for entry in rows(&data, "timedeltas") {
        let parts = entry[0].as_array().unwrap();
        let days = i128::from(parts[0].as_i64().unwrap());
        let seconds = i128::from(parts[1].as_i64().unwrap());
        let micros = i128::from(parts[2].as_i64().unwrap());
        let total = (days * 86_400 + seconds) * 1_000_000 + micros;
        let got = cell::timedelta_text(total);
        match (entry[1].as_str(), &got) {
            (Some(want), Some(text)) if want == text => {}
            (None, None) => {
                if entry[1]["$raise"] != json!("OverflowError") {
                    wrong.push(format!("timedelta{parts:?}: 例外の型 {}", entry[1]));
                }
            }
            _ => wrong.push(format!(
                "timedelta{parts:?}: Python {} / Rust {got:?}",
                entry[1]
            )),
        }
    }
    finish(&wrong);
}

fn server_json(server: &sql::Server) -> Value {
    json!({
        "id": server.id,
        "label": server.label,
        "host": server.host,
        "port": server.port,
        "user": server.user,
        "url": server.url,
        "default_database": server.default_database,
        "used_by": server.used_by,
    })
}

/// `_servers()` の答え（並び。読めなければ `{"$raise": 型の名前}`）。
fn servers_value(sources: &[(String, String)]) -> Value {
    match pg::servers(sources) {
        Ok(list) => Value::Array(list.iter().map(server_json).collect()),
        Err(crash) => json!({"$raise": crash.kind}),
    }
}

#[test]
fn servers_are_grouped_like_python() {
    let data = read("expected.json");
    let mut wrong = Vec::new();
    for entry in rows(&data, "servers") {
        let sources: Vec<(String, String)> = entry[0]
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| {
                (
                    pair[0].as_str().unwrap().to_string(),
                    pair[1].as_str().unwrap().to_string(),
                )
            })
            .collect();
        let got = servers_value(&sources);
        if got != entry[1] {
            wrong.push(format!(
                "{sources:?}\n    Python {}\n    Rust   {got}",
                entry[1]
            ));
        }
    }
    finish(&wrong);
}

/// 環境変数 → 接続先の DSN の組み立て（`services/user_state_db.py` と `webapp/db.py`）。
#[test]
fn sources_are_built_like_python() {
    let data = read("expected.json");
    let mut wrong = Vec::new();
    for entry in rows(&data, "sources") {
        let dir = tempfile::tempdir().unwrap();
        let mut env: HashMap<String, String> = HashMap::new();
        for (index, (key, value)) in entry["env"].as_object().unwrap().iter().enumerate() {
            let value = value.as_str().unwrap();
            let value = match value.strip_prefix("$secret_file:") {
                Some(content) => {
                    let path = dir.path().join(format!("secret-{index}"));
                    std::fs::write(&path, content).unwrap();
                    path.to_str().unwrap().to_string()
                }
                None => value.to_string(),
            };
            env.insert(key.clone(), value);
        }
        let lookup = |key: &str| env.get(key).cloned();
        let sources = pg::sources(&lookup);
        let got = json!(sources);
        if got != entry["sources"] {
            wrong.push(format!(
                "{}\n    Python {}\n    Rust   {got}",
                entry["env"], entry["sources"]
            ));
            continue;
        }
        let servers = servers_value(&sources);
        if servers != entry["servers"] {
            wrong.push(format!(
                "{}（接続先）\n    Python {}\n    Rust   {servers}",
                entry["env"], entry["servers"]
            ));
        }
    }
    finish(&wrong);
}
