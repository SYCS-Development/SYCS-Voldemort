//! Python 3.13 の `json.loads(本文のバイト)`（starlette の `Request.json()`）の写し。FastAPI が JSON の本文を読むところ
//! （`fastapi/routing.py` の `get_request_handler`）で使う。
//!
//! FastAPI は、読めなかった理由で答えを分ける（計画の 3.）:
//!
//! - `json.JSONDecodeError` → 422 `{"detail":"<位置>: JSON decode error"}`。**位置は Python の C の走査器（`_json.c`）が
//!   止まった文字の番号**（バイトではなく、読んだあとの文字の数え方）なので、走査の手順をそのまま写す（[`LoadError::Decode`]）
//! - それ以外の例外（文字の読み方の誤り・4300 桁を超える整数・深すぎる入れ子）→ 400
//!   `{"detail":"There was an error parsing the body"}`（[`LoadError::Other`]）
//!
//! 文字の読み方は `json.detect_encoding`（BOM と先頭の 0 のバイトで UTF-8・UTF-16・UTF-32 を選ぶ）と
//! `bytes.decode(…, "surrogatepass")`（UTF-8 に書かれた単独のサロゲートも 1 文字として読む）。
//!
//! 読んだ値は、pydantic の検証に要るところだけ持つ（[`PyValue`]）。入れ子は 3 段目（`keys` の中の値）までを開き、それより
//! 深い入れ物は「list か dict か」だけを覚える。走査は再帰しない（深い入れ子で Rust のスタックを使い切らない）。
//!
//! Python と違うところ: 深すぎる入れ子の境目。Python は C の再帰の上限（`RecursionError`。3.13 の Linux では 1 万段前後の
//! 見立て。そのときの呼び出しの深さで少し変わる）で 400 にする。Rust は [`MAX_DEPTH`] 段で 400 にする。その間の深さ
//! （公開サイトの画面からは送られない形）だけ、Python は検証の 422、Rust は 400 になる。

/// 入れ子の上限（これより深い list・dict は 400。モジュールの説明）。
pub const MAX_DEPTH: usize = 1000;
/// 中身を開く入れ物の深さ（一番外が 0。0 と 1 の入れ物の中身を持つ）。
const OPEN_DEPTH: usize = 2;
/// Python の int にできる 10 進の桁の上限（`sys.get_int_max_str_digits()` の既定）。
pub const MAX_INT_DIGITS: usize = 4300;

/// 読めなかった理由。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// `json.JSONDecodeError`（`pos` は文字の位置、`msg` は Python の文。422 の `ctx.error` に入る）。
    Decode {
        /// 止まった文字の位置。
        pos: usize,
        /// Python の文（`Expecting value` など）。
        msg: &'static str,
    },
    /// ほかの例外（中は Python の例外の型の名前。ログにだけ出る）。
    Other(&'static str),
}

/// Python の文字列（単独のサロゲートを含みうる。含めば `text` ではその字を U+FFFD にして、印を立てる）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PyStr {
    /// 中身（サロゲートは U+FFFD に置き換えたもの）。
    pub text: String,
    /// 単独のサロゲートを含むか（pydantic の str は、これを `string_unicode` で断る）。
    pub has_surrogate: bool,
}

/// 読んだ値（Python の `json.loads` の値のうち、検証に要るところ）。
#[derive(Clone, Debug, PartialEq)]
pub enum PyValue {
    /// `None`。
    Null,
    /// `bool`。
    Bool(bool),
    /// `int`（大きさに限りが無い。JSON に書かれた 10 進の文字のまま）。
    Int(String),
    /// `float`（`NaN`・`Infinity` も）。
    Float(f64),
    /// `str`。
    Str(PyStr),
    /// `list`（深いところは中身を持たない）。
    List(Option<Vec<PyValue>>),
    /// `dict`（鍵と値を書かれた順に。同じ鍵は後ろが勝つ。深いところは中身を持たない）。
    Dict(Option<Vec<(PyStr, PyValue)>>),
}

