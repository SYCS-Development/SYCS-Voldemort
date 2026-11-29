//! Python の `json.loads`（文字を読むとき。CPython 3.13 の C の `_json` の scanner）と
//! `json.dumps(value, ensure_ascii=False)` の写し。地震のリプレイ（`earthquake_replay`）と、Bot への依頼の中身を書く
//! ところが使う。
//!
//! 貼られた電文を Python と同じに読み、読めないときは Python と同じ文（`Expecting value: line 1 column 1 (char 0)`
//! など。誤りの文と位置は C の scanner の `raise_errmsg`、行と列は `JSONDecodeError` の数え方）を返し、Bot への依頼には
//! Python と同じ文字を書く。serde_json では揃わないところ:
//!
//! - 誤りの文と位置（位置は文字の数で数える）。末尾の `,`（`Illegal trailing comma before end of …`。3.13 から）も
//! - `NaN`・`Infinity`・`-Infinity` を読み、書くときも同じ綴り
//! - 整数は桁を全部持つ（64 ビットを超えても丸めない）。4300 桁を超えたら Python の `ValueError` の文
//! - 同じ鍵が 2 度あれば、後の値を最初の位置に（Python の dict と同じ）
//! - 書き方は `json.dumps` の既定の区切り（`", "`・`": "`）。ASCII 以外はそのまま、小数は Python の `repr`
//!
//! Python と違うところ:
//!
//! - 単独のサロゲート（`"\ud800"`）は Rust の文字列に入らないので U+FFFD に置き換え、印を立てる
//!   （[`Loaded::lone_surrogate`]。Python はそのまま読み、Bot への依頼を書くところで UTF-8 にできずに落ちる）
//! - 入れ子の深さは [`MAX_DEPTH`] まで（Python は C の再帰の上限で `RecursionError`。上限から呼び出しの深さを引いた
//!   ところで止まるので、境目は少し違う）。読むのも書くのも再帰しない（深い入れ子でスタックを使い切らない）

use std::collections::HashMap;

use serde_json::Value;

use crate::python;

/// 入れ子の深さの上限（CPython 3.13 の Linux の `Py_C_RECURSION_LIMIT`）。
pub const MAX_DEPTH: usize = 10_000;
/// 整数の桁の上限（`sys.get_int_max_str_digits()` の既定）。
pub const MAX_INT_DIGITS: usize = 4300;

/// 文字を書く形（`ensure_ascii=False`。区切りは文字には出ない）。
const STRING_STYLE: python::Style = python::Style {
    ensure_ascii: false,
    item_separator: ", ",
    key_separator: ": ",
};

/// Python の値（`json.loads` の答え）。
#[derive(Clone, Debug, PartialEq)]
pub enum PyJson {
    /// `None`。
    Null,
    /// `True`・`False`。
    Bool(bool),
    /// `int`（10 進。`-` が付くこともある。前の 0 は無く、`-0` は `0`）。
    Int(String),
    /// `float`。
    Float(f64),
    /// `str`。
    Str(String),
    /// `list`。
    List(Vec<PyJson>),
    /// `dict`（入れた順）。
    Dict(Vec<(String, PyJson)>),
}

