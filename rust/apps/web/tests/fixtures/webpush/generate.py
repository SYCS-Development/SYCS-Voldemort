"""Web Push の送り方の基準（expected.json）を、本物の pywebpush 2.5.0・py_vapid 1.9.6・http_ece 1.2.1 と、偽物の
Push サービスから作る（W3-8）。Rust の src/webpush/（ece・jwt・send）を、tests/webpush_golden.rs が突き合わせる。

鍵と乱数はどれもテスト用の決め打ち（cases.json の test_keys。RFC 8291 の 5. の例の鍵・auth・salt と、RFC 6979 の
A.2.5 の鍵。本番では使わない）。本物の Push サービスには触らない（偽物は ../fake_push_service.py）。

3 つの部分:

1. ece: http_ece.encrypt を、決めた salt・送り手の使い捨ての鍵・受け手の鍵で直に呼んだ暗号文（平文の長さとレコードの
   大きさ rs を変えて、レコードの切れ目を見る）。どれも受け手の秘密鍵で http_ece.decrypt して平文に戻ることを
   確かめてから書く。RFC 8291 の例は、RFC に書いてある暗号文と同じになることも確かめる（違えば止まる）
2. sends: webapp/push_service.py の send_push を、偽物の Push サービスに向けて呼ぶ。答え（成功・購読を消すか）と、
   pywebpush の webpush が投げた例外の種類（WebPushException なら状態も）、偽物に届いた要求（場所・見出し・本文と、
   受け手の秘密鍵で戻した平文）を書く。乱数（http_ece の os.urandom と pywebpush の ec.generate_private_key）は決めた
   値に差し替えるので、本文は毎回同じ。時刻（JWT の exp）は pywebpush の time.time を now に止める。ECDSA の署名は
   乱数のまま（cryptography が決める）なので、Authorization は形・JWT の頭と claims・公開鍵・署名の長さ・公開鍵で
   検証できたか、を書く
3. audiences: pywebpush.webpush(curl=True)（送らずに、送る見出しを curl の文にして返す）で、送り先の URL と subject
   ごとの JWT の claims、断られたときの例外の型を書く（curl の本文のファイルは一時ディレクトリに書かせる）

偽物の口の番号は回すたびに変わるので、基準には 127.0.0.1:$port と書く（Rust のテストも同じく置き換える）。
送り先の印: $server（偽物の http://127.0.0.1:<口>）・$authority（127.0.0.1:<口>）・$closed（誰も待ち受けない口）。

本番と同じ依存（requirements.txt）で。CI の「基準」が tools/fixtures/regen.py から回す:

    python rust/apps/web/tests/fixtures/webpush/generate.py
"""

import asyncio
import base64
import contextlib
import json
import re
import sys
import tempfile
from datetime import datetime
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import fake_push_service as fake  # noqa: E402
import vapid_test_keys as vapid_keys  # noqa: E402
import web_harness as harness  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/web/tests/fixtures/webpush/generate.py"
# Rust と比べない見出し（送る HTTP の道具が自分で付けるもの。requests の既定と http.client の Host）。
TRANSPORT_HEADERS = ["accept", "accept-encoding", "connection", "host", "user-agent"]
# Authorization の形（t と k を印にしたもの）。
AUTHORIZATION_LAYOUT = "vapid t=$token,k=$key"
# 例の部分と、それぞれの例が持つ鍵（Rust のテストは同じ順に回す）。
PARTS = ("ece", "sends", "audiences")


def check_document(document: dict[str, Any]) -> None:
    """例の名前が部分ごとに重ならず、どの部分にも例があること。"""
    for part in PARTS:
        names = [case["name"] for case in document[part]]
        if not names:
            raise SystemExit(f"{part} に例が無い")
        duplicated = sorted({name for name in names if names.count(name) > 1})
        if duplicated:
            raise SystemExit(f"{part} の例の名前が重なっている: {', '.join(duplicated)}")