impl PyValue {
    /// dict の、その鍵の値（同じ鍵が 2 つあれば後ろ。Python の dict と同じ）。dict でなければ `None`。
    pub fn get(&self, key: &str) -> Option<&PyValue> {
        let Self::Dict(Some(items)) = self else {
            return None;
        };
        items
            .iter()
            .rev()
            .find(|(name, _)| !name.has_surrogate && name.text == key)
            .map(|(_, value)| value)
    }
}

/// 読む文字の並び（ASCII だけのバイトか、Python の文字の番号の並び）。位置は文字の番号。
trait Text {
    fn size(&self) -> usize;
    fn at(&self, index: usize) -> u32;
}

impl Text for [u8] {
    fn size(&self) -> usize {
        self.len()
    }

    fn at(&self, index: usize) -> u32 {
        u32::from(self[index])
    }
}

impl Text for [u32] {
    fn size(&self) -> usize {
        self.len()
    }

    fn at(&self, index: usize) -> u32 {
        self[index]
    }
}

/// `json.loads(body)`（bytes）。
pub fn loads(body: &[u8]) -> Result<PyValue, LoadError> {
    let encoding = detect_encoding(body);
    if encoding == Encoding::Utf8 && body.is_ascii() {
        // ASCII だけなら、バイトの位置と文字の位置が同じ（大きな本文を 4 倍の大きさに広げない）。
        return decode(body);
    }
    let chars = decode_text(body, encoding)?;
    decode(chars.as_slice())
}

/// `json.detect_encoding` が選ぶ読み方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    Utf8,
    Utf8Sig,
    Utf16Bom,
    Utf16Be,
    Utf16Le,
    Utf32Bom,
    Utf32Be,
    Utf32Le,
}

/// Python の `json.detect_encoding`。
fn detect_encoding(b: &[u8]) -> Encoding {
    if b.starts_with(&[0, 0, 0xfe, 0xff]) || b.starts_with(&[0xff, 0xfe, 0, 0]) {
        return Encoding::Utf32Bom;
    }
    if b.starts_with(&[0xfe, 0xff]) || b.starts_with(&[0xff, 0xfe]) {
        return Encoding::Utf16Bom;
    }
    if b.starts_with(&[0xef, 0xbb, 0xbf]) {
        return Encoding::Utf8Sig;
    }
    if b.len() >= 4 {
        if b[0] == 0 {
            return if b[1] != 0 {
                Encoding::Utf16Be
            } else {
                Encoding::Utf32Be
            };
        }
        if b[1] == 0 {
            return if b[2] != 0 || b[3] != 0 {
                Encoding::Utf16Le
            } else {
                Encoding::Utf32Le
            };
        }
    } else if b.len() == 2 {
        if b[0] == 0 {
            return Encoding::Utf16Be;
        }
        if b[1] == 0 {
            return Encoding::Utf16Le;
        }
    }
    Encoding::Utf8
}

/// 読み方を誤ったとき（Python の `UnicodeDecodeError`。FastAPI は 400）。
const DECODE_ERROR: LoadError = LoadError::Other("UnicodeDecodeError");

/// `body.decode(encoding, "surrogatepass")` を、文字の番号の並びにする。
fn decode_text(body: &[u8], encoding: Encoding) -> Result<Vec<u32>, LoadError> {
    match encoding {
        Encoding::Utf8 => utf8(body),
        Encoding::Utf8Sig => utf8(&body[3..]),
        Encoding::Utf16Bom => {
            let big = body[0] == 0xfe;
            utf16(&body[2..], big)
        }
        Encoding::Utf16Be => utf16(body, true),
        Encoding::Utf16Le => utf16(body, false),
        Encoding::Utf32Bom => {
            let big = body[0] == 0;
            utf32(&body[4..], big)
        }
        Encoding::Utf32Be => utf32(body, true),
        Encoding::Utf32Le => utf32(body, false),
    }
}