impl PyJson {
    /// Python の型の名前（例外の文に使う）。
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "NoneType",
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::Str(_) => "str",
            Self::List(_) => "list",
            Self::Dict(_) => "dict",
        }
    }

    /// 辞書か（`isinstance(value, dict)`）。
    pub fn is_dict(&self) -> bool {
        matches!(self, Self::Dict(_))
    }

    /// 辞書の値（`value.get(key)`。辞書でなければ `None`）。
    pub fn get(&self, key: &str) -> Option<&PyJson> {
        match self {
            Self::Dict(items) => items.iter().find(|(name, _)| name == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

/// 読めなかったわけ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// `json.JSONDecodeError`（`str(exc)`。`ValueError` の仲間）。
    Decode(String),
    /// `ValueError`（整数の桁が多すぎる）。
    Value(String),
    /// `RecursionError`（入れ子が深すぎる）。
    Recursion(String),
}

/// 読めたもの。
#[derive(Clone, Debug, PartialEq)]
pub struct Loaded {
    /// 値。
    pub value: PyJson,
    /// 単独のサロゲートを U+FFFD に置き換えたか。
    pub lone_surrogate: bool,
}

/// 読むのをやめたところ。
#[derive(Clone, Copy, Debug)]
enum Stop {
    /// `raise_errmsg(文, 位置)`。
    Decode(&'static str, usize),
    /// その位置に値が無い（C の scanner の `StopIteration`。いちばん外で `Expecting value` になる）。
    Missing(usize),
    /// 整数の桁が多すぎる（桁の数）。
    Digits(usize),
    /// 入れ子が深すぎる（`object` か `array`）。
    Deep(&'static str),
}

/// `\u` の 4 桁が読めないとき。
const INVALID_UNICODE: &str = "Invalid \\uXXXX escape";

/// 開いたままの入れ物。
enum Frame {
    List(Vec<PyJson>),
    Dict {
        items: Vec<(String, PyJson)>,
        index: HashMap<String, usize>,
        key: String,
    },
}

impl Frame {
    /// 閉じた入れ物の値。
    fn finish(self) -> PyJson {
        match self {
            Self::List(items) => PyJson::List(items),
            Self::Dict { items, .. } => PyJson::Dict(items),
        }
    }
}

/// 読み手。
struct Parser {
    chars: Vec<char>,
    lone_surrogate: bool,
}

impl Parser {
    fn at(&self, i: usize) -> Option<char> {
        self.chars.get(i).copied()
    }

    /// 空白（` `・`\t`・`\n`・`\r`）を飛ばした位置。
    fn skip_ws(&self, mut i: usize) -> usize {
        while matches!(self.at(i), Some(' ' | '\t' | '\n' | '\r')) {
            i += 1;
        }
        i
    }

    /// `i` から `word` がそのまま並んでいるか。
    fn word(&self, i: usize, word: &str) -> bool {
        word.chars()
            .enumerate()
            .all(|(k, c)| self.at(i + k) == Some(c))
    }

    /// `i` からの 4 桁の 16 進（ASCII の 0〜9・a〜f・A〜F）。読めなければ `None`。
    fn hex4(&self, i: usize) -> Option<u32> {
        let mut code = 0u32;
        for k in 0..4 {
            code = (code << 4) | self.at(i + k)?.to_digit(16)?;
        }
        Some(code)
    }

    /// `scanstring_unicode`（`start` は開きの `"` の次）。文字と、閉じの `"` の次の位置。
    fn string(&mut self, start: usize) -> Result<(String, usize), Stop> {
        let len = self.chars.len();
        let unterminated = Stop::Decode("Unterminated string starting at", start - 1);
        let mut out = String::new();
        let mut end = start;
        loop {
            let mut next = end;
            while next < len && !matches!(self.chars[next], '"' | '\\') {
                if u32::from(self.chars[next]) <= 0x1f {
                    return Err(Stop::Decode("Invalid control character at", next));
                }
                next += 1;
            }
            if next >= len {
                return Err(unterminated);
            }
            out.extend(&self.chars[end..next]);
            let quote = self.chars[next] == '"';
            next += 1;
            if quote {
                return Ok((out, next));
            }
            if next == len {
                return Err(unterminated);
            }
            let escape = self.chars[next];
            if escape != 'u' {
                end = next + 1;
                let c = match escape {
                    '"' => '"',
                    '\\' => '\\',
                    '/' => '/',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    _ => return Err(Stop::Decode("Invalid \\escape", end - 2)),
                };
                out.push(c);
                continue;
            }
            next += 1;
            end = next + 4;
            if end >= len {
                return Err(Stop::Decode(INVALID_UNICODE, next - 1));
            }
            let Some(mut code) = self.hex4(next) else {
                return Err(Stop::Decode(INVALID_UNICODE, end - 5));
            };
            let high = (0xD800..=0xDBFF).contains(&code);
            if high && end + 6 < len && self.chars[end] == '\\' && self.chars[end + 1] == 'u' {
                let Some(low) = self.hex4(end + 2) else {
                    return Err(Stop::Decode(INVALID_UNICODE, end + 1));
                };
                if (0xDC00..=0xDFFF).contains(&low) {
                    code = 0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                    end += 6;
                }
            }
            match char::from_u32(code) {
                Some(c) => out.push(c),
                None => {
                    self.lone_surrogate = true;
                    out.push('\u{fffd}');
                }
            }
        }
    }

    /// `_match_number_unicode`。
    fn number(&self, start: usize) -> Result<(PyJson, usize), Stop> {
        let len = self.chars.len();
        let digit = |i: usize| self.at(i).is_some_and(|c| c.is_ascii_digit());
        let mut idx = start;
        if self.at(idx) == Some('-') {
            idx += 1;
            if idx >= len {
                return Err(Stop::Missing(start));
            }
        }
        match self.at(idx) {
            Some('1'..='9') => {
                idx += 1;
                while digit(idx) {
                    idx += 1;
                }
            }
            Some('0') => idx += 1,
            _ => return Err(Stop::Missing(start)),
        }
        let mut is_float = false;
        // 小数点は、すぐあとに数字があるときだけ（`1.` は整数の 1 のあとに余り）。
        if idx + 1 < len && self.chars[idx] == '.' && digit(idx + 1) {
            is_float = true;
            idx += 2;
            while digit(idx) {
                idx += 1;
            }
        }
        // 指数は、数字が 1 つでもあるときだけ（無ければ `e` の前まで戻す）。
        if idx + 1 < len && matches!(self.chars[idx], 'e' | 'E') {
            let e_start = idx;
            idx += 1;
            if idx + 1 < len && matches!(self.chars[idx], '-' | '+') {
                idx += 1;
            }
            while digit(idx) {
                idx += 1;
            }
            if digit(idx - 1) {
                is_float = true;
            } else {
                idx = e_start;
            }
        }
        let text: String = self.chars[start..idx].iter().collect();
        if is_float {
            // `PyFloat_FromString`（大きすぎれば無限大、小さすぎれば 0）。
            let value = text.parse::<f64>().unwrap_or(f64::NAN);
            return Ok((PyJson::Float(value), idx));
        }
        let (negative, digits) = match text.strip_prefix('-') {
            Some(digits) => (true, digits),
            None => (false, text.as_str()),
        };
        if digits.len() > MAX_INT_DIGITS {
            return Err(Stop::Digits(digits.len()));
        }
        let int = if negative && digits != "0" {
            format!("-{digits}")
        } else {
            digits.to_string()
        };
        Ok((PyJson::Int(int), idx))
    }

    /// 名前の決まった値（`null`・`true`・`false`・`NaN`・`Infinity`・`-Infinity`）か数。
    fn scalar(&self, idx: usize) -> Result<(PyJson, usize), Stop> {
        let words = [
            ("null", PyJson::Null),
            ("true", PyJson::Bool(true)),
            ("false", PyJson::Bool(false)),
            ("NaN", PyJson::Float(f64::NAN)),
            ("Infinity", PyJson::Float(f64::INFINITY)),
            ("-Infinity", PyJson::Float(f64::NEG_INFINITY)),
        ];
        for (word, value) in words {
            if self.word(idx, word) {
                return Ok((value, idx + word.len()));
            }
        }
        self.number(idx)
    }

    /// 辞書の鍵と `:`（`at` は鍵の `"` のはずの位置）。鍵と、値の始まりの位置。
    fn key(&mut self, at: usize) -> Result<(String, usize), Stop> {
        if self.at(at) != Some('"') {
            let message = "Expecting property name enclosed in double quotes";
            return Err(Stop::Decode(message, at));
        }
        let (key, after) = self.string(at + 1)?;
        let colon = self.skip_ws(after);
        if self.at(colon) != Some(':') {
            return Err(Stop::Decode("Expecting ':' delimiter", colon));
        }
        Ok((key, self.skip_ws(colon + 1)))
    }

    /// `scan_once_unicode`（入れ物は積んで読む。再帰しない）。値と、その次の位置。
    fn value(&mut self, start: usize) -> Result<(PyJson, usize), Stop> {
        let mut stack: Vec<Frame> = Vec::new();
        let mut idx = start;
        loop {
            let (mut value, mut next) = match self.at(idx) {
                None => return Err(Stop::Missing(idx)),
                Some('"') => {
                    let (text, next) = self.string(idx + 1)?;
                    (PyJson::Str(text), next)
                }
                Some(open @ ('{' | '[')) => {
                    let object = open == '{';
                    if stack.len() >= MAX_DEPTH {
                        return Err(Stop::Deep(if object { "object" } else { "array" }));
                    }
                    let inner = self.skip_ws(idx + 1);
                    let close = if object { '}' } else { ']' };
                    if self.at(inner) == Some(close) {
                        let empty = if object {
                            PyJson::Dict(Vec::new())
                        } else {
                            PyJson::List(Vec::new())
                        };
                        (empty, inner + 1)
                    } else if object {
                        let (key, after) = self.key(inner)?;
                        let index = HashMap::new();
                        stack.push(Frame::Dict {
                            items: Vec::new(),
                            index,
                            key,
                        });
                        idx = after;
                        continue;
                    } else {
                        stack.push(Frame::List(Vec::new()));
                        idx = inner;
                        continue;
                    }
                }
                Some(_) => self.scalar(idx)?,
            };
            // 読めた値を入れ物に入れる。閉じた入れ物は、その値として外側へ。
            loop {
                let Some(frame) = stack.last_mut() else {
                    return Ok((value, next));
                };
                let close = match frame {
                    Frame::List(items) => {
                        items.push(value);
                        ']'
                    }
                    Frame::Dict { items, index, key } => {
                        let key = std::mem::take(key);
                        match index.get(&key) {
                            Some(&at) => items[at].1 = value,
                            None => {
                                index.insert(key.clone(), items.len());
                                items.push((key, value));
                            }
                        }
                        '}'
                    }
                };
                let after = self.skip_ws(next);
                if self.at(after) == Some(close)
                    && let Some(done) = stack.pop()
                {
                    value = done.finish();
                    next = after + 1;
                    continue;
                }
                if self.at(after) != Some(',') {
                    return Err(Stop::Decode("Expecting ',' delimiter", after));
                }
                let following = self.skip_ws(after + 1);
                if self.at(following) == Some(close) {
                    let message = if close == '}' {
                        "Illegal trailing comma before end of object"
                    } else {
                        "Illegal trailing comma before end of array"
                    };
                    return Err(Stop::Decode(message, after));
                }
                idx = match stack.last_mut() {
                    Some(Frame::Dict { key, .. }) => {
                        let (name, begin) = self.key(following)?;
                        *key = name;
                        begin
                    }
                    _ => following,
                };
                break;
            }
        }
    }

    /// `json.loads` の全体（先頭の BOM、前後の空白、余りの文字）。
    fn document(&mut self) -> Result<PyJson, Stop> {
        if self.at(0) == Some('\u{feff}') {
            let message = "Unexpected UTF-8 BOM (decode using utf-8-sig)";
            return Err(Stop::Decode(message, 0));
        }
        let start = self.skip_ws(0);
        let (value, end) = self.value(start)?;
        let end = self.skip_ws(end);
        if end != self.chars.len() {
            return Err(Stop::Decode("Extra data", end));
        }
        Ok(value)
    }

    /// `JSONDecodeError` の文（`文: line 行 column 列 (char 位置)`）。
    fn located(&self, message: &str, pos: usize) -> String {
        let before = &self.chars[..pos.min(self.chars.len())];
        let line = before.iter().filter(|c| **c == '\n').count() + 1;
        let column = match before.iter().rposition(|c| *c == '\n') {
            Some(newline) => pos - newline,
            None => pos + 1,
        };
        format!("{message}: line {line} column {column} (char {pos})")
    }

    /// 読むのをやめたわけを、Python の例外の文にする。
    fn failure(&self, stop: Stop) -> LoadError {
        match stop {
            Stop::Decode(message, pos) => LoadError::Decode(self.located(message, pos)),
            Stop::Missing(pos) => LoadError::Decode(self.located("Expecting value", pos)),
            Stop::Digits(count) => LoadError::Value(format!(
                "Exceeds the limit ({MAX_INT_DIGITS} digits) for integer string conversion: \
                 value has {count} digits; use sys.set_int_max_str_digits() to increase the limit"
            )),
            Stop::Deep(kind) => LoadError::Recursion(format!(
                "maximum recursion depth exceeded while decoding a JSON {kind} from a unicode string"
            )),
        }
    }
}

/// `json.loads(text)`（`text` は文字。Python の `str`）。
pub fn loads(text: &str) -> Result<Loaded, LoadError> {
    let mut parser = Parser {
        chars: text.chars().collect(),
        lone_surrogate: false,
    };
    match parser.document() {
        Ok(value) => Ok(Loaded {
            value,
            lone_surrogate: parser.lone_surrogate,
        }),
        Err(stop) => Err(parser.failure(stop)),
    }
}

/// 文字を JSON の文字にする（`ensure_ascii=False`）。
fn string(text: &str) -> String {
    python::dumps(&Value::String(text.to_string()), STRING_STYLE)
}

/// 小数の書き方（`NaN`・`Infinity`・`-Infinity`。ほかは Python の `repr`）。
fn float(x: f64) -> String {
    if x.is_nan() {
        "NaN".to_string()
    } else if x.is_infinite() {
        let word = if x > 0.0 { "Infinity" } else { "-Infinity" };
        word.to_string()
    } else {
        python::float_repr(x)
    }
}

/// 書く途中のもの。
enum Piece<'a> {
    Value(&'a PyJson),
    Text(&'static str),
    Key(&'a str),
}

/// `json.dumps(value, ensure_ascii=False)`（区切りは `", "`・`": "`。再帰しない）。
pub fn dumps(value: &PyJson) -> String {
    let mut out = String::new();
    let mut todo = vec![Piece::Value(value)];
    while let Some(piece) = todo.pop() {
        let value = match piece {
            Piece::Text(text) => {
                out.push_str(text);
                continue;
            }
            Piece::Key(key) => {
                out.push_str(&string(key));
                out.push_str(": ");
                continue;
            }
            Piece::Value(value) => value,
        };
        match value {
            PyJson::Null => out.push_str("null"),
            PyJson::Bool(true) => out.push_str("true"),
            PyJson::Bool(false) => out.push_str("false"),
            PyJson::Int(digits) => out.push_str(digits),
            PyJson::Float(x) => out.push_str(&float(*x)),
            PyJson::Str(text) => out.push_str(&string(text)),
            PyJson::List(items) if items.is_empty() => out.push_str("[]"),
            PyJson::Dict(items) if items.is_empty() => out.push_str("{}"),
            PyJson::List(items) => {
                todo.push(Piece::Text("]"));
                for (i, item) in items.iter().enumerate().rev() {
                    todo.push(Piece::Value(item));
                    if i > 0 {
                        todo.push(Piece::Text(", "));
                    }
                }
                todo.push(Piece::Text("["));
            }
            PyJson::Dict(items) => {
                todo.push(Piece::Text("}"));
                for (i, (key, item)) in items.iter().enumerate().rev() {
                    todo.push(Piece::Value(item));
                    todo.push(Piece::Key(key.as_str()));
                    if i > 0 {
                        todo.push(Piece::Text(", "));
                    }
                }
                todo.push(Piece::Text("{"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_error(text: &str) -> String {
        match loads(text) {
            Err(LoadError::Decode(message)) => message,
            other => panic!("{text:?} が読めてしまった: {other:?}"),
        }
    }

    /// よくある誤りの文と位置が Python と同じ形であること（行と列の数え方も）。基準 `dev_local` の
    /// `eq_replay_json_errors_*` が本物の Python と比べる。
    #[test]
    fn errors_name_the_place_like_python() {
        assert_eq!(
            decode_error(""),
            "Expecting value: line 1 column 1 (char 0)"
        );
        assert_eq!(
            decode_error("{"),
            "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"
        );
        assert_eq!(
            decode_error("[1,]"),
            "Illegal trailing comma before end of array: line 1 column 3 (char 2)"
        );
        assert_eq!(decode_error("{} x"), "Extra data: line 1 column 4 (char 3)");
        assert_eq!(decode_error("01"), "Extra data: line 1 column 2 (char 1)");
        assert_eq!(
            decode_error("\"abc"),
            "Unterminated string starting at: line 1 column 1 (char 0)"
        );
        assert_eq!(
            decode_error("{\n  \"a\": 1\n  \"b\": 2\n}"),
            "Expecting ',' delimiter: line 3 column 3 (char 13)"
        );
        assert_eq!(
            decode_error("\"\\u12\""),
            "Invalid \\uXXXX escape: line 1 column 3 (char 2)"
        );
    }

    /// 読んだ値を Python と同じ文字に書き戻すこと（小数の repr・NaN・大きい整数・同じ鍵・サロゲートの組・ASCII 以外）。
    #[test]
    fn values_round_trip_like_python() {
        let text = "{\"a\": [1.0, 1e5, -0.0, NaN, -Infinity, 123456789012345678901234], \
                    \"b\": \"\\u00e9\\ud83d\\ude00\\n\", \"a\": {}, \"c\": -0}";
        let loaded = loads(text).unwrap();
        assert!(!loaded.lone_surrogate);
        assert_eq!(
            dumps(&loaded.value),
            "{\"a\": {}, \"b\": \"é😀\\n\", \"c\": 0}"
        );
        let list = loads("[1.0, 1e5, -0.0, NaN, -Infinity, 123456789012345678901234, []]").unwrap();
        assert_eq!(
            dumps(&list.value),
            "[1.0, 100000.0, -0.0, NaN, -Infinity, 123456789012345678901234, []]"
        );
        let lone = loads("\"\\ud800x\"").unwrap();
        assert!(lone.lone_surrogate);
        let digits = format!("[{}]", "7".repeat(MAX_INT_DIGITS + 1));
        assert!(matches!(loads(&digits), Err(LoadError::Value(_))));
        let deep = format!("{}{}", "[".repeat(MAX_DEPTH + 1), "]".repeat(MAX_DEPTH + 1));
        assert!(matches!(loads(&deep), Err(LoadError::Recursion(_))));
        let fine = format!("{}{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
        assert_eq!(dumps(&loads(&fine).unwrap().value).len(), 2 * MAX_DEPTH);
    }
}
