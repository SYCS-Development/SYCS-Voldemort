//! Python の JSON の値（`json.loads` が返すもの）と、その値に当てる Python の組み込みの振る舞い（`str()`・`float()`・
//! `int()`・真偽・`dict.get`）。Python の `webapp/forecast_utils.py` の `json_dumps`・`json_loads`・
//! `extract_first_json_object` の写し（W3-6）。
//!
//! LLM の答えと、DB の JSON の列（`news_headlines_json` など）を読むのに使う。serde_json の値では Python と同じ答えに
//! ならないところがあるので、自分で読む（計画 5.6 の 2.。基準 `forecast_signals` で確かめる）:
//!
//! - `NaN`・`Infinity`・`-Infinity` を読む（Python の `json.loads` は読む。serde_json は読めない）
//! - 重なった鍵は、最初に出てきた場所に最後の値（Python の dict と同じ）
//! - 64 ビットに収まらない整数は桁のまま持つ（serde_json は小数にする）。4300 桁を超える整数は、Python と同じく
//!   `ValueError`（`int` の桁の上限。`json.JSONDecodeError` ではないので、`extract_first_json_object` も拾わない）
//! - 小数は Python の `float()` と同じく、10 進から最も近い倍精度（大きすぎれば無限大）
//!
//! Python と違うところ（HANDBACK の「Python と変えたところ」）: 入れ子は 200 段まで（それより深いものは読めない JSON
//! として扱う。Python は C の再帰の上限まで読み、超えると `RecursionError`）。対になっていないサロゲート（`\ud800`）は
//! U+FFFD にする（Rust の文字列には入らない。Python はそのまま持ち、DB に書くときに落ちる）。

use serde_json::{Map, Number, Value};
use sycs_core::python_repr::{repr_float, repr_str};
use sycs_web::proxy::python_strip;

use super::pymath::int_text;
use super::utils::python_float_str;
use super::value::PyValue;
use crate::errors::Crash;

/// 入れ子の深さの上限（外から来た値を再帰でたどるので、浅く止める。モジュールの説明）。
pub const MAX_DEPTH: usize = 200;

/// Python の `int` の 10 進の桁の上限（`sys.get_int_max_str_digits()` の既定）。
pub const INT_MAX_STR_DIGITS: usize = 4300;

/// Python の値（`json.loads` が返す型だけ）。
#[derive(Clone, Debug, PartialEq)]
pub enum PyJson {
    /// `None`。
    None,
    /// `bool`。
    Bool(bool),
    /// 64 ビットに収まる `int`。
    Int(i64),
    /// 64 ビットに収まらない `int`（符号つきの 10 進。前の 0 は無い）。
    BigInt(String),
    /// `float`（NaN・無限大も持つ）。
    Float(f64),
    /// `str`。
    Str(String),
    /// `list`。
    List(Vec<PyJson>),
    /// `dict`（入れた順。鍵は重ならない）。
    Dict(Vec<(String, PyJson)>),
}

impl PyJson {
    /// 鍵と値の並びから辞書を作る（同じ鍵は後の値で置き換える）。
    pub fn dict(pairs: Vec<(&str, PyJson)>) -> Self {
        let mut dict = Self::Dict(Vec::with_capacity(pairs.len()));
        for (key, value) in pairs {
            dict.set(key, value);
        }
        dict
    }

    /// 文字。
    pub fn text(value: impl Into<String>) -> Self {
        Self::Str(value.into())
    }

    /// 小数か `None`。
    pub fn optional_float(value: Option<f64>) -> Self {
        value.map_or(Self::None, Self::Float)
    }

    /// 整数（10 進の文字から。64 ビットに収まれば [`PyJson::Int`]）。
    pub fn int_from_text(text: &str) -> Self {
        match text.parse::<i64>() {
            Ok(value) => Self::Int(value),
            Err(_) => Self::BigInt(text.to_string()),
        }
    }

