//! 問い合わせ（`?` より後）の読み方。starlette の `request.query_params`
//! （`urllib.parse.parse_qsl(query, keep_blank_values=True)`）の写し。
//!
//! - `?` より後を latin-1 の文字として `&` で割る（空の欄は捨てる。`;` は区切りにしない。Python 3.10 から）
//! - `=` があれば最初の `=` で名前と値に分け、無ければ値は空（`keep_blank_values=True`）
//! - 名前と値に `unquote_plus` を当てる（[`unquote_plus`]）
//! - 同じ名前が何度もあれば、[`QueryParams::get`] は最後の値（starlette の `ImmutableMultiDict` の辞書は後の値が勝つ。
//!   FastAPI はこれで引く。公開サイトの基準 `prices_calculate` の `repeated_metal`・`repeated_grams` で確かめた）
//!
//! 管理画面（`apps/admin` の `params::QueryParams`・`python::form_unquote`）にも同じ写しがある。そちらをここへの
//! `pub use` に替えるのは、管理画面の塊と並んで動いている間は避けた（W3-1 の HANDBACK）。

use crate::proxy::latin1;

/// starlette の `request.query_params`（来た順の名前と値）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryParams {
    pairs: Vec<(String, String)>,
}

impl QueryParams {
    /// `?` より後（無ければ `None`）を読む（`parse_qsl(query, keep_blank_values=True)`）。
    pub fn parse(query: Option<&str>) -> Self {
        let mut pairs = Vec::new();
        for field in query.unwrap_or_default().split('&') {
            if field.is_empty() {
                continue;
            }
            let (name, value) = field.split_once('=').unwrap_or((field, ""));
            pairs.push((
                unquote_plus(name.as_bytes()),
                unquote_plus(value.as_bytes()),
            ));
        }
        Self { pairs }
    }

    /// その名前の値（`query_params.get(name)`。同じ名前が何度もあれば最後のもの）。
    pub fn get(&self, name: &str) -> Option<&str> {
        self.pairs
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// 来た順の名前と値（同じ名前もそのまま）。
    pub fn pairs(&self) -> &[(String, String)] {
        &self.pairs
    }
}

/// `urllib.parse.unquote_plus`（starlette の問い合わせとフォームの値の戻し方）。バイトを latin-1 で文字にし、`+` を空白に
/// してから、ASCII の続きごとに `%XX` を戻して UTF-8 として読む（読めない並びは U+FFFD。ASCII でない文字はそのまま）。
pub fn unquote_plus(raw: &[u8]) -> String {
    let text = latin1(raw).replace('+', " ");
    let mut out = String::with_capacity(text.len());
    let mut run: Vec<u8> = Vec::new();
    for c in text.chars() {
        if c.is_ascii() {
            run.push(u8::try_from(u32::from(c)).unwrap_or(b'?'));
        } else {
            flush_ascii(&mut out, &mut run);
            out.push(c);
        }
    }
    flush_ascii(&mut out, &mut run);
    out
}

fn flush_ascii(out: &mut String, run: &mut Vec<u8>) {
    if run.is_empty() {
        return;
    }
    let decoded: Vec<u8> = percent_encoding::percent_decode(run.as_slice()).collect();
    out.push_str(&String::from_utf8_lossy(&decoded));
    run.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 最後の値が勝ち、`+` は空白、`=` の無い欄は空、名前も戻し、空の欄は捨て、`;` では割らないこと。
    #[test]
    fn queries_are_read_like_starlette() {
        let raw = "limit=5&limit=10&q=a+b%20c&flag&%71x=1&&e=%FF&x=%E3%81%82&s=1;t=2&eq=a=b";
        let query = QueryParams::parse(Some(raw));
        assert_eq!(query.get("limit"), Some("10"));
        assert_eq!(query.get("q"), Some("a b c"));
        assert_eq!(query.get("flag"), Some(""));
        assert_eq!(query.get("qx"), Some("1"));
        assert_eq!(query.get("e"), Some("\u{fffd}"));
        assert_eq!(query.get("x"), Some("あ"));
        assert_eq!(query.get("s"), Some("1;t=2"));
        assert_eq!(query.get("eq"), Some("a=b"));
        assert_eq!(query.get("nope"), None);
        assert_eq!(query.pairs().len(), 9);
        assert_eq!(QueryParams::parse(None).get("q"), None);
        assert!(QueryParams::parse(Some("")).pairs().is_empty());
    }

    /// `%XX` は ASCII の続きごとに UTF-8 として戻し、latin-1 の文字はそのまま残すこと（Python の unquote と同じ）。
    #[test]
    fn unquoting_keeps_non_ascii_characters() {
        assert_eq!(unquote_plus(b"a+b%20c%E3%81%82"), "a b cあ");
        assert_eq!(unquote_plus(b"%E3%81\xe9%82"), "\u{fffd}\u{e9}\u{fffd}");
        assert_eq!(unquote_plus(b"%zz%4"), "%zz%4");
        assert_eq!(unquote_plus(b"%2B"), "+");
    }
}
