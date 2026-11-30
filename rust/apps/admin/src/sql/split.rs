//! SQL の文の分け方と、トランザクションの外で流す文の見分け方。Python の `webapp_admin/api/sql.py` の
//! `split_statements`・`_COMMENTS`・`_DOLLAR_TAG`・`_NON_TRANSACTIONAL`・`_is_non_transactional`。
//!
//! - 文の区切りの `;` は、文字列（`'…'`）・引用した識別子（`"…"`）・ドル引用（`$$…$$`・`$tag$…$tag$`）・
//!   コメント（`--`・入れ子の `/* */`）の中では効かない。`''`・`""` は中身のエスケープ。`\` はただの文字
//!   （standard_conforming_strings=on の前提。Python と同じ）
//! - 区切りは全部 ASCII なので、バイトで読んでも Python の文字の添字と同じところで切れる
//! - 前後の空白は Python の `str.strip()`（[`python::strip`]）。コメントだけの文は捨てる
//! - トランザクションの外へ逃がす文の見分け方（`_NON_TRANSACTIONAL`）は、Python の `re` の `IGNORECASE`・`\s`・`\b`
//!   の見方をそのまま手で書いた（Rust の正規表現の `\s`・`\b`・大文字小文字の見方は、Python と少し違うため）。
//!   語の文字は Bot の表（`python_char_classes.tsv` の `w`。Python 3.13 の `str.isalnum()` か `_`）、大文字小文字の
//!   見方は [`ignorecase_matches`]（基準 `sql_split` の `ignorecase` で、Python の答えと全部の文字について比べる）

use std::sync::OnceLock;

use crate::python;

/// Python の `re` の語の文字の表（Bot と同じ。Python 3.13 の答え）。
const CLASSES_TSV: &str = include_str!("../../../../crates/sycs-core/src/python_char_classes.tsv");

/// 語の文字（`w`）の範囲。
fn word_ranges() -> &'static [(u32, u32)] {
    static RANGES: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    RANGES.get_or_init(|| {
        let mut ranges: Vec<(u32, u32)> = CLASSES_TSV
            .lines()
            .filter_map(|line| {
                let mut parts = line.trim_end().split('\t');
                if parts.next()? != "w" {
                    return None;
                }
                let start = u32::from_str_radix(parts.next()?, 16).ok()?;
                let end = u32::from_str_radix(parts.next()?, 16).ok()?;
                Some((start, end))
            })
            .collect();
        ranges.sort_unstable();
        ranges
    })
}

/// Python の `re` の `\w`（`str.isalnum()` か `_`）。
pub fn is_word(c: char) -> bool {
    let code = u32::from(c);
    let ranges = word_ranges();
    let after = ranges.partition_point(|(start, _)| *start <= code);
    after > 0 && code <= ranges[after - 1].1
}

/// Python の `re` の `\s`（`str.isspace()`）。
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// `bytes` の `from` から先で、最初に `needle` が現れる位置。
fn find(bytes: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > bytes.len() {
        return None;
    }
    bytes[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|at| at + from)
}

/// `_DOLLAR_TAG.match(script, i)`（`\$([A-Za-z_][A-Za-z0-9_]*)?\$`）。当たればタグの終わり（`$` の次）。
fn dollar_tag(bytes: &[u8], i: usize) -> Option<usize> {
    let mut j = i + 1;
    if bytes
        .get(j)
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
    {
        j += 1;
        while bytes
            .get(j)
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            j += 1;
        }
    }
    (bytes.get(j) == Some(&b'$')).then_some(j + 1)
}

/// `split_statements(script)`。`;` で文に切り分け、前後の空白を落とし、コメントだけの文を捨てる。
pub fn split_statements(script: &str) -> Vec<String> {
    let bytes = script.as_bytes();
    let n = bytes.len();
    let mut pieces: Vec<(usize, usize)> = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < n {
        let ch = bytes[i];
        if bytes[i..].starts_with(b"--") {
            i = find(bytes, b"\n", i).map_or(n, |end| end + 1);
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            let mut depth: i64 = 0;
            let mut j = i;
            while j < n {
                if bytes[j..].starts_with(b"/*") {
                    depth += 1;
                    j += 2;
                } else if bytes[j..].starts_with(b"*/") {
                    depth -= 1;
                    j += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    j += 1;
                }
            }
            i = j;
            continue;
        }
        if ch == b'\'' || ch == b'"' {
            let mut j = i + 1;
            while j < n {
                if bytes[j] == ch {
                    // '' と "" は中身のエスケープ。
                    if j + 1 < n && bytes[j + 1] == ch {
                        j += 2;
                        continue;
                    }
                    j += 1;
                    break;
                }
                j += 1;
            }
            i = j;
            continue;
        }
        if ch == b'$'
            && let Some(tag_end) = dollar_tag(bytes, i)
        {
            let tag = &bytes[i..tag_end];
            i = find(bytes, tag, tag_end).map_or(n, |end| end + tag.len());
            continue;
        }
        if ch == b';' {
            pieces.push((start, i));
            start = i + 1;
            i += 1;
            continue;
        }
        i += 1;
    }
    pieces.push((start, n));
    pieces
        .into_iter()
        .map(|(from, to)| &script[from..to])
        .filter(|piece| !python::strip(&strip_comments(piece)).is_empty())
        .map(|piece| python::strip(piece).to_string())
        .collect()
}