/// UTF-8（`surrogatepass`: ED A0..BF 80..BF の 3 バイトは単独のサロゲートの 1 文字として読む）。
fn utf8(bytes: &[u8]) -> Result<Vec<u32>, LoadError> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    loop {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.extend(text.chars().map(u32::from));
                return Ok(out);
            }
            Err(error) => {
                let (good, bad) = rest.split_at(error.valid_up_to());
                if let Ok(text) = std::str::from_utf8(good) {
                    out.extend(text.chars().map(u32::from));
                }
                match bad {
                    [0xed, second @ 0xa0..=0xbf, third @ 0x80..=0xbf, ..] => {
                        let code =
                            0xd000 | (u32::from(second & 0x3f) << 6) | u32::from(third & 0x3f);
                        out.push(code);
                        rest = &bad[3..];
                    }
                    _ => return Err(DECODE_ERROR),
                }
            }
        }
    }
}

/// UTF-16（`surrogatepass`: 対にならないサロゲートもそのまま 1 文字）。奇数の長さは誤り。
fn utf16(bytes: &[u8], big: bool) -> Result<Vec<u32>, LoadError> {
    if bytes.len() % 2 != 0 {
        return Err(DECODE_ERROR);
    }
    let units: Vec<u32> = bytes
        .chunks_exact(2)
        .map(|pair| {
            let pair = [pair[0], pair[1]];
            u32::from(if big {
                u16::from_be_bytes(pair)
            } else {
                u16::from_le_bytes(pair)
            })
        })
        .collect();
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0;
    while index < units.len() {
        let unit = units[index];
        if (0xd800..0xdc00).contains(&unit)
            && let Some(&low) = units.get(index + 1)
            && (0xdc00..0xe000).contains(&low)
        {
            out.push(0x10000 + ((unit - 0xd800) << 10) + (low - 0xdc00));
            index += 2;
            continue;
        }
        out.push(unit);
        index += 1;
    }
    Ok(out)
}

/// UTF-32（`surrogatepass`: サロゲートの番号も 1 文字。0x10FFFF を超えれば誤り）。4 の倍数でない長さは誤り。
fn utf32(bytes: &[u8], big: bool) -> Result<Vec<u32>, LoadError> {
    if bytes.len() % 4 != 0 {
        return Err(DECODE_ERROR);
    }
    let mut out = Vec::with_capacity(bytes.len() / 4);
    for quad in bytes.chunks_exact(4) {
        let quad = [quad[0], quad[1], quad[2], quad[3]];
        let code = if big {
            u32::from_be_bytes(quad)
        } else {
            u32::from_le_bytes(quad)
        };
        if code > 0x10ffff {
            return Err(DECODE_ERROR);
        }
        out.push(code);
    }
    Ok(out)
}

/// 走査の途中の入れ物。
enum Frame {
    /// list（中身を持たない深さなら `None`）。
    List(Option<Vec<PyValue>>),
    /// dict（いま読んでいる値の鍵と、中身）。
    Dict(Option<Vec<(PyStr, PyValue)>>, Option<PyStr>),
}

/// 1 つの値を読み始めた結果。
enum Start {
    /// 読み終えた値と、そのあとの位置。
    Value(PyValue, usize),
    /// `[` を読んだ（中身はその次の位置から）。
    List(usize),
    /// `{` を読んだ。
    Dict(usize),
}

fn decode_error(pos: usize, msg: &'static str) -> LoadError {
    LoadError::Decode { pos, msg }
}

/// Python の `JSONDecoder.decode`（前後の空白〔` `・`\t`・`\n`・`\r`〕を飛ばし、値のあとに字が残れば `Extra data`）。
fn decode<T: Text + ?Sized>(text: &T) -> Result<PyValue, LoadError> {
    let scanner = Scanner { s: text };
    let start = scanner.skip_ws(0);
    let (value, end) = scanner.scan(start)?;
    let end = scanner.skip_ws(end);
    if end != text.size() {
        return Err(decode_error(end, "Extra data"));
    }
    Ok(value)
}

