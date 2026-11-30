//! RFC 8291（Web Push の暗号）と RFC 8188（`Content-Encoding: aes128gcm`）。Python の http_ece 1.2.1 の `encrypt`・
//! `decrypt` のうち、pywebpush 2.5.0 の `WebPusher.encode` が使う形（`version="aes128gcm"`・`dh` と `auth_secret`
//! あり・`rs=4096`・`keyid` なし）の写し。計画の 6.4。
//!
//! # 組み立て（http_ece の `derive_key`・`encrypt`）
//!
//! 1. 共有の秘密 = ECDH(送り手の使い捨ての秘密鍵, 受け手の公開鍵)（P-256。x 座標の 32 バイト）
//! 2. IKM = HKDF-SHA256(salt = 受け手の auth、IKM = 共有の秘密、info = `"WebPush: info\0"` ‖ 受け手の公開鍵 ‖
//!    送り手の公開鍵、32 バイト)。受け手の公開鍵は**購読の p256dh を読んだバイトのまま**（http_ece は渡された `dh` を
//!    そのまま使う）
//! 3. 鍵 = HKDF-SHA256(salt, IKM, `"Content-Encoding: aes128gcm\0"`, 16)・nonce = HKDF-SHA256(salt, IKM,
//!    `"Content-Encoding: nonce\0"`, 12)
//! 4. 平文を `rs − 17` バイトずつに切り、それぞれに区切り（最後は 0x02、ほかは 0x01）を足して AES-128-GCM で閉じる
//!    （nonce の後ろ 8 バイトとレコードの番号の XOR）。**詰め物は足さない**（http_ece は足さない）。平文が切れ目
//!    ちょうどで終わっても、空のレコードは足さない（Python の `range(0, len, chunk)` の回数だけ）
//! 5. 頭: salt（16）‖ rs（4 バイト・大きい桁から）‖ 鍵の印の長さ（1 バイト。65）‖ 送り手の公開鍵（非圧縮の点）
//!
//! salt と使い捨ての鍵は呼ぶ側が渡す（本番は OS の乱数。テストは決めた値にして、Python と同じバイトになることを
//! 比べる）。
//!
//! 突き合わせ: RFC 8291 の付録 A の途中の値と暗号文（このファイルのテスト）と、基準 `webpush` の `ece`（本物の
//! `http_ece.encrypt` に同じ salt と鍵を渡した暗号文。平文の長さと rs を変えて、レコードの切れ目を見る）。

use aes_gcm::Aes128Gcm;
use aes_gcm::aead::generic_array::GenericArray;
use aes_gcm::aead::{Aead, KeyInit};
use hkdf::Hkdf;
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use sha2::Sha256;

/// pywebpush が使うレコードの大きさ（http_ece の `rs` の既定）。
pub const RECORD_SIZE: u32 = 4096;
/// http_ece の `MAX_RECORD_SIZE`（2^31 − 1）。
pub const MAX_RECORD_SIZE: u32 = 0x7fff_ffff;
/// salt の長さ。
pub const SALT_LENGTH: usize = 16;
/// AES-128 の鍵の長さ（http_ece の `KEY_LENGTH`）。
const KEY_LENGTH: usize = 16;
/// nonce の長さ（http_ece の `NONCE_LENGTH`）。
const NONCE_LENGTH: usize = 12;
/// GCM の tag の長さ（http_ece の `TAG_LENGTH`）。
const TAG_LENGTH: usize = 16;
/// 1 レコードに足すもの（区切りの 1 バイトと tag。http_ece の `versions["aes128gcm"]["pad"] + 16`）。
const OVERHEAD: usize = 1 + TAG_LENGTH;
/// 頭のうち、鍵の印より前の長さ（salt・rs・鍵の印の長さ）。
const HEADER_LENGTH: usize = SALT_LENGTH + 4 + 1;
/// IKM の info の頭（RFC 8291 の 3.4）。
const WEBPUSH_INFO: &[u8] = b"WebPush: info\x00";
/// 鍵の info（RFC 8188 の 2.2）。
const KEY_INFO: &[u8] = b"Content-Encoding: aes128gcm\x00";
/// nonce の info（RFC 8188 の 2.3）。
const NONCE_INFO: &[u8] = b"Content-Encoding: nonce\x00";
/// 途中のレコードの区切り。
const DELIMITER: u8 = 0x01;
/// 最後のレコードの区切り。
const LAST_DELIMITER: u8 = 0x02;