    /// `type(value).__name__`。
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::None => "NoneType",
            Self::Bool(_) => "bool",
            Self::Int(_) | Self::BigInt(_) => "int",
            Self::Float(_) => "float",
            Self::Str(_) => "str",
            Self::List(_) => "list",
            Self::Dict(_) => "dict",
        }
    }

    /// Python の真偽（`None`・`False`・0・`0.0`・空の文字・空の並び・空の辞書は偽。NaN は真）。
    pub fn truthy(&self) -> bool {
        match self {
            Self::None => false,
            Self::Bool(flag) => *flag,
            Self::Int(value) => *value != 0,
            Self::BigInt(_) => true,
            Self::Float(value) => *value != 0.0,
            Self::Str(text) => !text.is_empty(),
            Self::List(items) => !items.is_empty(),
            Self::Dict(pairs) => !pairs.is_empty(),
        }
    }

    /// 辞書の鍵の値（辞書でなければ・鍵が無ければ `None`。`isinstance` で辞書と確かめたあとに使う）。
    pub fn get(&self, key: &str) -> Option<&PyJson> {
        match self {
            Self::Dict(pairs) => pairs.iter().find(|(name, _)| name == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// `value.get(key)`（辞書でなければ Python と同じ `AttributeError`）。
    pub fn attr_get(&self, key: &str) -> Result<Option<&PyJson>, Crash> {
        match self {
            Self::Dict(_) => Ok(self.get(key)),
            other => Err(no_get(other)),
        }
    }

    /// 辞書の組（辞書でなければ `None`）。
    pub fn as_dict(&self) -> Option<&[(String, PyJson)]> {
        match self {
            Self::Dict(pairs) => Some(pairs),
            _ => None,
        }
    }

    /// 並び（並びでなければ `None`）。
    pub fn as_list(&self) -> Option<&[PyJson]> {
        match self {
            Self::List(items) => Some(items),
            _ => None,
        }
    }

    /// 文字（文字でなければ `None`）。
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(text) => Some(text),
            _ => None,
        }
    }

    /// `dict[key] = value`（同じ鍵があればその場所で置き換え、無ければ後ろに足す。辞書でなければ何もしない）。
    pub fn set(&mut self, key: &str, value: PyJson) {
        if let Self::Dict(pairs) = self {
            match pairs.iter_mut().find(|(name, _)| name == key) {
                Some(slot) => slot.1 = value,
                None => pairs.push((key.to_string(), value)),
            }
        }
    }

    /// 辞書の鍵の値を書き換えられる形で（辞書でなければ・鍵が無ければ `None`）。
    pub fn get_mut(&mut self, key: &str) -> Option<&mut PyJson> {
        match self {
            Self::Dict(pairs) => pairs
                .iter_mut()
                .find(|(name, _)| name == key)
                .map(|(_, v)| v),
            _ => None,
        }
    }
}

/// `x.get` が無いときの `AttributeError`。
pub fn no_get(value: &PyJson) -> Crash {
    Crash::new(
        "AttributeError",
        format!("'{}' object has no attribute 'get'", value.type_name()),
    )
}

/// `json.loads` の失敗。
#[derive(Clone, Debug, PartialEq)]
pub enum LoadsError {
    /// `json.JSONDecodeError`（読めない JSON。理由はログにだけ出る）。
    Decode(String),
    /// それ以外の例外（4300 桁を超える整数の `ValueError`）。
    Raised(Crash),
}

impl std::fmt::Display for LoadsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Decode(reason) => f.write_str(reason),
            Self::Raised(crash) => write!(f, "{}: {}", crash.kind, crash.message),
        }
    }
}

/// `json.loads(text)`（Python 3.13 の `json.decoder` と C の scanner の文法）。
pub fn loads(text: &str) -> Result<PyJson, LoadsError> {
    if text.starts_with('\u{feff}') {
        return Err(LoadsError::Decode(
            "Unexpected UTF-8 BOM (decode using utf-8-sig)".into(),
        ));
    }
    let chars: Vec<char> = text.chars().collect();
    let mut parser = Parser {
        chars: &chars,
        pos: 0,
    };
    parser.skip_whitespace();
    let value = parser.value(0)?;
    parser.skip_whitespace();
    if parser.pos != chars.len() {
        return Err(LoadsError::Decode("Extra data".into()));
    }
    Ok(value)
}