struct Scanner<'a, T: Text + ?Sized> {
    s: &'a T,
}

const fn is_ws(c: u32) -> bool {
    matches!(c, 0x20 | 0x09 | 0x0a | 0x0d)
}

const fn is_digit(c: u32) -> bool {
    matches!(c, 0x30..=0x39)
}

/// 16 進の 1 字の値。
fn hex_value(c: u32) -> Option<u32> {
    char::from_u32(c).and_then(|c| c.to_digit(16))
}

impl<T: Text + ?Sized> Scanner<'_, T> {
    fn len(&self) -> usize {
        self.s.size()
    }

    fn at(&self, index: usize) -> u32 {
        self.s.at(index)
    }

    /// その位置の字が `c` か（範囲の外なら偽）。
    fn is(&self, index: usize, c: u8) -> bool {
        index < self.len() && self.at(index) == u32::from(c)
    }

    /// その位置から `word` が続くか。
    fn has(&self, index: usize, word: &[u8]) -> bool {
        word.iter()
            .enumerate()
            .all(|(offset, &c)| self.is(index + offset, c))
    }

    fn skip_ws(&self, mut index: usize) -> usize {
        while index < self.len() && is_ws(self.at(index)) {
            index += 1;
        }
        index
    }

    /// 値を 1 つ読む（C の `scan_once_unicode` を、再帰の代わりに入れ物の山で回したもの）。
    fn scan(&self, start: usize) -> Result<(PyValue, usize), LoadError> {
        let mut stack: Vec<Frame> = Vec::new();
        let mut index = start;
        'value: loop {
            let (mut value, mut next) = match self.start_value(index)? {
                Start::Value(value, next) => (value, next),
                Start::List(after) => {
                    let items = self.open(&stack)?.then(Vec::new);
                    let first = self.skip_ws(after);
                    if self.is(first, b']') {
                        (PyValue::List(items), first + 1)
                    } else {
                        stack.push(Frame::List(items));
                        index = first;
                        continue 'value;
                    }
                }
                Start::Dict(after) => {
                    let items = self.open(&stack)?.then(Vec::new);
                    let first = self.skip_ws(after);
                    if self.is(first, b'}') {
                        (PyValue::Dict(items), first + 1)
                    } else {
                        let (key, at) = self.key(first)?;
                        stack.push(Frame::Dict(items, Some(key)));
                        index = at;
                        continue 'value;
                    }
                }
            };
            // 読み終えた値を、外の入れ物に入れる（入れ物が閉じたら、その入れ物を外へ）。
            loop {
                let Some(frame) = stack.last_mut() else {
                    return Ok((value, next));
                };
                let after = self.skip_ws(next);
                match frame {
                    Frame::List(items) => {
                        if let Some(items) = items {
                            items.push(value);
                        }
                        if self.is(after, b']') {
                            let Some(Frame::List(items)) = stack.pop() else {
                                unreachable!("いま見ていた入れ物は list");
                            };
                            value = PyValue::List(items);
                            next = after + 1;
                            continue;
                        }
                        index =
                            self.comma(after, b']', "Illegal trailing comma before end of array")?;
                        continue 'value;
                    }
                    Frame::Dict(items, key) => {
                        let name = key.take().unwrap_or_else(|| PyStr {
                            text: String::new(),
                            has_surrogate: false,
                        });
                        if let Some(items) = items {
                            items.push((name, value));
                        }
                        if self.is(after, b'}') {
                            let Some(Frame::Dict(items, _)) = stack.pop() else {
                                unreachable!("いま見ていた入れ物は dict");
                            };
                            value = PyValue::Dict(items);
                            next = after + 1;
                            continue;
                        }
                        let at =
                            self.comma(after, b'}', "Illegal trailing comma before end of object")?;
                        let (name, at) = self.key(at)?;
                        *key = Some(name);
                        index = at;
                        continue 'value;
                    }
                }
            }
        }
    }

    /// 入れ物を開く（深すぎれば Python の `RecursionError` にあたる誤り）。中身を持つ深さなら真。
    fn open(&self, stack: &[Frame]) -> Result<bool, LoadError> {
        if stack.len() + 1 > MAX_DEPTH {
            return Err(LoadError::Other("RecursionError"));
        }
        Ok(stack.len() < OPEN_DEPTH)
    }

    /// 入れ物の中の値のあと: `,` を読み、次の値（か鍵）の位置を返す。`,` の直後が閉じ括弧なら、`,` の位置で誤り。
    fn comma(&self, at: usize, close: u8, trailing: &'static str) -> Result<usize, LoadError> {
        if !self.is(at, b',') {
            return Err(decode_error(at, "Expecting ',' delimiter"));
        }
        let next = self.skip_ws(at + 1);
        if self.is(next, close) {
            return Err(decode_error(at, trailing));
        }
        Ok(next)
    }

    /// dict の鍵と `:` を読み、値の位置を返す（C の `_parse_object_unicode` の鍵のところ）。
    fn key(&self, at: usize) -> Result<(PyStr, usize), LoadError> {
        if !self.is(at, b'"') {
            return Err(decode_error(
                at,
                "Expecting property name enclosed in double quotes",
            ));
        }
        let (key, next) = self.string(at + 1)?;
        let colon = self.skip_ws(next);
        if !self.is(colon, b':') {
            return Err(decode_error(colon, "Expecting ':' delimiter"));
        }
        Ok((key, self.skip_ws(colon + 1)))
    }

    /// 値の始め（C の `scan_once_unicode` の `switch`）。読めなければ、その位置で `Expecting value`
    /// （Python では `StopIteration` が `raw_decode` で JSONDecodeError になる）。
    fn start_value(&self, index: usize) -> Result<Start, LoadError> {
        let expecting = || decode_error(index, "Expecting value");
        if index >= self.len() {
            return Err(expecting());
        }
        let first = self.at(index);
        let constant = match char::from_u32(first) {
            Some('"') => {
                let (text, next) = self.string(index + 1)?;
                return Ok(Start::Value(PyValue::Str(text), next));
            }
            Some('{') => return Ok(Start::Dict(index + 1)),
            Some('[') => return Ok(Start::List(index + 1)),
            Some('n') if self.has(index, b"null") => Some((PyValue::Null, 4)),
            Some('t') if self.has(index, b"true") => Some((PyValue::Bool(true), 4)),
            Some('f') if self.has(index, b"false") => Some((PyValue::Bool(false), 5)),
            Some('N') if self.has(index, b"NaN") => Some((PyValue::Float(f64::NAN), 3)),
            Some('I') if self.has(index, b"Infinity") => Some((PyValue::Float(f64::INFINITY), 8)),
            Some('-') if self.has(index, b"-Infinity") => {
                Some((PyValue::Float(f64::NEG_INFINITY), 9))
            }
            _ => None,
        };
        if let Some((value, width)) = constant {
            return Ok(Start::Value(value, index + width));
        }
        let (value, next) = self.number(index).ok_or_else(expecting)??;
        Ok(Start::Value(value, next))
    }

    /// 数（C の `_match_number_unicode`）。数でなければ `None`（`Expecting value`）。整数が長すぎれば
    /// `Some(Err(…))`（Python の `ValueError`。FastAPI は 400）。
    fn number(&self, start: usize) -> Option<Result<(PyValue, usize), LoadError>> {
        let len = self.len();
        let mut index = start;
        if self.is(index, b'-') {
            index += 1;
            if index >= len {
                return None;
            }
        }
        let lead = self.at(index);
        if (0x31..=0x39).contains(&lead) {
            index += 1;
            while index < len && is_digit(self.at(index)) {
                index += 1;
            }
        } else if lead == 0x30 {
            index += 1;
        } else {
            return None;
        }
        let mut is_float = false;
        if index + 1 < len && self.is(index, b'.') && is_digit(self.at(index + 1)) {
            is_float = true;
            index += 2;
            while index < len && is_digit(self.at(index)) {
                index += 1;
            }
        }
        if index + 1 < len && (self.is(index, b'e') || self.is(index, b'E')) {
            let e_start = index;
            index += 1;
            if index + 1 < len && (self.is(index, b'-') || self.is(index, b'+')) {
                index += 1;
            }
            while index < len && is_digit(self.at(index)) {
                index += 1;
            }
            if is_digit(self.at(index - 1)) {
                is_float = true;
            } else {
                index = e_start;
            }
        }
        // 数の字は ASCII だけ（上で 1 字ずつ確かめた）。
        let text: String = (start..index)
            .filter_map(|at| char::from_u32(self.at(at)))
            .collect();
        if is_float {
            // Python の `float(文字)` と同じく、最も近い倍精度（大きすぎれば無限大）。
            let value = text.parse::<f64>().unwrap_or(f64::NAN);
            return Some(Ok((PyValue::Float(value), index)));
        }
        let digits = text.trim_start_matches('-').len();
        if digits > MAX_INT_DIGITS {
            return Some(Err(LoadError::Other("ValueError")));
        }
        Some(Ok((PyValue::Int(text), index)))
    }

    /// 文字列（C の `scanstring_unicode`、`strict=True`）。`start` は開きの `"` の次。
    fn string(&self, start: usize) -> Result<(PyStr, usize), LoadError> {
        let len = self.len();
        let begin = start - 1;
        let unterminated = || decode_error(begin, "Unterminated string starting at");
        let mut out = PyStr {
            text: String::new(),
            has_surrogate: false,
        };
        let mut end = start;
        loop {
            // 次の `"` か `\` まで（制御文字は誤り）。
            let mut next = end;
            let mut last = 0u32;
            while next < len {
                last = self.at(next);
                if last == u32::from(b'"') || last == u32::from(b'\\') {
                    break;
                }
                if last <= 0x1f {
                    return Err(decode_error(next, "Invalid control character at"));
                }
                next += 1;
            }
            if last != u32::from(b'"') && last != u32::from(b'\\') {
                return Err(unterminated());
            }
            for at in end..next {
                push_code(&mut out, self.at(at));
            }
            if last == u32::from(b'"') {
                return Ok((out, next + 1));
            }
            // `\` のあと。
            next += 1;
            if next == len {
                return Err(unterminated());
            }
            let escape = self.at(next);
            if escape != u32::from(b'u') {
                end = next + 1;
                let code = match char::from_u32(escape) {
                    Some('"') => 0x22,
                    Some('\\') => 0x5c,
                    Some('/') => 0x2f,
                    Some('b') => 0x08,
                    Some('f') => 0x0c,
                    Some('n') => 0x0a,
                    Some('r') => 0x0d,
                    Some('t') => 0x09,
                    _ => return Err(decode_error(end - 2, "Invalid \\escape")),
                };
                push_code(&mut out, code);
                continue;
            }
            // `\uXXXX`（`u` の位置で誤りを出す）。
            next += 1;
            end = next + 4;
            if end >= len {
                return Err(decode_error(next - 1, "Invalid \\uXXXX escape"));
            }
            let mut code = self.hex4(next, end)?;
            if (0xd800..0xdc00).contains(&code)
                && end + 6 < len
                && self.is(end, b'\\')
                && self.is(end + 1, b'u')
            {
                // 続く `\uXXXX` が下位のサロゲートなら 1 文字にまとめる。そうでなければ、次の回に読み直す。
                let low = self.hex4(end + 2, end + 6)?;
                if (0xdc00..0xe000).contains(&low) {
                    code = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                    end += 6;
                }
            }
            push_code(&mut out, code);
        }
    }

    /// `from..to` の 4 字を 16 進で読む（読めなければ、4 字の前の `u` の位置で誤り）。
    fn hex4(&self, from: usize, to: usize) -> Result<u32, LoadError> {
        let mut code = 0;
        for at in from..to {
            let Some(digit) = hex_value(self.at(at)) else {
                return Err(decode_error(to - 5, "Invalid \\uXXXX escape"));
            };
            code = (code << 4) | digit;
        }
        Ok(code)
    }
}