/// 暗号にできない・戻せない（Python の `ECEException` か、cryptography の `ValueError`・`InvalidTag` にあたる）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EceError(pub String);

impl EceError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for EceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EceError {}

/// レコードを閉じる鍵と nonce（RFC 8188 の 2.2・2.3）。
#[derive(Clone, PartialEq, Eq)]
pub struct ContentKeys {
    /// AES-128-GCM の鍵。
    pub key: [u8; KEY_LENGTH],
    /// nonce の元（レコードの番号と XOR する）。
    pub nonce: [u8; NONCE_LENGTH],
}

impl std::fmt::Debug for ContentKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 鍵はログに残さない。
        f.write_str("ContentKeys { .. }")
    }
}

/// ECDH の共有の秘密（x 座標の 32 バイト。cryptography の `private_key.exchange(ec.ECDH(), …)`）。`peer` は SEC1 の
/// 点（非圧縮・圧縮。cryptography の `EllipticCurvePublicKey.from_encoded_point` と同じく、曲線に乗っていなければ誤り）。
pub fn shared_secret(private: &SecretKey, peer: &[u8]) -> Result<[u8; 32], EceError> {
    let public = PublicKey::from_sec1_bytes(peer)
        .map_err(|_| EceError::new("相手の公開鍵が P-256 の点として読めません"))?;
    let shared = p256::ecdh::diffie_hellman(private.to_nonzero_scalar(), public.as_affine());
    let mut secret = [0u8; 32];
    secret.copy_from_slice(shared.raw_secret_bytes());
    Ok(secret)
}

/// IKM（RFC 8291 の 3.4。http_ece の `derive_key` の auth_secret の HKDF。info は受け手 ‖ 送り手の公開鍵の順）。
pub fn input_keying_material(
    shared: &[u8],
    auth_secret: &[u8],
    receiver_public: &[u8],
    sender_public: &[u8],
) -> [u8; 32] {
    let mut info =
        Vec::with_capacity(WEBPUSH_INFO.len() + receiver_public.len() + sender_public.len());
    info.extend_from_slice(WEBPUSH_INFO);
    info.extend_from_slice(receiver_public);
    info.extend_from_slice(sender_public);
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(auth_secret), shared)
        .expand(&info, &mut ikm)
        .expect("HKDF-SHA256 は 32 バイトを出せる");
    ikm
}

/// 鍵と nonce（RFC 8188 の 2.2・2.3。http_ece の `derive_key` の最後）。
pub fn content_keys(ikm: &[u8], salt: &[u8]) -> ContentKeys {
    let prk = Hkdf::<Sha256>::new(Some(salt), ikm);
    let mut keys = ContentKeys {
        key: [0u8; KEY_LENGTH],
        nonce: [0u8; NONCE_LENGTH],
    };
    prk.expand(KEY_INFO, &mut keys.key)
        .expect("HKDF-SHA256 は 16 バイトを出せる");
    prk.expand(NONCE_INFO, &mut keys.nonce)
        .expect("HKDF-SHA256 は 12 バイトを出せる");
    keys
}

/// レコードの nonce（http_ece の `iv`: 後ろ 8 バイトを大きい桁からの数として、レコードの番号と XOR する）。
fn record_nonce(base: &[u8; NONCE_LENGTH], counter: u64) -> [u8; NONCE_LENGTH] {
    let mut mask = [0u8; 8];
    mask.copy_from_slice(&base[4..]);
    let mut nonce = *base;
    nonce[4..].copy_from_slice(&(u64::from_be_bytes(mask) ^ counter).to_be_bytes());
    nonce
}

/// AES-128-GCM（鍵は 16 バイトなので作れないことはない）。
fn cipher(keys: &ContentKeys) -> Aes128Gcm {
    Aes128Gcm::new_from_slice(&keys.key).expect("AES-128 の鍵は 16 バイト")
}

