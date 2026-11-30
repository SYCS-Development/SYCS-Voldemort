"""VAPID の鍵の読み方・作り方・subject の基準（expected.json）を、本物の Python から作る（W3-7）。

Rust の src/push/vapid.rs が写すもの（tests/vapid_keys_golden.rs が読む）:

- keys: テスト用の鍵ごとの、vapid_service が書く PEM（PKCS#8）・SEC1 の PEM・Rust の書く形の PEM・配る公開鍵
  （_public_key_to_vapid）。Rust の書く形の PEM は、Python（load_pem_private_key と py_vapid の Vapid.from_file）が
  同じ鍵として読めることを、ここで確かめる（読めなければ止まる）
- subjects: webapp/vapid_service.py の _normalize_vapid_subject（入力 → 使う subject と、警告したか）
- configs: load_vapid_config（環境変数と、置き場のファイル → 設定か例外の型。終わりの置き場のファイルの中身と権限）
- private_keys: 送るときに pywebpush 2.5.0 が秘密鍵の文字を読む読み方（ファイルの名前なら py_vapid 1.9.6 の
  Vapid.from_file、そうでなければ Vapid.from_string）→ 配る形の公開鍵か、例外の型（P-256 でない鍵は NotP256）

**鍵はどれもテスト用の決め打ちの鍵**（cases.json の test_keys。本番では使わない）。例ごとに一時ディレクトリを作り、
環境変数と値の中の $tmp をそのパスにする（基準には $tmp のまま書く）。鍵を作る例は ec.generate_private_key を
generate_with のテスト用の鍵に差し替える（乱数の鍵は基準にしない）。

ファイルの中身の印: 文字はそのまま、{"$pkcs8_pem": 鍵}・{"$sec1_pem": 鍵}・{"$public_key": 鍵}（公開鍵と改行）・
{"$ed25519_pem": true}・{"$der_text": 鍵}（PKCS#8 の DER を base64url と改行で）・{"$crlf": 中身}（改行を CRLF に）・
{"$base64": …}（バイト）・{"$dir": true}（ディレクトリ）。
秘密鍵の文字の印: {"$raw_b64url": 鍵}・{"$raw_b64": 鍵}（= 付き）・{"$raw_hex": 16 進}・{"$pkcs8_der_b64url": 鍵}・
{"$sec1_der_b64url": 鍵}・{"$pkcs8_der_b64": 鍵}・{"$pkcs8_pem": 鍵}・{"$wrapped": [中身, 字の数, 区切り]}。

作り直すとき（本番と同じ依存 requirements.txt で。CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/web/tests/fixtures/vapid_keys/generate.py
"""

import base64
import json
import logging
import os
import stat
import sys
import tempfile
from pathlib import Path
from typing import Any
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import vapid_test_keys as test_keys  # noqa: E402
import web_harness as harness  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/web/tests/fixtures/vapid_keys/generate.py"
# 例の中の一時ディレクトリの印。
TMP = "$tmp"
# 先に置いたファイルの権限（Rust のテストも同じにする）。
PLACED_MODE = 0o644
# 例ごとに消してから入れ直す環境変数。
VAPID_ENV = ("VAPID_PUBLIC_KEY", "VAPID_PRIVATE_KEY", "VAPID_SUBJECT", "VAPID_AUTO_GENERATE", "VAPID_KEYS_DIR")


def vapid_modules() -> tuple[Any, Any]:
    """webapp.vapid_service と py_vapid.Vapid を読み込む（リポジトリの直下を sys.path に足す）。"""
    if str(harness.ROOT) not in sys.path:
        sys.path.insert(0, str(harness.ROOT))
    from py_vapid import Vapid
    from webapp import vapid_service

    return vapid_service, Vapid


class WarningCount(logging.Handler):
    """警告の数を数える（_normalize_vapid_subject が形の違う subject で警告したか）。"""

    def __init__(self) -> None:
        """0 から数える。"""
        super().__init__(level=logging.WARNING)
        self.count = 0

    def emit(self, record: logging.LogRecord) -> None:
        """1 つ数える。"""
        self.count += 1


def subject_result(vapid_service: Any, raw: str | None) -> dict[str, Any]:
    """1 つの subject の答え（使う subject と、警告したか）。"""
    handler = WarningCount()
    logger = logging.getLogger(vapid_service.__name__)
    logger.addHandler(handler)
    try:
        subject = vapid_service._normalize_vapid_subject(raw)
    finally:
        logger.removeHandler(handler)
    return {"input": raw, "subject": subject, "warned": handler.count > 0}