/// 文字列に 1 字足す（サロゲートは U+FFFD にして印を立てる）。
fn push_code(out: &mut PyStr, code: u32) {
    match char::from_u32(code) {
        Some(c) => out.text.push(c),
        None => {
            out.has_surrogate = true;
            out.text.push('\u{fffd}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> PyValue {
        PyValue::Str(PyStr {
            text: value.to_string(),
            has_surrogate: false,
        })
    }

    fn position(body: &str) -> Option<(usize, &'static str)> {
        match loads(body.as_bytes()) {
            Err(LoadError::Decode { pos, msg }) => Some((pos, msg)),
            _ => None,
        }
    }

    /// 値の形（dict・list・数・定数・文字列の逃がし）が Python と同じに読めること。
    #[test]
    fn values_are_read_like_python() {
        // バイト列の生の文字列（br#"…"#）には ASCII しか書けない。文字列で書いてからバイト列にする。
        let source = r#" {"a": [1, -2.5e1, true, null], "b": "xé😀\n", "a": 7} "#;
        let value = loads(source.as_bytes()).unwrap();
        assert_eq!(value.get("a"), Some(&PyValue::Int("7".to_string())));
        assert_eq!(value.get("b"), Some(&text("x\u{e9}\u{1f600}\n")));
        assert_eq!(value.get("c"), None);
        let PyValue::Dict(Some(items)) = &value else {
            panic!("dict のはず");
        };
        assert_eq!(
            items[0].1,
            PyValue::List(Some(vec![
                PyValue::Int("1".to_string()),
                PyValue::Float(-25.0),
                PyValue::Bool(true),
                PyValue::Null,
            ]))
        );
        assert!(matches!(loads(b"NaN").unwrap(), PyValue::Float(x) if x.is_nan()));
        assert_eq!(
            loads(b"-Infinity").unwrap(),
            PyValue::Float(f64::NEG_INFINITY)
        );
        assert_eq!(loads(b"1e400").unwrap(), PyValue::Float(f64::INFINITY));
        assert_eq!(loads(b"-0").unwrap(), PyValue::Int("-0".to_string()));
    }

    /// 誤りの位置が Python の C の走査器と同じこと（文字の数え方。止まった字・開きの `"`・逃がしの `\` か `u`）。
    #[test]
    fn decode_errors_stop_where_python_stops() {
        assert_eq!(position(""), Some((0, "Expecting value")));
        assert_eq!(position("   "), Some((3, "Expecting value")));
        assert_eq!(
            position("{"),
            Some((1, "Expecting property name enclosed in double quotes"))
        );
        assert_eq!(position(r#"{"endpoint":"#), Some((12, "Expecting value")));
        assert_eq!(position(r#"{"a" 1}"#), Some((5, "Expecting ':' delimiter")));
        assert_eq!(
            position(r#"{"a":1 "b"}"#),
            Some((7, "Expecting ',' delimiter"))
        );
        assert_eq!(
            position(r#"{"a":1,}"#),
            Some((6, "Illegal trailing comma before end of object"))
        );
        assert_eq!(
            position("[1,]"),
            Some((2, "Illegal trailing comma before end of array"))
        );
        assert_eq!(position("[1 2]"), Some((3, "Expecting ',' delimiter")));
        assert_eq!(position("{} x"), Some((3, "Extra data")));
        assert_eq!(position("1."), Some((1, "Extra data")));
        assert_eq!(position("01"), Some((1, "Extra data")));
        assert_eq!(position("1e+"), Some((1, "Extra data")));
        assert_eq!(position("-"), Some((0, "Expecting value")));
        assert_eq!(position("nul"), Some((0, "Expecting value")));
        assert_eq!(position(r#"{"a":"\x"}"#), Some((6, "Invalid \\escape")));
        assert_eq!(position(r#""\u12""#), Some((2, "Invalid \\uXXXX escape")));
        assert_eq!(
            position(r#"["\u12zz"]"#),
            Some((3, "Invalid \\uXXXX escape"))
        );
        assert_eq!(
            position(r#""abc"#),
            Some((0, "Unterminated string starting at"))
        );
        assert_eq!(
            position("[\"a\u{1}\"]"),
            Some((3, "Invalid control character at"))
        );
        // 位置は文字で数える（é は UTF-8 で 2 バイトだが 1 字。`1` はバイトでは 6 番目、文字では 5 番目）。
        assert_eq!(
            position("[\"\u{e9}\" 1]"),
            Some((5, "Expecting ',' delimiter"))
        );
    }

    /// 単独のサロゲート（`\ud800`・UTF-8 に書いたもの）は印を立てて読み、対になったものは 1 字にまとめること。
    #[test]
    fn lone_surrogates_are_marked() {
        let escaped = loads(br#""a\ud800b""#).unwrap();
        let PyValue::Str(escaped) = escaped else {
            panic!("str のはず");
        };
        assert!(escaped.has_surrogate);
        let raw = loads(&[b'"', 0xed, 0xa0, 0x80, b'"']).unwrap();
        assert!(matches!(
            raw,
            PyValue::Str(PyStr {
                has_surrogate: true,
                ..
            })
        ));
        // 上位のあとに上位: 1 つ目は単独、2 つ目は次の回に読む。
        let PyValue::Str(two) = loads(br#""\ud800\ud800""#).unwrap() else {
            panic!("str のはず");
        };
        assert_eq!(two.text, "\u{fffd}\u{fffd}");
    }

    /// 文字の読み方: BOM つきの UTF-8・BOM の無い UTF-16・壊れた UTF-8（400）。
    #[test]
    fn encodings_are_detected_like_python() {
        let mut bom = vec![0xef, 0xbb, 0xbf];
        bom.extend_from_slice(b"[1]");
        assert_eq!(
            loads(&bom).unwrap(),
            PyValue::List(Some(vec![PyValue::Int("1".to_string())]))
        );
        let utf16: Vec<u8> = "[\"\u{e9}\"]"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(
            loads(&utf16).unwrap(),
            PyValue::List(Some(vec![text("\u{e9}")]))
        );
        assert_eq!(loads(&[b'"', 0xff, b'"']), Err(DECODE_ERROR));
        // 先頭が 0 の 5 バイトは UTF-16（BE）と読み、奇数の長さで誤り。
        assert_eq!(loads(&[0, b'[', 0, b']', 0]), Err(DECODE_ERROR));
        // 3 バイトは UTF-8 と読む（0 のバイトも字として読み、値の始めになれない）。
        assert_eq!(position("\u{0}[\u{0}"), Some((0, "Expecting value")));
    }

    /// 長すぎる整数と深すぎる入れ子は 400 の誤り（スタックを使い切らずに）。深いところの中身は持たない。
    #[test]
    fn limits_are_errors_of_their_own() {
        let long = "1".repeat(MAX_INT_DIGITS + 1);
        assert_eq!(loads(long.as_bytes()), Err(LoadError::Other("ValueError")));
        let fine = "9".repeat(MAX_INT_DIGITS);
        assert!(matches!(loads(fine.as_bytes()), Ok(PyValue::Int(_))));
        let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        assert_eq!(
            loads(deep.as_bytes()),
            Err(LoadError::Other("RecursionError"))
        );
        let limit = format!("{}{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
        assert!(loads(limit.as_bytes()).is_ok());
        let nested = loads(br#"{"a": {"b": {"c": [1]}}}"#).unwrap();
        let inner = nested.get("a").and_then(|a| a.get("b"));
        assert_eq!(inner, Some(&PyValue::Dict(None)));
    }
}