/// 平文を暗号にする（http_ece 1.2.1 の `encrypt(content, salt=salt, private_key=sender, dh=receiver_public,
/// auth_secret=auth_secret, version="aes128gcm", rs=rs)`）。答えは頭とレコードをつないだ本文。
pub fn encrypt(
    content: &[u8],
    salt: &[u8; SALT_LENGTH],
    sender: &SecretKey,
    receiver_public: &[u8],
    auth_secret: &[u8],
    rs: u32,
) -> Result<Vec<u8>, EceError> {
    let sender_point = sender.public_key().to_encoded_point(false);
    let sender_public = sender_point.as_bytes();
    // http_ece は鍵を作ってから rs を確かめる（受け手の公開鍵の誤りが先に出る）。
    let shared = shared_secret(sender, receiver_public)?;
    let ikm = input_keying_material(&shared, auth_secret, receiver_public, sender_public);
    let keys = content_keys(&ikm, salt);
    let record_size = usize::try_from(rs).map_err(|_| EceError::new("Too much content"))?;
    if record_size <= OVERHEAD {
        return Err(EceError::new("Record size too small"));
    }
    let chunk = record_size - OVERHEAD;
    let cipher = cipher(&keys);
    let mut records = Vec::with_capacity(content.len() + (content.len() / chunk + 1) * OVERHEAD);
    let mut start = 0usize;
    let mut counter = 0u64;
    while start < content.len() {
        let end = start.saturating_add(chunk).min(content.len());
        let last = start.saturating_add(chunk) >= content.len();
        let mut plain = Vec::with_capacity(end - start + 1);
        plain.extend_from_slice(&content[start..end]);
        plain.push(if last { LAST_DELIMITER } else { DELIMITER });
        let nonce = record_nonce(&keys.nonce, counter);
        let sealed = cipher
            .encrypt(GenericArray::from_slice(&nonce), plain.as_slice())
            .map_err(|_| EceError::new("AES-GCM で閉じられません"))?;
        records.extend_from_slice(&sealed);
        counter += 1;
        start = end;
    }
    if rs > MAX_RECORD_SIZE {
        return Err(EceError::new("Too much content"));
    }
    let key_id_length =
        u8::try_from(sender_public.len()).map_err(|_| EceError::new("keyid is too long"))?;
    let mut body = Vec::with_capacity(HEADER_LENGTH + sender_public.len() + records.len());
    body.extend_from_slice(salt);
    body.extend_from_slice(&rs.to_be_bytes());
    body.push(key_id_length);
    body.extend_from_slice(sender_public);
    body.extend_from_slice(&records);
    Ok(body)
}

/// 本文を平文に戻す（http_ece 1.2.1 の `decrypt(content, private_key=receiver, auth_secret=auth_secret,
/// version="aes128gcm")`。送り手の公開鍵は頭の鍵の印から読む）。受け手の側の写しで、基準のテストが暗号文を確かめる
/// のに使う（Web は送るだけ）。
pub fn decrypt(body: &[u8], receiver: &SecretKey, auth_secret: &[u8]) -> Result<Vec<u8>, EceError> {
    if body.len() < HEADER_LENGTH {
        return Err(EceError::new("Could not parse the content header"));
    }
    let salt = &body[..SALT_LENGTH];
    let mut rs_bytes = [0u8; 4];
    rs_bytes.copy_from_slice(&body[SALT_LENGTH..SALT_LENGTH + 4]);
    let rs = u32::from_be_bytes(rs_bytes);
    // Python の切り出し（`content[21 : 21 + id_len]`）と同じく、短くても誤りにしない。
    let key_end = (HEADER_LENGTH + usize::from(body[SALT_LENGTH + 4])).min(body.len());
    let sender_public = &body[HEADER_LENGTH..key_end];
    let content = &body[key_end..];
    let receiver_point = receiver.public_key().to_encoded_point(false);
    let shared = shared_secret(receiver, sender_public)?;
    let ikm = input_keying_material(
        &shared,
        auth_secret,
        receiver_point.as_bytes(),
        sender_public,
    );
    let keys = content_keys(&ikm, salt);
    let chunk = usize::try_from(rs).map_err(|_| EceError::new("Record size too large"))?;
    if chunk <= OVERHEAD {
        return Err(EceError::new("Record size too small"));
    }
    let cipher = cipher(&keys);
    let mut plain = Vec::with_capacity(content.len());
    let mut start = 0usize;
    let mut counter = 0u64;
    while start < content.len() {
        let end = start.saturating_add(chunk).min(content.len());
        let record = &content[start..end];
        if record.len() < TAG_LENGTH {
            return Err(EceError::new(
                "Authentication tag must be 16 bytes or longer",
            ));
        }
        let nonce = record_nonce(&keys.nonce, counter);
        let opened = cipher
            .decrypt(GenericArray::from_slice(&nonce), record)
            .map_err(|_| EceError::new("Decryption error: InvalidTag()"))?;
        let last = start.saturating_add(chunk) >= content.len();
        plain.extend_from_slice(unpad(&opened, last)?);
        counter += 1;
        start = end;
    }
    Ok(plain)
}