def load_keys(test_keys: dict[str, str]) -> SimpleNamespace:
    """テスト用の鍵を読む（受け手の秘密鍵と公開鍵が合っていなければ止まる。写し間違いに気づくため）。"""
    vapid = vapid_keys.private_key(test_keys["vapid"])
    receiver = fake.scalar_key(fake.b64url_decode(test_keys["receiver_private"]))
    if fake.b64url_encode(vapid_keys.public_point(receiver)) != test_keys["receiver_public"]:
        raise SystemExit("test_keys の receiver_private と receiver_public が合っていない")
    return SimpleNamespace(
        vapid_raw=vapid_keys.b64url(vapid_keys.raw_scalar(vapid)),
        vapid_der=vapid_keys.b64url(vapid_keys.pkcs8_der(vapid)),
        vapid_pem=vapid_keys.pkcs8_pem(vapid),
        vapid_public=vapid_keys.b64url(vapid_keys.public_point(vapid)),
        receiver=receiver,
        receiver_public=test_keys["receiver_public"],
        auth=test_keys["auth"],
        sender=fake.scalar_key(fake.b64url_decode(test_keys["sender_private"])),
        salt=fake.b64url_decode(test_keys["salt"]),
    )


@contextlib.contextmanager
def fixed_randomness(keys: SimpleNamespace, now_ts: float) -> Any:
    """salt・使い捨ての鍵・時刻を決めた値にする（pywebpush と http_ece が import した名前のところで）。"""
    import http_ece
    import pywebpush
    from cryptography.hazmat.primitives.asymmetric import ec

    def urandom(size: int) -> bytes:
        """http_ece の salt（16 バイト）。"""
        if size != len(keys.salt):
            raise SystemExit(f"http_ece が {size} バイトの乱数を求めた（salt は 16 バイトのはず）")
        return keys.salt

    def generate_private_key(curve: Any, backend: Any = None) -> Any:
        """pywebpush の使い捨ての鍵（テスト用の決め打ち）。"""
        return keys.sender

    fake_ec = SimpleNamespace(generate_private_key=generate_private_key, SECP256R1=ec.SECP256R1)
    with (
        patch.object(http_ece, "os", SimpleNamespace(urandom=urandom)),
        patch.object(pywebpush, "ec", fake_ec),
        patch.object(pywebpush, "time", SimpleNamespace(time=lambda: now_ts)),
    ):
        yield


def split_authorization(value: str, service: fake.FakePushService | None) -> dict[str, Any]:
    """Authorization（vapid t=<JWT>,k=<公開鍵>）を、比べられる形にする（署名は長さと、検証できたかだけ）。"""
    from py_vapid import Vapid02

    match = re.fullmatch(r"vapid t=([^,]*),k=(.*)", value)
    if match is None:
        return {"raw": value}
    token, key = match.groups()
    parts = token.split(".")
    if len(parts) != 3:
        return {"raw": value}
    claims = fake.b64url_decode(parts[1]).decode("utf-8")
    return {
        "layout": AUTHORIZATION_LAYOUT,
        "header": fake.b64url_decode(parts[0]).decode("utf-8"),
        "claims": service.mark(claims) if service is not None else claims,
        "signature_bytes": len(fake.b64url_decode(parts[2])),
        "key": key,
        "verified": bool(Vapid02.verify(value)),
    }


def run_ece(case: dict[str, Any], keys: SimpleNamespace, document: dict[str, Any]) -> dict[str, Any]:
    """http_ece.encrypt を決めた salt と鍵で呼んだ暗号文（受け手の鍵で戻ることも確かめる）。"""
    import http_ece

    data = fake.expand(case["text"]).encode("utf-8")
    recorded = {"name": case["name"], "text": case["text"], "rs": case["rs"]}
    auth = fake.b64url_decode(keys.auth)
    try:
        body = http_ece.encrypt(
            data,
            salt=keys.salt,
            private_key=keys.sender,
            dh=fake.b64url_decode(keys.receiver_public),
            auth_secret=auth,
            version="aes128gcm",
            rs=int(case["rs"]),
        )
    except Exception as error:
        recorded["error"] = {"type": type(error).__name__, "message": getattr(error, "message", str(error))}
        return recorded
    if http_ece.decrypt(body, private_key=keys.receiver, auth_secret=auth, version="aes128gcm") != data:
        raise SystemExit(f"{case['name']}: http_ece.decrypt で平文に戻らない")
    rfc = document["rfc8291"]
    if case["text"] == rfc["plaintext"] and int(case["rs"]) == 4096 and fake.b64url_encode(body) != rfc["body"]:
        raise SystemExit("RFC 8291 の例の暗号文が、RFC に書いてあるものと違う（cases.json の鍵か本文の写し間違い）")
    recorded["body"] = base64.b64encode(body).decode("ascii")
    return recorded


