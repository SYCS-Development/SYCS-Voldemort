//! Python の base64 の読み書き（3.13）。VAPID の鍵の書き方と、py_vapid が鍵の文字を読むときの読み方の写し。
//!
//! - 書く: Web Push の公開鍵は base64url（`-`・`_`）で `=` を付けない（`webapp/vapid_service.py` の
//!   `_b64url_no_padding`）。標準の 64 文字（`+`・`/`・`=` 付き）も書ける（PEM の中身と、基準の道具の確かめに使う）
//! - 読む: Python 3.13 の `binascii.a2b_base64(…, strict_mode=False)`（`base64.b64decode` の既定）。**64 文字の外の字は
//!   飛ばし**、`=` は 4 つ組の 3 つ目より前なら飛ばし、4 つ組を閉じる `=` が来たら**そこで読むのをやめる**（あとは見ない）。
//!   最後が 4 つ組の途中なら誤り（1 文字だけ余れば「1 more than a multiple of 4」、ほかは「Incorrect padding」）
//! - py_vapid 1.9.6 の `b64urldecode`（`py_vapid/utils.py`）: `+`→`-`・`/`→`_` にしてから `"===="[len % 4:]` を足し、
//!   `base64.urlsafe_b64decode`（`-`→`+`・`_`→`/` に戻して上の読み方）。両方の 64 文字を受け、足す `=` の数は字の数
//!   （飛ばす字も数える）で決まる。
//!
//! W3-8（Web Push の送り方）も、購読の鍵（`p256dh`・`auth`）と JWT の読み書きにこれを使う。

use std::fmt;

/// 標準の 64 文字（`base64.b64encode`）。
const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
/// URL に使える 64 文字（`base64.urlsafe_b64encode`）。
const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// base64 として読めなかった理由（Python の `binascii.Error` の文）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Base64Error {
    /// 字の数が 4 の倍数より 1 つ多い（中は Python の文に入る数）。
    ExcessData(usize),
    /// 4 つ組の途中で終わった（`Incorrect padding`）。
    Padding,
}

impl fmt::Display for Base64Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExcessData(count) => write!(
                f,
                "Invalid base64-encoded string: number of data characters ({count}) cannot be 1 more than a multiple of 4"
            ),
            Self::Padding => f.write_str("Incorrect padding"),
        }
    }
}

impl std::error::Error for Base64Error {}

fn encode(data: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        let bits = (u32::from(chunk[0]) << 16) | (u32::from(second) << 8) | u32::from(third);
        // 3 バイトで 4 字、2 バイトで 3 字、1 バイトで 2 字。
        let symbols = chunk.len() + 1;
        for index in 0..4 {
            if index < symbols {
                let value = (bits >> (18 - 6 * index)) & 0x3f;
                out.push(char::from(alphabet[value as usize]));
            } else if pad {
                out.push('=');
            }
        }
    }
    out
}

/// `base64.urlsafe_b64encode(data).rstrip(b"=")`（Web Push の鍵の書き方）。
pub fn urlsafe_b64encode_unpadded(data: &[u8]) -> String {
    encode(data, URL_SAFE, false)
}

/// `base64.b64encode(data)`（標準の 64 文字・`=` 付き）。
pub fn b64encode(data: &[u8]) -> String {
    encode(data, STANDARD, true)
}

/// 標準の 64 文字の値（ほかの字は `None`。Python の `table_a2b_base64` の 0xff）。
fn standard_value(byte: u8) -> Option<u32> {
    let value = match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    };
    Some(u32::from(value))
}

/// Python 3.13 の `binascii.a2b_base64(data, strict_mode=False)`（モジュールの説明）。
pub fn a2b_base64(data: &[u8]) -> Result<Vec<u8>, Base64Error> {
    let mut out = Vec::with_capacity(data.len() / 4 * 3 + 3);
    let mut quad_pos = 0u8;
    let mut left = 0u32;
    let mut pads = 0u8;
    for &byte in data {
        if byte == b'=' {
            // 4 つ組の 3 つ目より前の `=` は飛ばす。閉じる数が揃ったら、そこで読み終える（あとの字は見ない）。
            if quad_pos >= 2 {
                pads += 1;
                if quad_pos + pads >= 4 {
                    return Ok(out);
                }
            }
            continue;
        }
        let Some(value) = standard_value(byte) else {
            continue;
        };
        pads = 0;
        match quad_pos {
            0 => {
                quad_pos = 1;
                left = value;
            }
            1 => {
                quad_pos = 2;
                out.push(((left << 2) | (value >> 4)) as u8);
                left = value & 0x0f;
            }
            2 => {
                quad_pos = 3;
                out.push(((left << 4) | (value >> 2)) as u8);
                left = value & 0x03;
            }
            _ => {
                quad_pos = 0;
                out.push(((left << 6) | value) as u8);
                left = 0;
            }
        }
    }
    match quad_pos {
        0 => Ok(out),
        1 => Err(Base64Error::ExcessData(out.len() / 3 * 4 + 1)),
        _ => Err(Base64Error::Padding),
    }
}

