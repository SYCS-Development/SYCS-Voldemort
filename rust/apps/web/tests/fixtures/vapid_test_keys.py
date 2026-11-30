"""Web の VAPID の基準（push_api・vapid_keys）が使う、テスト用の決め打ちの鍵と、その書き方。W3-7。

**ここで作る鍵はどれも、基準のためだけに決めたテスト用の鍵で、本番では使わない。** 秘密の値は例の文書（cases.json の
test_keys）に 16 進で書いてあり、公開されている値（RFC 6979 の A.2.5 の P-256 の例の鍵など）にしてある。

- pkcs8_pem: webapp/vapid_service.py の _ensure_generated_keys と同じ書き方（cryptography の PKCS#8・暗号化なし）
- rustcrypto_pkcs8_pem: Rust の p256 crate（0.13）の to_pkcs8_pem が書くはずの形を、手で組んだもの（PKCS#8 の中の
  ECPrivateKey に曲線のパラメータを入れず、公開鍵を入れる。DER で 138 バイト）。道具は Python がこれを読めることを
  確かめ、Rust のテストは自分の書いた PEM がこれとバイトまで同じことを確かめる（Rust が書いた鍵を Python が読める）
"""

import base64

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec, ed25519

# DER の部品（OID は id-ecPublicKey と prime256v1）。
_ALGORITHM = bytes.fromhex("301306072a8648ce3d020106082a8648ce3d030107")
# PEM の 1 行の字の数。
_PEM_WIDTH = 64


def private_key(scalar_hex: str) -> ec.EllipticCurvePrivateKey:
    """16 進の秘密の値から、P-256 の秘密鍵を作る（乱数を使わない）。"""
    return ec.derive_private_key(int(scalar_hex, 16), ec.SECP256R1())


def pkcs8_pem(key: ec.EllipticCurvePrivateKey) -> str:
    """vapid_service._ensure_generated_keys が書くのと同じ PEM（PKCS#8・暗号化なし）。"""
    return key.private_bytes(
        encoding=serialization.Encoding.PEM,
        format=serialization.PrivateFormat.PKCS8,
        encryption_algorithm=serialization.NoEncryption(),
    ).decode("ascii")


def sec1_pem(key: ec.EllipticCurvePrivateKey) -> str:
    """SEC1（EC PRIVATE KEY）の PEM。"""
    return key.private_bytes(
        encoding=serialization.Encoding.PEM,
        format=serialization.PrivateFormat.TraditionalOpenSSL,
        encryption_algorithm=serialization.NoEncryption(),
    ).decode("ascii")


def pkcs8_der(key: ec.EllipticCurvePrivateKey) -> bytes:
    """PKCS#8 の DER。"""
    return key.private_bytes(
        encoding=serialization.Encoding.DER,
        format=serialization.PrivateFormat.PKCS8,
        encryption_algorithm=serialization.NoEncryption(),
    )


def sec1_der(key: ec.EllipticCurvePrivateKey) -> bytes:
    """SEC1 の DER。"""
    return key.private_bytes(
        encoding=serialization.Encoding.DER,
        format=serialization.PrivateFormat.TraditionalOpenSSL,
        encryption_algorithm=serialization.NoEncryption(),
    )


def raw_scalar(key: ec.EllipticCurvePrivateKey) -> bytes:
    """秘密の値の 32 バイト（大きい桁から）。"""
    return key.private_numbers().private_value.to_bytes(32, "big")


def public_point(key: ec.EllipticCurvePrivateKey) -> bytes:
    """非圧縮の公開鍵の点（0x04‖X‖Y の 65 バイト）。"""
    return key.public_key().public_bytes(
        encoding=serialization.Encoding.X962,
        format=serialization.PublicFormat.UncompressedPoint,
    )


def b64url(data: bytes) -> str:
    """base64url・= 無し（Web Push の鍵の書き方）。"""
    return base64.urlsafe_b64encode(data).decode("ascii").rstrip("=")


def pem_text(label: str, der: bytes) -> str:
    """DER を PEM に（標準の base64 を 64 字で折り、改行は LF、最後の行のあとにも改行）。"""
    body = base64.b64encode(der).decode("ascii")
    lines = [body[at : at + _PEM_WIDTH] for at in range(0, len(body), _PEM_WIDTH)]
    return f"-----BEGIN {label}-----\n" + "\n".join(lines) + f"\n-----END {label}-----\n"


def rustcrypto_pkcs8_der(key: ec.EllipticCurvePrivateKey) -> bytes:
    """p256 0.13 の to_pkcs8_der が書くはずの DER（モジュールの説明）。"""
    point = public_point(key)
    ec_private = (
        b"\x30\x6b"  # ECPrivateKey（107 バイト）
        + b"\x02\x01\x01"  # version 1
        + b"\x04\x20"
        + raw_scalar(key)  # privateKey（32 バイト）
        + b"\xa1\x44\x03\x42\x00"
        + point  # [1] publicKey（BIT STRING。65 バイト）
    )
    body = b"\x02\x01\x00" + _ALGORITHM + b"\x04\x6d" + ec_private
    return b"\x30\x81\x87" + body


def rustcrypto_pkcs8_pem(key: ec.EllipticCurvePrivateKey) -> str:
    """rustcrypto_pkcs8_der の PEM。"""
    return pem_text("PRIVATE KEY", rustcrypto_pkcs8_der(key))


def ed25519_pem() -> str:
    """EC でない鍵（Ed25519。値は 0〜31 の並び）の PKCS#8 の PEM（vapid_service が断る鍵）。"""
    key = ed25519.Ed25519PrivateKey.from_private_bytes(bytes(range(32)))
    return key.private_bytes(
        encoding=serialization.Encoding.PEM,
        format=serialization.PrivateFormat.PKCS8,
        encryption_algorithm=serialization.NoEncryption(),
    ).decode("ascii")


def check_rustcrypto_readable(key: ec.EllipticCurvePrivateKey) -> None:
    """Rust の書く形の PEM を、Python（vapid_service が使う load_pem_private_key）が同じ鍵として読めること。

    読めなければ止める（Rust が作った鍵を Python へ戻したときに読めない、を黙って基準にしない）。
    """
    pem = rustcrypto_pkcs8_pem(key).encode("ascii")
    loaded = serialization.load_pem_private_key(pem, password=None)
    if not isinstance(loaded, ec.EllipticCurvePrivateKey):
        raise SystemExit("Rust の書く形の PEM を、Python が EC の鍵として読まない")
    if loaded.private_numbers().private_value != key.private_numbers().private_value:
        raise SystemExit("Rust の書く形の PEM を、Python が別の鍵として読んだ")
