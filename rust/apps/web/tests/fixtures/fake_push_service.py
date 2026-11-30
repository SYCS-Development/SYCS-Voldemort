"""Web Push の基準（webpush・push_dispatch_pg。W3-8）が使う、偽物の Push サービスとテスト用の鍵の読み方。

**ここで使う鍵と乱数はどれもテスト用**（RFC 8291 の 5. の例の鍵・auth・salt、RFC 6979 の A.2.5 の P-256 の鍵。どれも
RFC に載っている公開の値で、本番では使わない）。値は各基準の cases.json の test_keys に書いてある。

偽物の Push サービスは 127.0.0.1 の空いた口で待ち受け（aiohttp）、届いた要求（メソッド・場所と問い合わせ・見出し・
本文）をそのまま控え、決めた状態を返す。本物の Push サービス（FCM・Mozilla・Apple）には触らない。

- replies: 場所（request.path）ごとの答え。数なら状態だけ、辞書なら status と body。"*" は場所の無いときの答え。
  どれも無ければ 201
- 見出しは名前を小文字にし、名前の順に並べる（同じ名前の中は届いた順のまま）
"""

import base64
import socket
from typing import Any

from cryptography.hazmat.primitives.asymmetric import ec

# 答えを決めていない要求への状態（FCM などが成功に返す 201）。
DEFAULT_STATUS = 201


def b64url_decode(text: str) -> bytes:
    """base64url（= が無くてもよい）を読む。"""
    return base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))


def b64url_encode(data: bytes) -> str:
    """base64url・= 無し（Web Push の鍵の書き方）。"""
    return base64.urlsafe_b64encode(data).decode("ascii").rstrip("=")


def scalar_key(raw: bytes) -> ec.EllipticCurvePrivateKey:
    """32 バイトの秘密の値から P-256 の秘密鍵を作る（乱数を使わない）。"""
    return ec.derive_private_key(int.from_bytes(raw, "big"), ec.SECP256R1())


def pywebpush_key_bytes(text: str) -> bytes:
    """pywebpush 2.5.0 の WebPusher が購読の鍵を読む読み方（_repad してから urlsafe_b64decode）。"""
    data = text.encode("utf8")
    return base64.urlsafe_b64decode(data + b"===="[: len(data) % 4])


def expand(value: Any) -> str:
    """{"$repeat": [[文字, 回数], …]} をつないだ文字にする（文字はそのまま）。長い本文と鍵の境目を例に書くため。"""
    if isinstance(value, str):
        return value
    if isinstance(value, dict) and set(value) == {"$repeat"}:
        return "".join(str(text) * int(count) for text, count in value["$repeat"])
    raise SystemExit(f"文字か $repeat を書く（{value!r}）")


def closed_base() -> str:
    """誰も待ち受けていない口（いったん取って閉じる）の http://127.0.0.1:<口>。"""
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    return f"http://127.0.0.1:{port}"


class FakePushService:
    """偽物の Push サービス。決めた状態を返し、届いた要求を控える。"""

    def __init__(self) -> None:
        """答えと控えを空で始める。"""
        self.replies: dict[str, Any] = {}
        self.received: list[dict[str, Any]] = []
        self.base = ""
        self.authority = ""
        self._runner: Any = None

    def reply_for(self, path: str) -> tuple[int, str]:
        """その場所への答え（状態と本文）。"""
        reply = self.replies.get(path, self.replies.get("*", DEFAULT_STATUS))
        if isinstance(reply, dict):
            return int(reply.get("status", DEFAULT_STATUS)), str(reply.get("body", ""))
        return int(reply), ""

    async def handle(self, request: Any) -> Any:
        """要求を 1 つ受ける（本文まで読んでから答える）。"""
        from aiohttp import web

        body = await request.read()
        headers = sorted(
            ([name.decode("latin-1").lower(), value.decode("latin-1")] for name, value in request.raw_headers),
            key=lambda item: item[0],
        )
        self.received.append({"method": request.method, "target": request.raw_path, "headers": headers, "body": body})
        status, text = self.reply_for(request.path)
        return web.Response(status=status, text=text)

    async def start(self) -> str:
        """127.0.0.1 の空いた口で待ち受け、http://127.0.0.1:<口> を返す。"""
        from aiohttp import web

        app = web.Application()
        app.router.add_route("*", "/{tail:.*}", self.handle)
        self._runner = web.AppRunner(app)
        await self._runner.setup()
        site = web.TCPSite(self._runner, "127.0.0.1", 0)
        await site.start()
        port = site._server.sockets[0].getsockname()[1]
        self.authority = f"127.0.0.1:{port}"
        self.base = f"http://{self.authority}"
        return self.base

    async def stop(self) -> None:
        """待ち受けをやめる。"""
        if self._runner is not None:
            await self._runner.cleanup()

    def take(self) -> list[dict[str, Any]]:
        """控えた要求を渡して、控えを空にする。"""
        taken, self.received = self.received, []
        return taken

    def mark(self, text: str) -> str:
        """口の番号を $port にする（回すたびに変わるので、基準には書かない）。"""
        return text.replace(self.authority, "127.0.0.1:$port") if self.authority else text