def vapid_config(case: dict[str, Any], document: dict[str, Any], keys: SimpleNamespace, tmp: Path) -> Any:
    """例の private_key（raw・der・pem_file・broken_file・{"literal": …}・null）から VapidConfig を作る。"""
    from webapp.vapid_service import VapidConfig

    spec = case.get("private_key", "raw")
    private: str | None
    if spec is None:
        private = None
    elif isinstance(spec, dict):
        private = str(spec["literal"])
    elif spec == "raw":
        private = keys.vapid_raw
    elif spec == "der":
        private = keys.vapid_der
    elif spec in ("pem_file", "broken_file"):
        path = tmp / f"{case['name']}.pem"
        path.write_text(keys.vapid_pem if spec == "pem_file" else "not a key\n", encoding="utf-8")
        private = str(path)
    else:
        raise SystemExit(f"{case['name']}: 知らない private_key（{spec!r}）")
    subject = case.get("subject", document["subject"])
    return VapidConfig(public_key=keys.vapid_public, private_key=private, subject=subject)


def resolve(endpoint: str, service: fake.FakePushService, closed: str) -> str:
    """送り先の印（$server・$authority・$closed）を、いまの口に置き換える。"""
    resolved = endpoint.replace("$server", service.base).replace("$authority", service.authority)
    return resolved.replace("$closed", closed)


def record_request(
    request: dict[str, Any], service: fake.FakePushService, keys: SimpleNamespace, auth: str
) -> dict[str, Any]:
    """偽物に届いた要求を、基準に書く形にする（Authorization は分け、本文は受け手の鍵で平文に戻す）。"""
    import http_ece

    headers = []
    authorization: dict[str, Any] | None = None
    for name, value in request["headers"]:
        if name == "authorization":
            authorization = split_authorization(value, service)
        else:
            headers.append([name, service.mark(value)])
    body: bytes = request["body"]
    plaintext = ""
    if body:
        secret = fake.pywebpush_key_bytes(auth)
        opened = http_ece.decrypt(body, private_key=keys.receiver, auth_secret=secret, version="aes128gcm")
        plaintext = opened.decode("utf-8")
    return {
        "method": request["method"],
        "target": request["target"],
        "headers": headers,
        "authorization": authorization,
        "body": base64.b64encode(body).decode("ascii"),
        "plaintext": plaintext,
    }