/// 文字の並びを読む係。
struct Parser<'a> {
    chars: &'a [char],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn decode(&self, reason: &str) -> LoadsError {
        LoadsError::Decode(format!("{reason}: char {}", self.pos))
    }

    /// JSON の空白（`[ \t\n\r]*`）を飛ばす。
    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.pos += 1;
        }
    }

    /// その文字の並びが続いていれば読み進める。
    fn literal(&mut self, word: &str) -> bool {
        let count = word.chars().count();
        let end = self.pos + count;
        if end <= self.chars.len() && self.chars[self.pos..end].iter().copied().eq(word.chars()) {
            self.pos = end;
            true
        } else {
            false
        }
    }

    fn value(&mut self, depth: usize) -> Result<PyJson, LoadsError> {
        match self.peek() {
            Some('"') => {
                self.pos += 1;
                Ok(PyJson::Str(self.string()?))
            }
            Some('{') => self.object(depth + 1),
            Some('[') => self.array(depth + 1),
            Some('n') if self.literal("null") => Ok(PyJson::None),
            Some('t') if self.literal("true") => Ok(PyJson::Bool(true)),
            Some('f') if self.literal("false") => Ok(PyJson::Bool(false)),
            Some('N') if self.literal("NaN") => Ok(PyJson::Float(f64::NAN)),
            Some('I') if self.literal("Infinity") => Ok(PyJson::Float(f64::INFINITY)),
            Some('-') if self.literal("-Infinity") => Ok(PyJson::Float(f64::NEG_INFINITY)),
            Some('-' | '0'..='9') => self.number(),
            _ => Err(self.decode("Expecting value")),
        }
    }

    /// C の `_match_number_unicode`（`-?(0|[1-9]\d*)(\.\d+)?([eE][-+]?\d+)?`。小数点と指数は、続きが数字のときだけ
    /// 数の一部にする）。
    fn number(&mut self) -> Result<PyJson, LoadsError> {
        let start = self.pos;
        let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        match self.peek() {
            Some('1'..='9') => {
                while digit(self.peek()) {
                    self.pos += 1;
                }
            }
            Some('0') => self.pos += 1,
            _ => {
                self.pos = start;
                return Err(self.decode("Expecting value"));
            }
        }
        let mut is_float = false;
        if self.peek() == Some('.') && digit(self.chars.get(self.pos + 1).copied()) {
            is_float = true;
            self.pos += 2;
            while digit(self.peek()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            let exponent_start = self.pos;
            self.pos += 1;
            if matches!(self.peek(), Some('-' | '+')) {
                self.pos += 1;
            }
            let digits_start = self.pos;
            while digit(self.peek()) {
                self.pos += 1;
            }
            if self.pos > digits_start {
                is_float = true;
            } else {
                self.pos = exponent_start;
            }
        }
        let text: String = self.chars[start..self.pos].iter().collect();
        if is_float {
            // Python の float()（10 進から最も近い倍精度。大きすぎれば無限大）。
            return text
                .parse::<f64>()
                .map(PyJson::Float)
                .map_err(|_| self.decode("Expecting value"));
        }
        let digits = text.trim_start_matches('-').len();
        if digits > INT_MAX_STR_DIGITS {
            return Err(LoadsError::Raised(Crash::new(
                "ValueError",
                format!(
                    "Exceeds the limit ({INT_MAX_STR_DIGITS} digits) for integer string conversion: value has \
                     {digits} digits; use sys.set_int_max_str_digits() to increase the limit"
                ),
            )));
        }
        // "-0" は 0（Python の int）。
        if text == "-0" {
            return Ok(PyJson::Int(0));
        }
        Ok(PyJson::int_from_text(&text))
    }

    /// `\uXXXX` の 4 桁（読めなければ `None`）。
    fn hex4(&self, at: usize) -> Option<u32> {
        let digits = self.chars.get(at..at + 4)?;
        let text: String = digits.iter().collect();
        if !digits.iter().all(char::is_ascii_hexdigit) {
            return None;
        }
        u32::from_str_radix(&text, 16).ok()
    }

    /// 文字列（`"` の次から、閉じる `"` まで。strict: 制御文字はそのままでは置けない）。
    fn string(&mut self) -> Result<String, LoadsError> {
        let mut out = String::new();
        loop {
            let Some(c) = self.peek() else {
                return Err(self.decode("Unterminated string starting at"));
            };
            self.pos += 1;
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let Some(escape) = self.peek() else {
                        return Err(self.decode("Unterminated string starting at"));
                    };
                    self.pos += 1;
                    match escape {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{8}'),
                        'f' => out.push('\u{c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => out.push(self.unicode_escape()?),
                        _ => return Err(self.decode("Invalid \\escape")),
                    }
                }
                c if u32::from(c) < 0x20 => return Err(self.decode("Invalid control character at")),
                c => out.push(c),
            }
        }
    }

    /// `\u` のあと（サロゲートの組は 1 文字にする。対になっていないものは U+FFFD）。
    fn unicode_escape(&mut self) -> Result<char, LoadsError> {
        let Some(code) = self.hex4(self.pos) else {
            return Err(self.decode("Invalid \\uXXXX escape"));
        };
        self.pos += 4;
        if (0xd800..=0xdbff).contains(&code)
            && self.chars.get(self.pos) == Some(&'\\')
            && self.chars.get(self.pos + 1) == Some(&'u')
            && let Some(low) = self.hex4(self.pos + 2)
            && (0xdc00..=0xdfff).contains(&low)
        {
            self.pos += 6;
            let combined = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
            return Ok(char::from_u32(combined).unwrap_or('\u{fffd}'));
        }
        Ok(char::from_u32(code).unwrap_or('\u{fffd}'))
    }

    fn object(&mut self, depth: usize) -> Result<PyJson, LoadsError> {
        if depth > MAX_DEPTH {
            return Err(self.decode("Nested too deeply"));
        }
        self.pos += 1;
        let mut dict = PyJson::Dict(Vec::new());
        self.skip_whitespace();
        if self.peek() == Some('}') {
            self.pos += 1;
            return Ok(dict);
        }
        loop {
            if self.peek() != Some('"') {
                return Err(self.decode("Expecting property name enclosed in double quotes"));
            }
            self.pos += 1;
            let key = self.string()?;
            self.skip_whitespace();
            if self.peek() != Some(':') {
                return Err(self.decode("Expecting ':' delimiter"));
            }
            self.pos += 1;
            self.skip_whitespace();
            let value = self.value(depth)?;
            dict.set(&key, value);
            self.skip_whitespace();
            match self.peek() {
                Some('}') => {
                    self.pos += 1;
                    return Ok(dict);
                }
                Some(',') => {
                    self.pos += 1;
                    self.skip_whitespace();
                }
                _ => return Err(self.decode("Expecting ',' delimiter")),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<PyJson, LoadsError> {
        if depth > MAX_DEPTH {
            return Err(self.decode("Nested too deeply"));
        }
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(']') {
            self.pos += 1;
            return Ok(PyJson::List(items));
        }
        loop {
            items.push(self.value(depth)?);
            self.skip_whitespace();
            match self.peek() {
                Some(']') => {
                    self.pos += 1;
                    return Ok(PyJson::List(items));
                }
                Some(',') => {
                    self.pos += 1;
                    self.skip_whitespace();
                }
                _ => return Err(self.decode("Expecting ',' delimiter")),
            }
        }
    }
}

/// `json_loads(text, default)`（`forecast_utils.py`。`None`・空の文字・読めない JSON は `default`。4300 桁を超える
/// 整数の `ValueError` は Python と同じく外へ出す）。
pub fn json_loads(text: Option<&str>, default: PyJson) -> Result<PyJson, Crash> {
    let Some(text) = text.filter(|text| !text.is_empty()) else {
        return Ok(default);
    };
    match loads(text) {
        Ok(value) => Ok(value),
        Err(LoadsError::Decode(_)) => Ok(default),
        Err(LoadsError::Raised(crash)) => Err(crash),
    }
}

/// `extract_first_json_object(text)`（全体を読み、だめなら最初の `{` 〜最後の `}` を読む。辞書でなければ `None`）。
pub fn extract_first_json_object(text: &str) -> Result<Option<PyJson>, Crash> {
    let raw = python_strip(text);
    if raw.is_empty() {
        return Ok(None);
    }
    let dict_only = |value: PyJson| matches!(value, PyJson::Dict(_)).then_some(value);
    match loads(raw) {
        Ok(value) => return Ok(dict_only(value)),
        Err(LoadsError::Raised(crash)) => return Err(crash),
        Err(LoadsError::Decode(_)) => {}
    }
    // `{` と `}` は 1 バイトの文字なので、バイトの位置で切っても Python の文字の位置で切るのと同じ。
    let (Some(start), Some(end)) = (raw.find('{'), raw.rfind('}')) else {
        return Ok(None);
    };
    if end <= start {
        return Ok(None);
    }
    match loads(&raw[start..=end]) {
        Ok(value) => Ok(dict_only(value)),
        Err(LoadsError::Raised(crash)) => Err(crash),
        Err(LoadsError::Decode(_)) => Ok(None),
    }
}

/// `json_dumps(data)`（`json.dumps(data, ensure_ascii=False, separators=(",", ":"))`。NaN・無限大は Python の既定の
/// 綴り〔`NaN`・`Infinity`・`-Infinity`〕で書く）。
pub fn dumps(value: &PyJson) -> String {
    let mut out = String::new();
    write_json(&mut out, value);
    out
}

fn write_json(out: &mut String, value: &PyJson) {
    match value {
        PyJson::None => out.push_str("null"),
        PyJson::Bool(true) => out.push_str("true"),
        PyJson::Bool(false) => out.push_str("false"),
        PyJson::Int(number) => out.push_str(&number.to_string()),
        PyJson::BigInt(text) => out.push_str(text),
        PyJson::Float(number) => out.push_str(&json_float(*number)),
        PyJson::Str(text) => write_json_string(out, text),
        PyJson::List(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(out, item);
            }
            out.push(']');
        }
        PyJson::Dict(pairs) => {
            out.push('{');
            for (i, (key, item)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_string(out, key);
                out.push(':');
                write_json(out, item);
            }
            out.push('}');
        }
    }
}

/// `json.dumps` の小数（`float.__repr__`。NaN・無限大は既定の綴り）。
fn json_float(value: f64) -> String {
    if value.is_nan() {
        "NaN".to_string()
    } else if value.is_infinite() {
        if value > 0.0 { "Infinity" } else { "-Infinity" }.to_string()
    } else {
        repr_float(value)
    }
}

/// `ensure_ascii=False` の文字の書き方（`"`・`\`・0x20 未満だけを逃がす。5 つは短い形）。
fn write_json_string(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if u32::from(c) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Python の `repr(value)`。
pub fn py_repr(value: &PyJson) -> String {
    match value {
        PyJson::None => "None".to_string(),
        PyJson::Bool(true) => "True".to_string(),
        PyJson::Bool(false) => "False".to_string(),
        PyJson::Int(number) => number.to_string(),
        PyJson::BigInt(text) => text.clone(),
        PyJson::Float(number) => repr_float(*number),
        PyJson::Str(text) => repr_str(text),
        PyJson::List(items) => {
            let parts: Vec<String> = items.iter().map(py_repr).collect();
            format!("[{}]", parts.join(", "))
        }
        PyJson::Dict(pairs) => {
            let parts: Vec<String> = pairs
                .iter()
                .map(|(key, item)| format!("{}: {}", repr_str(key), py_repr(item)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

/// Python の `str(value)`（文字はそのまま、ほかは `repr()` と同じ）。
pub fn py_str(value: &PyJson) -> String {
    match value {
        PyJson::Str(text) => text.clone(),
        other => py_repr(other),
    }
}

/// `float(value)`。読めない型（None・並び・辞書）と読めない文字は `Ok(None)`（Python の `TypeError`・`ValueError`）。
/// 倍精度に入らない整数は Python と同じく `OverflowError`（`safe_float` も拾わない）。
pub fn py_float(value: &PyJson) -> Result<Option<f64>, Crash> {
    Ok(match value {
        PyJson::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        // i64 から f64 は、Python の float(int) と同じく偶数への丸め。
        PyJson::Int(number) => Some(*number as f64),
        PyJson::BigInt(text) => {
            let parsed: f64 = text.parse().unwrap_or(f64::INFINITY);
            if parsed.is_infinite() {
                return Err(Crash::new(
                    "OverflowError",
                    "int too large to convert to float",
                ));
            }
            Some(parsed)
        }
        PyJson::Float(number) => Some(*number),
        PyJson::Str(text) => python_float_str(text),
        PyJson::None | PyJson::List(_) | PyJson::Dict(_) => None,
    })
}

/// `safe_float(raw)`（`float()` で読めて、NaN でも無限大でもない値だけ。`raw` が無い〔`dict.get` が None〕も `None`）。
pub fn safe_float(raw: Option<&PyJson>) -> Result<Option<f64>, Crash> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    Ok(py_float(raw)?.filter(|value| value.is_finite()))
}

/// `safe_float(raw) or default`（読めない・0 のときは `default`。`-0.0` も偽なので `default`）。
pub fn safe_float_or(raw: Option<&PyJson>, default: f64) -> Result<f64, Crash> {
    Ok(match safe_float(raw)? {
        Some(value) if value != 0.0 => value,
        _ => default,
    })
}

/// `int(value)`（i128 に収まらない整数は、その向きの端に寄せる。呼ぶ側は小さい数との min・max にしか使わない）。
pub fn py_int(value: &PyJson) -> Result<i128, Crash> {
    match value {
        PyJson::Bool(flag) => Ok(i128::from(*flag)),
        PyJson::Int(number) => Ok(i128::from(*number)),
        PyJson::BigInt(text) => Ok(saturated(text)),
        PyJson::Float(number) => {
            if number.is_nan() {
                Err(Crash::new(
                    "ValueError",
                    "cannot convert float NaN to integer",
                ))
            } else if number.is_infinite() {
                Err(Crash::new(
                    "OverflowError",
                    "cannot convert float infinity to integer",
                ))
            } else {
                // `as` は端に寄せる（i128 の外は min・max の相手より必ず大きいか小さい）。
                Ok(number.trunc() as i128)
            }
        }
        PyJson::Str(text) => int_from_str(text).ok_or_else(|| {
            Crash::new(
                "ValueError",
                format!("invalid literal for int() with base 10: {}", repr_str(text)),
            )
        }),
        other => Err(Crash::new(
            "TypeError",
            format!(
                "int() argument must be a string, a bytes-like object or a real number, not '{}'",
                other.type_name()
            ),
        )),
    }
}

/// 10 進の整数の文字を、i128 の端に寄せて読む。
fn saturated(text: &str) -> i128 {
    text.parse::<i128>().unwrap_or(if text.starts_with('-') {
        i128::MIN
    } else {
        i128::MAX
    })
}

/// Python の `int(text)`（前後の空白・符号・数字の間の `_`。ASCII の数字だけを読む）。
fn int_from_str(text: &str) -> Option<i128> {
    let trimmed = python_strip(text);
    let (negative, unsigned) = match trimmed.as_bytes().first() {
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    if unsigned.is_empty()
        || unsigned.starts_with('_')
        || unsigned.ends_with('_')
        || unsigned.contains("__")
        || !unsigned.chars().all(|c| c.is_ascii_digit() || c == '_')
    {
        return None;
    }
    let digits: String = unsigned.chars().filter(|c| *c != '_').collect();
    if digits.len() > INT_MAX_STR_DIGITS {
        return None;
    }
    let signed = if negative {
        format!("-{digits}")
    } else {
        digits
    };
    Some(saturated(&signed))
}

/// serde_json の値から（整数は 64 ビットに収まるもの、収まらない正の整数は桁のまま、ほかは小数）。
pub fn from_value(value: &Value) -> PyJson {
    match value {
        Value::Null => PyJson::None,
        Value::Bool(flag) => PyJson::Bool(*flag),
        Value::Number(number) => match (number.as_i64(), number.as_u64()) {
            (Some(i), _) => PyJson::Int(i),
            (None, Some(u)) => PyJson::BigInt(u.to_string()),
            (None, None) => PyJson::Float(number.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(text) => PyJson::Str(text.clone()),
        Value::Array(items) => PyJson::List(items.iter().map(from_value).collect()),
        Value::Object(map) => PyJson::Dict(
            map.iter()
                .map(|(key, item)| (key.clone(), from_value(item)))
                .collect(),
        ),
    }
}

/// serde_json の値にする（答えの JSON とキャッシュ）。NaN・無限大は starlette の `JSONResponse`（`allow_nan=False`）と
/// 同じく `ValueError`。64 ビットに収まらない整数は serde_json に入らないので `OverflowError`（Python は桁のまま書く。
/// この塊の値には出てこない）。
pub fn to_value(value: &PyJson) -> Result<Value, Crash> {
    Ok(match value {
        PyJson::None => Value::Null,
        PyJson::Bool(flag) => Value::Bool(*flag),
        PyJson::Int(number) => Value::from(*number),
        PyJson::BigInt(text) => match text.parse::<u64>() {
            Ok(number) => Value::from(number),
            Err(_) => {
                return Err(Crash::new(
                    "OverflowError",
                    format!("64 ビットに収まらない整数は JSON の答えにできません: {text}"),
                ));
            }
        },
        PyJson::Float(number) => Value::Number(Number::from_f64(*number).ok_or_else(|| {
            Crash::new(
                "ValueError",
                "Out of range float values are not JSON compliant",
            )
        })?),
        PyJson::Str(text) => Value::String(text.clone()),
        PyJson::List(items) => Value::Array(items.iter().map(to_value).collect::<Result<_, _>>()?),
        PyJson::Dict(pairs) => {
            let mut map = Map::new();
            for (key, item) in pairs {
                map.insert(key.clone(), to_value(item)?);
            }
            Value::Object(map)
        }
    })
}

/// W3-4 の予測の値（[`PyValue`]）から。
pub fn from_py(value: &PyValue) -> PyJson {
    match value {
        PyValue::None => PyJson::None,
        PyValue::Bool(flag) => PyJson::Bool(*flag),
        PyValue::Int(number) => PyJson::Int(*number),
        PyValue::Float(number) => PyJson::Float(*number),
        PyValue::Str(text) => PyJson::Str(text.clone()),
        PyValue::List(items) => PyJson::List(items.iter().map(from_py).collect()),
        PyValue::Dict(pairs) => PyJson::Dict(
            pairs
                .iter()
                .map(|(key, item)| (key.clone(), from_py(item)))
                .collect(),
        ),
        PyValue::Json(json) => from_value(json),
    }
}

/// `int(float)` を Python の整数の値にする（`int(safe_float(…) or 14)` など。64 ビットを超えれば桁のまま）。
pub fn int_of_float(value: f64) -> PyJson {
    PyJson::int_from_text(&int_text(value.trunc()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> PyJson {
        loads(text).unwrap()
    }

    /// Python の json.loads と同じ形を読む: NaN・Infinity、重なった鍵（最初の場所に最後の値）、大きい整数、指数の
    /// 小数、`-0`、空白。読めないものは読めない。
    #[test]
    fn loads_reads_what_python_reads() {
        assert_eq!(
            read(" {\"a\": 1, \"b\": [true, null], \"a\": 2.5} "),
            PyJson::Dict(vec![
                ("a".into(), PyJson::Float(2.5)),
                (
                    "b".into(),
                    PyJson::List(vec![PyJson::Bool(true), PyJson::None])
                ),
            ])
        );
        assert!(matches!(read("NaN"), PyJson::Float(x) if x.is_nan()));
        assert_eq!(read("-Infinity"), PyJson::Float(f64::NEG_INFINITY));
        assert_eq!(read("1e400"), PyJson::Float(f64::INFINITY));
        assert_eq!(read("-0"), PyJson::Int(0));
        assert_eq!(read("-0.0"), PyJson::Float(-0.0));
        assert_eq!(
            read("123456789012345678901234567890"),
            PyJson::BigInt("123456789012345678901234567890".into())
        );
        assert_eq!(read("\"\\ud83d\\ude00\\u3042\""), PyJson::text("😀あ"));
        assert_eq!(read("\"\\ud800x\""), PyJson::text("\u{fffd}x"));
        for bad in [
            "",
            "01",
            "1.",
            ".5",
            "[1,]",
            "{\"a\":1,}",
            "nan",
            "\"\t\"",
            "{'a': 1}",
            "\u{feff}{}",
            "1 2",
            "-",
            "tru",
        ] {
            assert!(matches!(loads(bad), Err(LoadsError::Decode(_))), "{bad:?}");
        }
        let huge = "9".repeat(4301);
        assert!(matches!(loads(&huge), Err(LoadsError::Raised(c)) if c.kind == "ValueError"));
        assert!(loads(&"9".repeat(4300)).is_ok());
        let deep = format!("{}{}", "[".repeat(MAX_DEPTH + 1), "]".repeat(MAX_DEPTH + 1));
        assert!(matches!(loads(&deep), Err(LoadsError::Decode(_))));
        let shallow = format!("{}{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
        assert!(loads(&shallow).is_ok());
    }

    /// 前後に文がついた答えから、最初の { 〜最後の } を読む。辞書でなければ None。
    #[test]
    fn the_first_object_is_extracted() {
        let found = extract_first_json_object("```json\n{\"a\": 1}\n```").unwrap();
        assert_eq!(found, Some(PyJson::dict(vec![("a", PyJson::Int(1))])));
        assert_eq!(extract_first_json_object("[1, 2]").unwrap(), None);
        assert_eq!(extract_first_json_object("  \u{3000} ").unwrap(), None);
        assert_eq!(extract_first_json_object("} {").unwrap(), None);
        assert_eq!(extract_first_json_object("x {bad} y").unwrap(), None);
        let raised = extract_first_json_object(&format!("{{\"a\": {}}}", "1".repeat(5000)));
        assert_eq!(raised.unwrap_err().kind, "ValueError");
    }

    /// json_dumps は詰めた書き方で、ASCII 以外はそのまま、小数は repr、NaN は NaN。
    #[test]
    fn dumps_writes_like_python() {
        let value = PyJson::dict(vec![
            ("s", PyJson::text("金\"\\\n\u{1}")),
            ("f", PyJson::Float(1e-05)),
            ("n", PyJson::Float(f64::NAN)),
            ("l", PyJson::List(vec![PyJson::Int(3), PyJson::Float(10.0)])),
        ]);
        assert_eq!(
            dumps(&value),
            "{\"s\":\"金\\\"\\\\\\n\\u0001\",\"f\":1e-05,\"n\":NaN,\"l\":[3,10.0]}"
        );
    }

    /// str()・float()・int()・真偽が Python と同じこと。
    #[test]
    fn builtins_follow_python() {
        let value = read("{\"a\": [1, 1.5, \"it's\", null, true], \"b\": {}}");
        assert_eq!(
            py_str(&value),
            "{'a': [1, 1.5, \"it's\", None, True], 'b': {}}"
        );
        assert_eq!(py_str(&PyJson::text("x")), "x");
        assert_eq!(py_float(&PyJson::text(" 2.5 ")).unwrap(), Some(2.5));
        assert_eq!(py_float(&PyJson::None).unwrap(), None);
        let huge = PyJson::BigInt(format!("1{}", "0".repeat(400)));
        assert_eq!(py_float(&huge).unwrap_err().kind, "OverflowError");
        assert_eq!(safe_float(Some(&PyJson::text("nan"))).unwrap(), None);
        assert_eq!(safe_float_or(Some(&PyJson::Float(-0.0)), 7.0).unwrap(), 7.0);
        assert_eq!(py_int(&PyJson::Float(7.9)).unwrap(), 7);
        assert_eq!(py_int(&PyJson::text(" -1_2 ")).unwrap(), -12);
        assert_eq!(py_int(&PyJson::text("1.5")).unwrap_err().kind, "ValueError");
        assert_eq!(py_int(&PyJson::None).unwrap_err().kind, "TypeError");
        assert_eq!(
            py_int(&PyJson::Float(f64::NAN)).unwrap_err().kind,
            "ValueError"
        );
        assert!(PyJson::Float(f64::NAN).truthy());
        assert!(!PyJson::Float(-0.0).truthy());
        assert!(!PyJson::Dict(Vec::new()).truthy());
        assert_eq!(
            int_of_float(1e20),
            PyJson::BigInt("100000000000000000000".into())
        );
        assert_eq!(int_of_float(-3.7), PyJson::Int(-3));
        assert_eq!(
            PyJson::List(Vec::new()).attr_get("x").unwrap_err().message,
            "'list' object has no attribute 'get'"
        );
    }

    /// forecast_utils.py の json_dumps・json_loads・extract_first_json_object の書き方がそのままであること。
    #[test]
    fn the_python_source_still_reads_this_way() {
        let python = include_str!("../../../../../webapp/forecast_utils.py");
        for line in [
            "return json.dumps(data, ensure_ascii=False, separators=(\",\", \":\"))",
            "    if not text:\n        return default",
            "    except json.JSONDecodeError:\n        return default",
            "    start = raw.find(\"{\")\n    end = raw.rfind(\"}\")\n    if start < 0 or end <= start:",
        ] {
            assert!(python.contains(line), "{line}");
        }
    }
}
