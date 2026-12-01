//! 開発者パネルのログの読み出し。Python の `webapp_admin/api/dev.py` の `logs`（と `_tail_file`・`_tail_lines`・
//! `_parse_log_rows`・`_log_row_matches`・`_LOG_SCAN_LIMIT`・`_LOG_LEVEL_ORDER`）。
//!
//! - `<ログの置き場>/<source>.jsonl` があれば、末尾から [`SCAN_LIMIT`] 行まで読み、JSON の辞書の行だけを、レベル
//!   （指定した重さ以上）・カテゴリ（完全一致）・語（本文・ロガー・例外を小文字にして含むか）で絞って、末尾の `lines` 件
//! - 無ければ `<source>.log` の末尾 `lines` 行をそのまま（絞らない）。それも無ければ空
//!
//! 行は Python のテキストの読み方と同じに割る（`\n`・`\r\n`・`\r` のどれでも 1 行。末尾の区切りのあとに空の行は
//! 作らない）。UTF-8 として読めないバイトは U+FFFD（`errors="replace"`。読めない部分ごとに 1 つ）。
//!
//! 受け渡しの DB（`sycs_runtime`）の表 `app_log`（[`sycs_core::log_db`]。各アプリが JSONL と同じ行を送る）に `source` の
//! 行があれば、ファイルより先にそちらを読む（[`db_rows`]。新しいほうから [`SCAN_LIMIT`] 行を古い順に並べ直し、
//! **ファイルの行と同じ読み方・絞り方に通す**〔[`read_rows`]〕。答えの形は同じ）。同じアプリを何台も動かすと、ほかの
//! ノードのアプリのファイルは読めないため。表に 1 行も無い・読めない（[`DB_READ_TIMEOUT`] で諦める）ときは、いままで
//! どおりファイルを読む。表から読んだときの `path` は `app_log:<source>`（画面は使っていない）。台（`instance`）では
//! まだ絞れない（全部の台の行が、時刻の順に混ざって並ぶ）。
//!
//! Python と違うところ: 行の JSON は serde_json で読む（`NaN`・`Infinity`・64 ビットを超える整数の行は、Python と
//! 読み方が変わる。Python と Rust のロガーはどちらも書かない値）。

use std::collections::{BTreeSet, VecDeque};
use std::io::Read as _;
use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value};
use sqlx::PgPool;
use tracing::debug;

use crate::python;

/// 絞り込みのために遡って読む行数の上限（`_LOG_SCAN_LIMIT`）。
pub const SCAN_LIMIT: usize = 20_000;

/// 表（`app_log`）から読むのを待つ上限（過ぎたらファイルを読む）。
pub const DB_READ_TIMEOUT: Duration = Duration::from_secs(3);

/// 重さの並び（`_LOG_LEVEL_ORDER`。表に無いレベルは 0）。
pub const LEVEL_ORDER: [(&str, i64); 5] = [
    ("DEBUG", 10),
    ("INFO", 20),
    ("WARNING", 30),
    ("ERROR", 40),
    ("CRITICAL", 50),
];

/// 問い合わせ（検証を通ったもの）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogQuery {
    /// `bot`・`admin`・`web`・`cdn`。
    pub source: String,
    /// 返す行の数（10〜1000）。
    pub lines: usize,
    /// これ以上の重さだけ（`DEBUG` など）。
    pub level: String,
    /// このカテゴリだけ（空なら絞らない）。
    pub category: String,
    /// 含む語（前後の空白を落とす前）。
    pub q: String,
}

/// レベルの重さ（表に無ければ 0）。
pub fn level_number(level: &str) -> i64 {
    let found = LEVEL_ORDER.iter().find(|(name, _)| *name == level);
    found.map_or(0, |(_, number)| *number)
}