async def run_send(
    case: dict[str, Any],
    document: dict[str, Any],
    keys: SimpleNamespace,
    service: fake.FakePushService,
    closed: str,
    tmp: Path,
) -> dict[str, Any]:
    """send_push を 1 回呼び、答え・例外の種類・偽物に届いた要求を書く。"""
    import pywebpush
    from py_vapid import VapidException
    from webapp import push_service

    real_webpush = pywebpush.webpush
    seen: dict[str, Any] = {}

    def recording_webpush(*args: Any, **kwargs: Any) -> Any:
        """本物の webpush を呼び、投げた例外の種類（と WebPushException の状態）を控える。"""
        seen["called"] = True
        try:
            return real_webpush(*args, **kwargs)
        except Exception as error:
            seen["exception"] = type(error).__name__
            seen["vapid"] = isinstance(error, VapidException)
            if isinstance(error, pywebpush.WebPushException):
                seen["status"] = getattr(getattr(error, "response", None), "status_code", None)
            raise

    endpoint = case.get("endpoint", f"$server/push/{case['name']}")
    p256dh = fake.expand(case.get("p256dh", keys.receiver_public))
    auth = fake.expand(case.get("auth", keys.auth))
    payload = fake.expand(case.get("payload", document["default_payload"]))
    service.replies = {"*": case.get("reply", fake.DEFAULT_STATUS)}
    push_service._cached_config = vapid_config(case, document, keys, tmp)
    subscription = {"endpoint": resolve(endpoint, service, closed), "keys": {"p256dh": p256dh, "auth": auth}}
    with patch.object(push_service, "webpush", recording_webpush):
        ok, remove = await push_service.send_push(subscription, payload)
    if not seen.get("called"):
        kind = "not_configured"
    elif "exception" not in seen:
        kind = "sent"
    elif "status" in seen:
        kind = "push_error"
    elif seen["vapid"]:
        kind = "vapid_error"
    else:
        kind = "unexpected"
    if ok != (kind == "sent"):
        raise SystemExit(f"{case['name']}: send_push の答え（{ok}）と例外の有無（{kind}）が合わない")
    requests = [record_request(request, service, keys, auth) for request in service.take()]
    for request in requests:
        if request["plaintext"] != payload:
            raise SystemExit(f"{case['name']}: 届いた本文を戻した平文が、送った本文と違う")
    recorded = {key: case[key] for key in ("name", "note") if key in case}
    recorded.update({key: case[key] for key in case if key not in ("name", "note")})
    recorded["result"] = {
        "ok": ok,
        "remove": remove,
        "kind": kind,
        "status": seen.get("status"),
        "exception": seen.get("exception"),
    }
    recorded["requests"] = requests
    return recorded


def run_audience(case: dict[str, Any], document: dict[str, Any], keys: SimpleNamespace) -> dict[str, Any]:
    """pywebpush.webpush(curl=True) で、その送り先の JWT の claims（か、断られたときの例外の型）を書く。"""
    import pywebpush

    recorded = {key: case[key] for key in case}
    subscription = {"endpoint": case["endpoint"], "keys": {"p256dh": keys.receiver_public, "auth": keys.auth}}
    claims = {"sub": case.get("subject", document["subject"])}
    with tempfile.TemporaryDirectory(prefix="webpush-curl-") as tmp, contextlib.chdir(tmp):
        try:
            curl = pywebpush.webpush(
                subscription, data="x", vapid_private_key=keys.vapid_raw, vapid_claims=claims, curl=True
            )
        except Exception as error:
            recorded["error"] = type(error).__name__
            return recorded
    match = re.search(r'-H "authorization: ([^"]*)"', str(curl))
    if match is None:
        raise SystemExit(f"{case['name']}: curl の文に authorization が無い")
    authorization = split_authorization(match.group(1), None)
    recorded["claims"] = authorization["claims"]
    recorded["verified"] = authorization["verified"]
    return recorded


async def _run(document: dict[str, Any], keys: SimpleNamespace) -> dict[str, Any]:
    """3 つの部分を順に回す（sends は偽物の Push サービスを立てて）。"""
    ece = [run_ece(case, keys, document) for case in document["ece"]]
    service = fake.FakePushService()
    await service.start()
    closed = fake.closed_base()
    sends = []
    with tempfile.TemporaryDirectory(prefix="webpush-keys-") as tmp:
        for case in document["sends"]:
            sends.append(await run_send(case, document, keys, service, closed, Path(tmp)))
    await service.stop()
    audiences = [run_audience(case, document, keys) for case in document["audiences"]]
    return {"ece": ece, "sends": sends, "audiences": audiences}


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る。"""
    check_document(document)
    harness.prepare_environment({})
    keys = load_keys(document["test_keys"])
    now_ts = datetime.fromisoformat(document["now"]).timestamp()
    with fixed_randomness(keys, now_ts):
        parts = asyncio.run(_run(document, keys))
    return {
        "generated_by": GENERATED_BY,
        "note": document["note"],
        "now": document["now"],
        "subject": document["subject"],
        "test_keys": document["test_keys"],
        "default_payload": document["default_payload"],
        "transport_headers": TRANSPORT_HEADERS,
        **parts,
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
