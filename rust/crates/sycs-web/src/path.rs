//! URL のパスを、uvicorn と同じく `%XX` を戻した文字列にする。
//!
//! Starlette は、uvicorn が戻したあとのパス（`scope["path"]`）で経路を引く。だから `%2F` は `/` として区切りになり、
//! `%0A` は改行になる。axum の経路は戻す前のパスで引くので、Python と同じ答えを出したい経路では、ここで戻した
//! パスを使って自分で引く（配信の `apps/cdn` がそうしている）。
//!
//! ほかに、starlette が URL を組み直すときのパス（`request.url.path`。[`url_path`]）と、付け替え先の `Location` の
//! 逃がし方（`urllib.parse.quote`。[`quote`]）もここに置く（公開サイトの `apps/web` が使う。管理画面の `apps/admin` の
//! `python::url_path`・`python::quote` と同じ写し）。

use std::fmt::Write as _;

use percent_encoding::percent_decode_str;

/// 戻したパス。uvicorn の `urllib.parse.unquote(raw_path)`（UTF-8 として読めない並びは U+FFFD にする）。
///
/// `%` のあとに 16 進が 2 つ続かないものは、そのまま残す（Python も同じ）。`+` は空白にしない（`unquote_plus` ではない）。
pub fn decoded(raw: &str) -> String {
    percent_decode_str(raw).decode_utf8_lossy().into_owned()
}

/// `request.url.path`。starlette 1.10 は戻したパスの `?`・`#`・`\` を `%3F`・`%23`・`%5C` に戻してから URL を組み直し
/// （[`url_path_escaped`]）、`urlsplit` する。なのでタブと改行（`\t`・`\r`・`\n`）だけが消え、ほかは残る。
pub fn url_path(decoded: &str) -> String {
    url_path_escaped(decoded)
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect()
}

/// starlette 1.10 の `URL(scope=…)` がパスに当てる置き換え（`?`→`%3F`、`#`→`%23`、`\`→`%5C`）。
pub fn url_path_escaped(decoded: &str) -> String {
    decoded
        .replace('?', "%3F")
        .replace('#', "%23")
        .replace('\\', "%5C")
}

/// `urllib.parse.quote(text, safe=safe)`。UTF-8 のバイトごとに、英数字・`_.-~`・`safe` の文字はそのまま、ほかは
/// `%XX`（大文字の 16 進）にする。`safe` は ASCII だけ。
pub fn quote(text: &str, safe: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for &byte in text.as_bytes() {
        let c = char::from(byte);
        if byte.is_ascii_alphanumeric()
            || b"_.-~".contains(&byte)
            || (byte.is_ascii() && safe.contains(c))
        {
            out.push(c);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 区切りの `/`・改行・日本語・読めない並び・壊れた `%`・`+` が、Python の unquote と同じに戻ること。
    #[test]
    fn paths_are_decoded_like_uvicorn() {
        assert_eq!(decoded("/a%2Fb"), "/a/b");
        assert_eq!(decoded("/x%0A"), "/x\n");
        assert_eq!(decoded("/%E3%81%82"), "/あ");
        assert_eq!(decoded("/%e3%81%82"), "/あ");
        assert_eq!(decoded("/%FF"), "/\u{fffd}");
        assert_eq!(decoded("/%zz%4"), "/%zz%4");
        assert_eq!(decoded("/a+b"), "/a+b");
    }

    /// request.url.path がタブと改行を消し、? と # と \ を逃がすこと。quote が safe の外を大文字の %XX にすること。
    #[test]
    fn url_paths_and_quoting_match_starlette() {
        assert_eq!(url_path("/api/purity/options\n"), "/api/purity/options");
        assert_eq!(url_path("/a\tb\r"), "/ab");
        assert_eq!(url_path("/api?x/y#z\\"), "/api%3Fx/y%23z%5C");
        assert_eq!(url_path_escaped("/a\n?"), "/a\n%3F");
        assert_eq!(
            quote("/a b/あ#x", ":/%#?=@[]!$&'()*+,;"),
            "/a%20b/%E3%81%82#x"
        );
        assert_eq!(quote("a~b_c-d.e", ""), "a~b_c-d.e");
    }
}