/// `base64.b64decode(data)`（標準の 64 文字。`validate=False`）。
pub fn b64decode(data: &[u8]) -> Result<Vec<u8>, Base64Error> {
    a2b_base64(data)
}

/// `base64.urlsafe_b64decode(data)`（`-`→`+`・`_`→`/` にしてから読む）。
pub fn urlsafe_b64decode(data: &[u8]) -> Result<Vec<u8>, Base64Error> {
    let translated: Vec<u8> = data
        .iter()
        .map(|&byte| match byte {
            b'-' => b'+',
            b'_' => b'/',
            other => other,
        })
        .collect();
    a2b_base64(&translated)
}

/// py_vapid 1.9.6 の `b64urldecode`（モジュールの説明。`=` は字の数で足す）。
pub fn pyvapid_b64urldecode(data: &[u8]) -> Result<Vec<u8>, Base64Error> {
    let mut padded: Vec<u8> = data
        .iter()
        .map(|&byte| match byte {
            b'+' => b'-',
            b'/' => b'_',
            other => other,
        })
        .collect();
    padded.extend_from_slice(&b"===="[data.len() % 4..]);
    urlsafe_b64decode(&padded)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 書き方: url-safe は `=` 無し、標準は `=` 付き（Python の `urlsafe_b64encode`・`b64encode` と同じ字）。
    #[test]
    fn encodings_match_python() {
        assert_eq!(urlsafe_b64encode_unpadded(b""), "");
        assert_eq!(urlsafe_b64encode_unpadded(b"f"), "Zg");
        assert_eq!(urlsafe_b64encode_unpadded(b"fo"), "Zm8");
        assert_eq!(urlsafe_b64encode_unpadded(b"foo"), "Zm9v");
        assert_eq!(urlsafe_b64encode_unpadded(&[0xfb, 0xff]), "-_8");
        assert_eq!(b64encode(&[0xfb, 0xff]), "+/8=");
        assert_eq!(b64encode(b"f"), "Zg==");
        assert_eq!(b64encode(b"foobar"), "Zm9vYmFy");
    }

    /// 読み方: 64 文字の外は飛ばし、閉じる `=` で読み終え、途中の `=` は飛ばす（Python 3.13 の strict でない読み方）。
    #[test]
    fn decoding_is_lenient_like_python() {
        assert_eq!(b64decode(b"Zm9v").unwrap(), b"foo");
        assert_eq!(b64decode(b"Zm9=").unwrap(), b"fo");
        assert_eq!(b64decode(b"Zg==").unwrap(), b"f");
        assert_eq!(b64decode(b"Zm9v\nZm9v").unwrap(), b"foofoo");
        assert_eq!(b64decode(b"Zg==Zm9v").unwrap(), b"f");
        assert_eq!(b64decode(b"=Zm=9v").unwrap(), b"foo");
        assert_eq!(b64decode(b"Zm 9v*").unwrap(), b"foo");
        assert_eq!(b64decode(b"Zg").unwrap_err(), Base64Error::Padding);
        assert_eq!(b64decode(b"Zm9").unwrap_err(), Base64Error::Padding);
        assert_eq!(b64decode(b"Z").unwrap_err(), Base64Error::ExcessData(1));
        assert_eq!(
            b64decode(b"Zm9vZ").unwrap_err(),
            Base64Error::ExcessData(5)
        );
        // 標準の読み方では `-`・`_` は 64 文字の外なので飛ばし、残る `8` の 1 字が余る。
        assert_eq!(
            b64decode(b"-_8=").unwrap_err(),
            Base64Error::ExcessData(1)
        );
        assert_eq!(urlsafe_b64decode(b"-_8=").unwrap(), [0xfb, 0xff]);
        assert!(Base64Error::Padding.to_string().contains("Incorrect padding"));
    }

    /// py_vapid の読み方: どちらの 64 文字も受け、`=` は字の数から足す（飛ばす字も数える）。
    #[test]
    fn pyvapid_decoding_pads_by_length() {
        assert_eq!(pyvapid_b64urldecode(b"Zg").unwrap(), b"f");
        assert_eq!(pyvapid_b64urldecode(b"Zm8").unwrap(), b"fo");
        assert_eq!(pyvapid_b64urldecode(b"Zm9v").unwrap(), b"foo");
        assert_eq!(pyvapid_b64urldecode(b"-_8").unwrap(), [0xfb, 0xff]);
        assert_eq!(pyvapid_b64urldecode(b"+/8").unwrap(), [0xfb, 0xff]);
        assert_eq!(pyvapid_b64urldecode(b"Zg==").unwrap(), b"f");
        assert_eq!(
            pyvapid_b64urldecode(b"Z").unwrap_err(),
            Base64Error::ExcessData(1)
        );
        // 改行の 1 字も数に入る（"Zg\n" は 3 字なので `=` を 1 つしか足さず、2 字の 4 つ組が閉じない）。
        assert_eq!(
            pyvapid_b64urldecode(b"Zg\n").unwrap_err(),
            Base64Error::Padding
        );
    }
}