/// レコードの区切りを外す（http_ece の `unpad`。後ろの 0 を飛ばし、最初の 0 でないものが区切り）。
fn unpad(data: &[u8], last: bool) -> Result<&[u8], EceError> {
    let Some(at) = data.iter().rposition(|&byte| byte != 0) else {
        return Err(EceError::new("all zero record plaintext"));
    };
    match (last, data[at]) {
        (false, DELIMITER) | (true, LAST_DELIMITER) => Ok(&data[..at]),
        (false, _) => Err(EceError::new("record delimiter != 1")),
        (true, _) => Err(EceError::new("last record delimiter != 2")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::push::pybase64::{pyvapid_b64urldecode, urlsafe_b64encode_unpadded};

    // RFC 8291 の 5. と付録 A の例（RFC に載っている公開のテスト用の鍵と値。本番では使わない）。
    const UA_PRIVATE: &str = "q1dXpw3UpT5VOmu_cf_v6ih07Aems3njxI-JWgLcM94";
    const UA_PUBLIC: &str = concat!(
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcx",
        "aOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4"
    );
    const AS_PRIVATE: &str = "yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw";
    const AS_PUBLIC: &str = concat!(
        "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIg",
        "Dll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8"
    );
    const SALT: &str = "DGv6ra1nlYgDCS1FRnbzlw";
    const AUTH: &str = "BTBZMqHH6r4Tts7J_aSIgg";
    const ECDH_SECRET: &str = "kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs";
    const IKM: &str = "S4lYMb_L0FxCeq0WhDx813KgSYqU26kOyzWUdsXYyrg";
    const CEK: &str = "oIhVW04MRdy2XN9CiKLxTg";
    const NONCE: &str = "4h_95klXJ5E_qnoN";
    const PLAINTEXT: &str = "When I grow up, I want to be a watermelon";
    const BODY: &str = concat!(
        "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml",
        "mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPT",
        "pK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
    );

    fn bytes(text: &str) -> Vec<u8> {
        pyvapid_b64urldecode(text.as_bytes()).unwrap()
    }

    fn secret(text: &str) -> SecretKey {
        SecretKey::from_slice(&bytes(text)).unwrap()
    }

    fn salt() -> [u8; SALT_LENGTH] {
        bytes(SALT).try_into().unwrap()
    }

    fn public(secret: &SecretKey) -> String {
        urlsafe_b64encode_unpadded(secret.public_key().to_encoded_point(false).as_bytes())
    }

    /// RFC 8291 の付録 A の途中の値（共有の秘密・IKM・鍵・nonce）と、5. の暗号文（144 バイト）を、そのまま出すこと。
    #[test]
    fn the_rfc_8291_example_is_reproduced() {
        let receiver = secret(UA_PRIVATE);
        let sender = secret(AS_PRIVATE);
        assert_eq!(public(&receiver), UA_PUBLIC);
        assert_eq!(public(&sender), AS_PUBLIC);
        let shared = shared_secret(&sender, &bytes(UA_PUBLIC)).unwrap();
        assert_eq!(urlsafe_b64encode_unpadded(&shared), ECDH_SECRET);
        assert_eq!(shared_secret(&receiver, &bytes(AS_PUBLIC)).unwrap(), shared);
        let ikm =
            input_keying_material(&shared, &bytes(AUTH), &bytes(UA_PUBLIC), &bytes(AS_PUBLIC));
        assert_eq!(urlsafe_b64encode_unpadded(&ikm), IKM);
        let keys = content_keys(&ikm, &salt());
        assert_eq!(urlsafe_b64encode_unpadded(&keys.key), CEK);
        assert_eq!(urlsafe_b64encode_unpadded(&keys.nonce), NONCE);
        assert_eq!(
            format!("{keys:?}"),
            "ContentKeys { .. }",
            "鍵を Debug に出さない"
        );
        let body = encrypt(
            PLAINTEXT.as_bytes(),
            &salt(),
            &sender,
            &bytes(UA_PUBLIC),
            &bytes(AUTH),
            RECORD_SIZE,
        )
        .unwrap();
        assert_eq!(body.len(), 144);
        assert_eq!(urlsafe_b64encode_unpadded(&body), BODY);
        assert_eq!(
            decrypt(&body, &receiver, &bytes(AUTH)).unwrap(),
            PLAINTEXT.as_bytes()
        );
    }

    /// レコードの切れ目: rs 25（平文 8 バイトずつ）で 20 バイトは 3 つ、16 バイトは 2 つ（空のレコードを足さない）、
    /// 空の平文は頭だけ。どれも受け手の鍵で戻ること。
    #[test]
    fn records_are_cut_like_http_ece() {
        let receiver = secret(UA_PRIVATE);
        let sender = secret(AS_PRIVATE);
        let seal = |plain: &[u8], rs: u32| {
            encrypt(plain, &salt(), &sender, &bytes(UA_PUBLIC), &bytes(AUTH), rs)
        };
        let head = HEADER_LENGTH + 65;
        let twenty = seal(b"abcdefghijklmnopqrst", 25).unwrap();
        assert_eq!(twenty.len(), head + 25 + 25 + (4 + OVERHEAD));
        assert_eq!(&twenty[SALT_LENGTH..SALT_LENGTH + 4], &25u32.to_be_bytes());
        assert_eq!(twenty[SALT_LENGTH + 4], 65);
        assert_eq!(
            decrypt(&twenty, &receiver, &bytes(AUTH)).unwrap(),
            b"abcdefghijklmnopqrst"
        );
        let sixteen = seal(b"abcdefghijklmnop", 25).unwrap();
        assert_eq!(sixteen.len(), head + 25 + 25);
        assert_eq!(
            decrypt(&sixteen, &receiver, &bytes(AUTH)).unwrap(),
            b"abcdefghijklmnop"
        );
        let empty = seal(b"", RECORD_SIZE).unwrap();
        assert_eq!(empty.len(), head);
        assert_eq!(decrypt(&empty, &receiver, &bytes(AUTH)).unwrap(), b"");
        assert_eq!(seal(b"x", 17).unwrap_err().0, "Record size too small");
        assert_eq!(
            seal(b"x", MAX_RECORD_SIZE + 1).unwrap_err().0,
            "Too much content"
        );
        assert!(seal(b"x", 18).is_ok());
    }

    /// 受け手の公開鍵が点として読めなければ誤り。中身を書き換えた本文・違う auth は戻せない。
    #[test]
    fn broken_keys_and_bodies_are_refused() {
        let receiver = secret(UA_PRIVATE);
        let sender = secret(AS_PRIVATE);
        let mut off_curve = bytes(UA_PUBLIC);
        off_curve[64] ^= 1;
        assert!(
            encrypt(
                b"x",
                &salt(),
                &sender,
                &off_curve,
                &bytes(AUTH),
                RECORD_SIZE
            )
            .is_err()
        );
        assert!(encrypt(b"x", &salt(), &sender, &[], &bytes(AUTH), RECORD_SIZE).is_err());
        let body = encrypt(
            b"hello",
            &salt(),
            &sender,
            &bytes(UA_PUBLIC),
            &bytes(AUTH),
            RECORD_SIZE,
        )
        .unwrap();
        let mut tampered = body.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert_eq!(
            decrypt(&tampered, &receiver, &bytes(AUTH)).unwrap_err().0,
            "Decryption error: InvalidTag()"
        );
        assert!(decrypt(&body, &receiver, b"another secret").is_err());
        assert_eq!(
            decrypt(&body[..20], &receiver, &bytes(AUTH)).unwrap_err().0,
            "Could not parse the content header"
        );
    }

    /// nonce はレコードの番号と後ろ 8 バイトの XOR、区切りの外し方は http_ece の unpad と同じ。
    #[test]
    fn nonces_and_delimiters_follow_http_ece() {
        let base = [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
        assert_eq!(record_nonce(&base, 0), base);
        assert_eq!(
            record_nonce(&base, 1),
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 10]
        );
        assert_eq!(
            record_nonce(&base, 0x0100),
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 11]
        );
        assert_eq!(unpad(b"ab\x02\x00\x00", true).unwrap(), b"ab");
        assert_eq!(unpad(b"ab\x01", false).unwrap(), b"ab");
        assert_eq!(
            unpad(b"ab\x01", true).unwrap_err().0,
            "last record delimiter != 2"
        );
        assert_eq!(
            unpad(b"ab\x02", false).unwrap_err().0,
            "record delimiter != 1"
        );
        assert_eq!(
            unpad(b"\x00\x00", true).unwrap_err().0,
            "all zero record plaintext"
        );
    }
}