def file_bytes(value: Any, keys: dict[str, Any]) -> bytes | None:
    """置くファイルの中身（印はモジュールの説明。ディレクトリなら None）。"""
    if isinstance(value, str):
        return value.encode("utf-8")
    if not (isinstance(value, dict) and len(value) == 1):
        raise SystemExit(f"ファイルの中身が読めない: {value!r}")
    (mark, argument), *_ = value.items()
    if mark == "$dir":
        return None
    if mark == "$pkcs8_pem":
        return test_keys.pkcs8_pem(keys[argument]).encode("ascii")
    if mark == "$sec1_pem":
        return test_keys.sec1_pem(keys[argument]).encode("ascii")
    if mark == "$public_key":
        return (test_keys.b64url(test_keys.public_point(keys[argument])) + "\n").encode("ascii")
    if mark == "$ed25519_pem":
        return test_keys.ed25519_pem().encode("ascii")
    if mark == "$der_text":
        return (test_keys.b64url(test_keys.pkcs8_der(keys[argument])) + "\n").encode("ascii")
    if mark == "$crlf":
        inner = file_bytes(argument, keys)
        if inner is None:
            raise SystemExit("$crlf の中身にディレクトリは書けない")
        return inner.replace(b"\n", b"\r\n")
    if mark == "$base64":
        return base64.b64decode(argument)
    raise SystemExit(f"ファイルの中身の知らない印: {mark}")


def encoded_file(data: bytes | None) -> dict[str, Any]:
    """基準に書くファイルの中身（UTF-8 なら text、そうでなければ base64。ディレクトリは dir）。"""
    if data is None:
        return {"dir": True}
    try:
        return {"text": data.decode("utf-8")}
    except UnicodeDecodeError:
        return {"base64": base64.b64encode(data).decode("ascii")}


def place_files(root: Path, files: dict[str, Any], keys: dict[str, Any]) -> dict[str, Any]:
    """一時ディレクトリにファイルを置き（権限は PLACED_MODE）、置いたものを基準の形で返す。"""
    placed: dict[str, Any] = {}
    for name, value in files.items():
        data = file_bytes(value, keys)
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        if data is None:
            path.mkdir()
        else:
            path.write_bytes(data)
            os.chmod(path, PLACED_MODE)
        placed[name] = encoded_file(data)
    return placed


def read_tree(root: Path) -> dict[str, Any]:
    """一時ディレクトリの中身（相対パスの順。ファイルは中身と権限、ディレクトリは dir）。"""
    tree: dict[str, Any] = {}
    for path in sorted(root.rglob("*"), key=lambda p: p.relative_to(root).as_posix()):
        name = path.relative_to(root).as_posix()
        if path.is_dir():
            tree[name] = {"dir": True}
        else:
            entry = encoded_file(path.read_bytes())
            entry["mode"] = oct(stat.S_IMODE(path.stat().st_mode))
            tree[name] = entry
    return tree


def with_root(text: str, root: Path) -> str:
    """$tmp を一時ディレクトリのパスにする。"""
    return text.replace(TMP, str(root))


def without_root(text: str | None, root: Path) -> str | None:
    """一時ディレクトリのパスを $tmp に戻す（基準に書く形）。"""
    return None if text is None else text.replace(str(root), TMP)


def set_environment(env: dict[str, str], root: Path) -> None:
    """VAPID の環境変数を消してから、例の値（$tmp を開いたもの）を入れる。"""
    for name in VAPID_ENV:
        os.environ.pop(name, None)
    for name, value in env.items():
        os.environ[name] = with_root(value, root)


def config_result(vapid_service: Any, case: dict[str, Any], keys: dict[str, Any]) -> dict[str, Any]:
    """1 つの load_vapid_config の例を回す。"""
    root = Path(tempfile.mkdtemp(prefix="vapid-keys-fixture-"))
    placed = place_files(root, case.get("files") or {}, keys)
    env = dict(case.get("env") or {})
    set_environment(env, root)
    name = case.get("generate_with")

    def generate(*args: Any, **kwargs: Any) -> Any:
        """決め打ちのテスト用の鍵を返す（書いていなければ止める）。"""
        if name is None:
            raise SystemExit(f"{case['name']}: 例に書いていない鍵の生成（generate_with を書く）")
        return keys[name]

    with patch.object(vapid_service.ec, "generate_private_key", generate):
        try:
            config = vapid_service.load_vapid_config()
            result: dict[str, Any] = {
                "public_key": config.public_key,
                "private_key": without_root(config.private_key, root),
                "subject": config.subject,
            }
        except Exception as error:
            result = {"error": type(error).__name__}
    return {
        "name": case["name"],
        "note": case.get("note", ""),
        "env": env,
        "files": placed,
        "generate_with": name,
        "result": result,
        "files_after": read_tree(root),
    }