/// `_COMMENTS.sub("", text)`（`--[^\n]*|/\*.*?\*/`。`re.S`。`/*` は入れ子にせず、最初の `*/` まで）。
pub fn strip_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut out: Vec<u8> = Vec::with_capacity(n);
    let mut i = 0;
    while i < n {
        if bytes[i..].starts_with(b"--") {
            i = find(bytes, b"\n", i).unwrap_or(n);
            continue;
        }
        if bytes[i..].starts_with(b"/*")
            && let Some(end) = find(bytes, b"*/", i + 2)
        {
            i = end + 2;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    // 落としたのは ASCII で始まり ASCII で終わるところだけなので、残りは元のまま UTF-8。
    String::from_utf8_lossy(&out).into_owned()
}

/// Python の `re.IGNORECASE`（Unicode）で、パターンの英字 `letter`（小文字）に `c` が当たるか。
///
/// sre は 1 文字の小文字（`Py_UNICODE_TOLOWER`）で比べ、`i`・`s` などには同じに見る文字を足している
/// （`sre_compile._ignorecase_fixes`）。英字に当たる英字以外の文字は、`İ`（U+0130）と `ı`（U+0131）が `i`、
/// `ſ`（U+017F）が `s`、ケルビンの記号（U+212A）が `k` だけ（基準の `ignorecase` で全部の文字を確かめる）。
pub fn ignorecase_matches(letter: char, c: char) -> bool {
    if c.to_ascii_lowercase() == letter {
        return true;
    }
    matches!(
        (letter, c),
        ('i', '\u{130}' | '\u{131}') | ('s', '\u{17f}') | ('k', '\u{212a}')
    )
}

/// `chars[at..]` が語 `word`（大文字）に当たれば、その終わり。
fn keyword(chars: &[char], at: usize, word: &str) -> Option<usize> {
    let mut pos = at;
    for letter in word.chars() {
        let c = *chars.get(pos)?;
        if !ignorecase_matches(letter.to_ascii_lowercase(), c) {
            return None;
        }
        pos += 1;
    }
    Some(pos)
}

/// `\s+`（1 つ以上の空白。続く語は空白でないので、全部読むのと同じ）。
fn spaces(chars: &[char], at: usize) -> Option<usize> {
    let mut pos = at;
    while chars.get(pos).is_some_and(|c| is_space(*c)) {
        pos += 1;
    }
    (pos > at).then_some(pos)
}

/// 語のあとの `\b`（語の最後は語の文字なので、次が語の文字でなければ境）。
fn word_end(chars: &[char], at: usize) -> bool {
    chars.get(at).is_none_or(|c| !is_word(*c))
}

/// 語を空白でつないだ並び（`CREATE\s+DATABASE\b` など）。
fn phrase(chars: &[char], at: usize, words: &[&str]) -> bool {
    let mut pos = at;
    for (index, word) in words.iter().enumerate() {
        if index > 0 {
            let Some(next) = spaces(chars, pos) else {
                return false;
            };
            pos = next;
        }
        let Some(end) = keyword(chars, pos, word) else {
            return false;
        };
        pos = end;
    }
    word_end(chars, pos)
}

/// `(CREATE|DROP)\s+(UNIQUE\s+)?INDEX\s+CONCURRENTLY\b`。
fn index_concurrently(chars: &[char], at: usize) -> bool {
    let Some(pos) = keyword(chars, at, "CREATE").or_else(|| keyword(chars, at, "DROP")) else {
        return false;
    };
    let Some(mut pos) = spaces(chars, pos) else {
        return false;
    };
    if let Some(unique) = keyword(chars, pos, "UNIQUE")
        && let Some(after) = spaces(chars, unique)
    {
        pos = after;
    }
    phrase(chars, pos, &["INDEX", "CONCURRENTLY"])
}

/// `REINDEX\s+.*\bCONCURRENTLY\b`（`.` は改行に当たらない）。
///
/// 空白の続きの終わりを `s1` とすると、`CONCURRENTLY` が始まれるのは `s1` から、`s1` のあとの最初の改行までの間
/// （空白の続きの途中は空白なので語が始まらない）。始まりの前は語の文字でないこと（`\b`）。
fn reindex_concurrently(chars: &[char], at: usize) -> bool {
    let Some(after) = keyword(chars, at, "REINDEX") else {
        return false;
    };
    let Some(s1) = spaces(chars, after) else {
        return false;
    };
    let line_end = (s1..chars.len())
        .find(|pos| chars[*pos] == '\n')
        .unwrap_or(chars.len());
    (s1..=line_end).any(|pos| {
        !is_word(chars[pos - 1])
            && keyword(chars, pos, "CONCURRENTLY").is_some_and(|end| word_end(chars, end))
    })
}

/// `_NON_TRANSACTIONAL.match(text)`（トランザクションの中では流せない文か）。
pub fn non_transactional(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut at = 0;
    while chars.get(at).is_some_and(|c| is_space(*c)) {
        at += 1;
    }
    let phrases: [&[&str]; 6] = [
        &["VACUUM"],
        &["CREATE", "DATABASE"],
        &["DROP", "DATABASE"],
        &["CREATE", "TABLESPACE"],
        &["DROP", "TABLESPACE"],
        &["ALTER", "SYSTEM"],
    ];
    phrases.iter().any(|words| phrase(&chars, at, words))
        || index_concurrently(&chars, at)
        || reindex_concurrently(&chars, at)
}

/// `_is_non_transactional(statements, write)`。書き込みで 1 文だけのとき、先頭のコメントを落として見る
/// （実行は原文のまま）。
pub fn is_non_transactional(statements: &[String], write: bool) -> bool {
    write && statements.len() == 1 && non_transactional(&strip_comments(&statements[0]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(script: &str) -> Vec<String> {
        split_statements(script)
    }

    /// Python のテスト（2026-11-30 に消した tests/test_admin_sql.py の SplitStatementsTests）と同じ答え。
    #[test]
    fn statements_are_split_like_python() {
        assert_eq!(split("SELECT 1; SELECT 2"), ["SELECT 1", "SELECT 2"]);
        assert_eq!(split("SELECT ';'; SELECT 2;"), ["SELECT ';'", "SELECT 2"]);
        assert_eq!(
            split("SELECT 'it''s'; SELECT 2;"),
            ["SELECT 'it''s'", "SELECT 2"]
        );
        assert_eq!(
            split("SELECT 'a\\'; SELECT 2;"),
            ["SELECT 'a\\'", "SELECT 2"]
        );
        assert_eq!(
            split("SELECT \"a;b\"; SELECT 2"),
            ["SELECT \"a;b\"", "SELECT 2"]
        );
        assert_eq!(
            split("SELECT $$a;b$$; SELECT 2"),
            ["SELECT $$a;b$$", "SELECT 2"]
        );
        assert_eq!(
            split("SELECT $t$a;b$t$; SELECT 2"),
            ["SELECT $t$a;b$t$", "SELECT 2"]
        );
        assert_eq!(split("-- a;b\nSELECT 1;"), ["-- a;b\nSELECT 1"]);
        assert_eq!(split("/* a;b */ SELECT 1;"), ["/* a;b */ SELECT 1"]);
        assert!(split("-- just a comment\n;").is_empty());
        assert!(split("").is_empty());
        assert!(split("   ;;; ").is_empty());
    }

    /// 管理用の文の見分け方（Python のテストの NonTransactionalPatternTests）。
    #[test]
    fn administrative_statements_are_recognised_like_python() {
        for text in [
            "VACUUM",
            "  vacuum ANALYZE t",
            "CREATE DATABASE foo",
            "DROP DATABASE foo",
            "CREATE TABLESPACE ts LOCATION '/x'",
            "DROP TABLESPACE ts",
            "ALTER SYSTEM SET work_mem = '64MB'",
            "CREATE INDEX CONCURRENTLY idx ON t(a)",
            "CREATE UNIQUE INDEX CONCURRENTLY idx ON t(a)",
            "DROP INDEX CONCURRENTLY idx",
            "REINDEX TABLE CONCURRENTLY t",
        ] {
            assert!(non_transactional(text), "{text}");
        }
        for text in [
            "SELECT 1",
            "UPDATE t SET a = 1",
            "DELETE FROM t",
            "DROP TABLE t",
            "CREATE TABLE t(a int)",
            "CREATE INDEX idx ON t(a)",
            "REINDEX TABLE t",
            "VACUUMX",
            "REINDEX TABLE\nCONCURRENTLY t",
        ] {
            assert!(!non_transactional(text), "{text}");
        }
        let one = vec!["-- 定期整理\nVACUUM t".to_string()];
        assert!(is_non_transactional(&one, true));
        assert!(!is_non_transactional(&one, false));
        let two = vec!["VACUUM".to_string(), "VACUUM".to_string()];
        assert!(!is_non_transactional(&two, true));
    }
}