/// 末尾の `limit` 行（`_tail_lines`・`_tail_file`。読めなければ空）。行の区切りは Python のテキストの読み方と同じ。
pub fn tail_lines(path: &Path, limit: usize) -> Vec<String> {
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut lines: VecDeque<Vec<u8>> = VecDeque::new();
    let mut current: Vec<u8> = Vec::new();
    let mut after_cr = false;
    let mut buffer = vec![0u8; 64 * 1024];
    let keep = |line: Vec<u8>, lines: &mut VecDeque<Vec<u8>>| {
        lines.push_back(line);
        if lines.len() > limit {
            lines.pop_front();
        }
    };
    loop {
        let read = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Vec::new(),
        };
        for &byte in &buffer[..read] {
            if after_cr {
                after_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            match byte {
                b'\r' => {
                    keep(std::mem::take(&mut current), &mut lines);
                    after_cr = true;
                }
                b'\n' => keep(std::mem::take(&mut current), &mut lines),
                _ => current.push(byte),
            }
        }
    }
    if !current.is_empty() {
        keep(current, &mut lines);
    }
    let decode = |line: Vec<u8>| String::from_utf8_lossy(&line).into_owned();
    lines.into_iter().map(decode).collect()
}

/// JSONL の各行を辞書にする（`_parse_log_rows`。空の行・読めない行・辞書でない行は捨てる）。
pub fn parse_rows(raw: &[String]) -> Vec<Map<String, Value>> {
    let mut rows = Vec::new();
    for line in raw.iter().filter(|line| !line.is_empty()) {
        if let Ok(Value::Object(row)) = serde_json::from_str::<Value>(line) {
            rows.push(row);
        }
    }
    rows
}

/// `row.get(key, "")` を f-string に入れたもの（null は `None`、ほかは `str()`）。
fn text_of(row: &Map<String, Value>, key: &str) -> String {
    row.get(key).map(python::str_of).unwrap_or_default()
}

/// 1 件が絞り込みに合うか（`_log_row_matches`。`needle` は前後の空白を落として小文字にしたもの）。
pub fn row_matches(row: &Map<String, Value>, min_level: i64, category: &str, needle: &str) -> bool {
    if level_number(&text_of(row, "level")) < min_level {
        return false;
    }
    let wanted = Value::String(category.to_string());
    if !category.is_empty() && row.get("category") != Some(&wanted) {
        return false;
    }
    if needle.is_empty() {
        return true;
    }
    let message = text_of(row, "message");
    let logger = text_of(row, "logger");
    let exc = text_of(row, "exc");
    let haystack = format!("{message}\n{logger}\n{exc}").to_lowercase();
    haystack.contains(needle)
}

/// `str(_LOG_DIR / name)`（pathlib の書き方）。
fn path_text(dir: &Path, name: &str) -> String {
    let joined = format!("{}/{name}", dir.to_string_lossy());
    super::env_rows::python_path(&joined)
}

/// GET /admin/api/dev/logs の本文（`logs`）。
pub fn read(dir: &Path, query: &LogQuery) -> Value {
    let source = Value::String(query.source.clone());
    let jsonl = dir.join(format!("{}.jsonl", query.source));
    if !jsonl.exists() {
        let name = format!("{}.log", query.source);
        let lines = tail_lines(&dir.join(&name), query.lines);
        return python::object(vec![
            ("source", source),
            ("path", Value::String(path_text(dir, &name))),
            ("structured", Value::Bool(false)),
            ("categories", Value::Array(Vec::new())),
            (
                "lines",
                Value::Array(lines.into_iter().map(Value::String).collect()),
            ),
        ]);
    }
    let raw = tail_lines(&jsonl, SCAN_LIMIT);
    let jsonl_name = format!("{}.jsonl", query.source);
    structured(query, path_text(dir, &jsonl_name), &raw)
}

/// 表（`app_log`）から読んだ行（[`db_rows`]。古い順）を、ファイルの JSONL の行と同じに絞った本文。`path` は
/// [`db_path`]。
pub fn read_rows(query: &LogQuery, raw: &[String]) -> Value {
    structured(query, db_path(&query.source), raw)
}

/// 表から読んだときの `path`（`app_log:<source>`）。
pub fn db_path(source: &str) -> String {
    format!("{}:{source}", sycs_core::log_db::TABLE)
}