def private_value(value: Any, keys: dict[str, Any]) -> str:
    """秘密鍵の文字（印はモジュールの説明。$tmp は開かない）。"""
    if isinstance(value, str):
        return value
    if not (isinstance(value, dict) and len(value) == 1):
        raise SystemExit(f"秘密鍵の文字が読めない: {value!r}")
    (mark, argument), *_ = value.items()
    if mark == "$raw_b64url":
        return test_keys.b64url(test_keys.raw_scalar(keys[argument]))
    if mark == "$raw_b64":
        return base64.b64encode(test_keys.raw_scalar(keys[argument])).decode("ascii")
    if mark == "$raw_hex":
        return test_keys.b64url(bytes.fromhex(argument))
    if mark == "$pkcs8_der_b64url":
        return test_keys.b64url(test_keys.pkcs8_der(keys[argument]))
    if mark == "$sec1_der_b64url":
        return test_keys.b64url(test_keys.sec1_der(keys[argument]))
    if mark == "$pkcs8_der_b64":
        return base64.b64encode(test_keys.pkcs8_der(keys[argument])).decode("ascii")
    if mark == "$pkcs8_pem":
        return test_keys.pkcs8_pem(keys[argument])
    if mark == "$wrapped":
        inner, every, separator = argument
        text = private_value(inner, keys)
        return separator.join(text[at : at + int(every)] for at in range(0, len(text), int(every)))
    raise SystemExit(f"秘密鍵の文字の知らない印: {mark}")


def pywebpush_public_key(vapid_class: Any, value: str) -> dict[str, Any]:
    """pywebpush の webpush が vapid_private_key（文字）を読む読み方で読み、配る形の公開鍵にする。"""
    from cryptography.hazmat.primitives.asymmetric import ec

    try:
        if os.path.isfile(value):
            vapid = vapid_class.from_file(private_key_file=value)
        else:
            vapid = vapid_class.from_string(private_key=value)
        key = vapid.private_key
    except Exception as error:
        return {"error": type(error).__name__}
    if not isinstance(key, ec.EllipticCurvePrivateKey) or key.curve.name != "secp256r1":
        return {"error": "NotP256"}
    return {"public_key": test_keys.b64url(test_keys.public_point(key))}


def private_key_result(vapid_class: Any, case: dict[str, Any], keys: dict[str, Any]) -> dict[str, Any]:
    """1 つの秘密鍵の文字の例を回す。"""
    root = Path(tempfile.mkdtemp(prefix="vapid-private-fixture-"))
    placed = place_files(root, case.get("files") or {}, keys)
    value = private_value(case["value"], keys)
    return {
        "name": case["name"],
        "note": case.get("note", ""),
        "value": value,
        "files": placed,
        "result": pywebpush_public_key(vapid_class, with_root(value, root)),
    }


def key_entry(vapid_service: Any, vapid_class: Any, key: Any) -> dict[str, Any]:
    """テスト用の鍵 1 つの書き方。Rust の書く形の PEM を、Python の 2 つの読み手が読めることを確かめる。"""
    test_keys.check_rustcrypto_readable(key)
    rustcrypto = test_keys.rustcrypto_pkcs8_pem(key)
    public_key = vapid_service._public_key_to_vapid(key.public_key())
    root = Path(tempfile.mkdtemp(prefix="vapid-rustcrypto-fixture-"))
    pem_file = root / "private_key.pem"
    pem_file.write_text(rustcrypto, encoding="utf-8")
    read_back = pywebpush_public_key(vapid_class, str(pem_file))
    if read_back != {"public_key": public_key}:
        raise SystemExit(f"Rust の書く形の PEM を py_vapid が読めない: {read_back}")
    python_pem = test_keys.pkcs8_pem(key)
    return {
        "public_key": public_key,
        "python_pem": python_pem,
        "python_sec1_pem": test_keys.sec1_pem(key),
        "rustcrypto_pem": rustcrypto,
        "python_pem_is_rustcrypto_pem": python_pem == rustcrypto,
    }


def check_names(sections: list[list[dict[str, Any]]]) -> None:
    """configs と private_keys の名前が重ならないこと（Rust のテストは名前で引く）。"""
    for section in sections:
        names = [case["name"] for case in section]
        duplicated = sorted({name for name in names if names.count(name) > 1})
        if duplicated:
            raise SystemExit(f"例の名前が重なっている: {', '.join(duplicated)}")


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る。"""
    check_names([document["configs"], document["private_keys"]])
    vapid_service, vapid_class = vapid_modules()
    keys = {name: test_keys.private_key(value) for name, value in document["test_keys"].items()}
    entries = {name: key_entry(vapid_service, vapid_class, key) for name, key in keys.items()}
    return {
        "generated_by": GENERATED_BY,
        "test_keys": document["test_keys"],
        "keys": entries,
        "subjects": [subject_result(vapid_service, raw) for raw in document["subjects"]],
        "configs": [config_result(vapid_service, case, keys) for case in document["configs"]],
        "private_keys": [private_key_result(vapid_class, case, keys) for case in document["private_keys"]],
    }


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    document = json.loads(source.read_text(encoding="utf-8"))
    harness.write_json(target, build(document))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