/// 表（`app_log`）の `source` の行の、新しいほうから [`SCAN_LIMIT`] 行（古い順。ファイルの末尾を読んだのと同じ並び）。
/// 1 行も無い・読めない・[`DB_READ_TIMEOUT`] を過ぎたら `None`（ファイルを読む）。
pub async fn db_rows(pool: &PgPool, source: &str) -> Option<Vec<String>> {
    let read = sycs_core::log_db::recent_rows(pool, source, SCAN_LIMIT);
    match tokio::time::timeout(DB_READ_TIMEOUT, read).await {
        Ok(Ok(rows)) if !rows.is_empty() => Some(rows),
        Ok(Ok(_)) => None,
        Ok(Err(e)) => {
            // 表がまだ無い（どのアプリもまだ書いていない）ときもここへ来る。画面は数秒ごとに読み直すので、警告にはしない
            // （DB に届かないことは、ログの書き手が 1 分に 1 回知らせる）。
            debug!("ログの表を読めませんでした（ファイルを読みます）: {e}");
            None
        }
        Err(_) => {
            debug!("ログの表を読むのに時間がかかりすぎました（ファイルを読みます）");
            None
        }
    }
}

/// JSONL の行（古い順。末尾の [`SCAN_LIMIT`] 行まで）を絞った本文（ファイルと表で同じ）。
fn structured(query: &LogQuery, path: String, raw: &[String]) -> Value {
    let source = Value::String(query.source.clone());
    let rows = parse_rows(raw);
    // 絞り込む前の全部のカテゴリ（絞ったあとの集合にすると、1 つ選んだとたんに選択肢がそれだけになる）。
    let categories: BTreeSet<String> = rows
        .iter()
        .filter_map(|row| row.get("category").filter(|v| python::truthy(v)))
        .map(python::str_of)
        .collect();
    let min_level = level_number(&query.level);
    let needle = python::strip(&query.q).to_lowercase();
    let matched: Vec<&Map<String, Value>> = rows
        .iter()
        .filter(|row| row_matches(row, min_level, &query.category, &needle))
        .collect();
    let start = matched.len().saturating_sub(query.lines);
    let shown: Vec<Value> = matched[start..]
        .iter()
        .map(|row| Value::Object((*row).clone()))
        .collect();
    let truncated = raw.len() >= SCAN_LIMIT;
    python::object(vec![
        ("source", source),
        ("path", Value::String(path)),
        ("structured", Value::Bool(true)),
        (
            "categories",
            Value::Array(categories.into_iter().map(Value::String).collect()),
        ),
        ("scanned", Value::from(rows.len())),
        ("matched", Value::from(matched.len())),
        ("truncated", Value::Bool(truncated)),
        ("rows", Value::Array(shown)),
    ])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// 行の割り方が Python のテキストの読み方と同じこと（`\r\n` は 1 つ、`\r` だけも区切り、末尾の区切りのあとに
    /// 空の行を作らない、読めないバイトは U+FFFD）。上限を超えたら古い行から捨てる。
    #[test]
    fn lines_are_split_like_python_text_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.log");
        std::fs::write(&path, b"a\r\nb\rc\n\nd \xff\xfe e\r\r\nf").unwrap();
        let lines = tail_lines(&path, 100);
        assert_eq!(lines, ["a", "b", "c", "", "d \u{fffd}\u{fffd} e", "", "f"]);
        assert_eq!(tail_lines(&path, 2), ["", "f"]);
        std::fs::write(&path, b"one\n").unwrap();
        assert_eq!(tail_lines(&path, 10), ["one"]);
        assert!(tail_lines(&dir.path().join("missing.log"), 10).is_empty());
        assert!(tail_lines(dir.path(), 10).is_empty());
    }

    /// 絞り込みが `_log_row_matches` と同じこと（レベルは以上、無いレベルと null は 0、カテゴリは型まで同じもの、
    /// 語は本文・ロガー・例外を小文字にして探す。null の例外は `None` という文字になる）。
    #[test]
    fn rows_are_filtered_like_python() {
        let row = |value: Value| value.as_object().unwrap().clone();
        let warning =
            row(json!({"level": "WARNING", "category": "tts", "message": "Hi", "exc": null}));
        assert!(row_matches(&warning, 30, "", ""));
        assert!(!row_matches(&warning, 40, "", ""));
        assert!(row_matches(&warning, 10, "tts", "none"));
        assert!(!row_matches(&warning, 10, "voice", ""));
        assert!(row_matches(&warning, 10, "", "hi"));
        let numbered = row(json!({"level": "INFO", "category": 5}));
        assert!(!row_matches(&numbered, 10, "5", ""));
        let levelless = row(json!({"message": "x"}));
        assert!(!row_matches(&levelless, 10, "", ""));
        assert_eq!(level_number("info"), 0);
        assert_eq!(level_number("CRITICAL"), 50);
    }
}
