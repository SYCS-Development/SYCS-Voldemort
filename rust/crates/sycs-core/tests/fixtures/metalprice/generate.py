"""貴金属の値段のまとめ取りの基準（expected.json）を、偽物の MetalpriceAPI と本物の Python から作る。

対象は services/metal_service.py の fetch_metal_prices_per_gram（W3-5。Web の日次の記録が使う。
1 回の要求でまとめて取り、断られたら・応答に無かったら 1 つずつ取り直す）。Rust の
rust/crates/sycs-core/src/metal.rs（MetalPrices::prices_per_gram）を、tests/metalprice_golden.rs が
同じ偽物の API に当てて突き合わせる。

- 偽物の API は、この道具の中に立てる（aiohttp。127.0.0.1 の空いた口）。受けた要求の場所と
  問い合わせを、送られてきたまま（raw_path）控える。答えは例の api（問い合わせの currencies の
  値ごと）。無ければ、頼まれた金属のうち default_rates にあるものを入れた成功の答え
- 例ごとに、覚えた値段を空にし、鍵・API の場所・覚える秒数を差し替える（config の定数を、
  metal_service が import した名前のところで）。例の calls を順に呼ぶ（覚えた値段は持ち越す）
- 答えは、取れた値段（コードと repr の組。dict の順のまま）か、例外（kind は MetalPriceError なら
  price、ValueError なら value、ほかは other。型の名前と文も書く）
- closed の例は、閉じた口に向ける（つながらない）

本番と同じ依存（requirements.txt）で。CI の「基準」が tools/fixtures/regen.py から回す:

    python rust/crates/sycs-core/tests/fixtures/metalprice/generate.py
"""

import asyncio
import json
import socket
import sys
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]
CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/crates/sycs-core/tests/fixtures/metalprice/generate.py"
API_KEY = "fixture-key"
API_PATH = "/v1/latest"
DEFAULT_TTL_SECONDS = 1800


class FakeApi:
    """偽物の MetalpriceAPI。例ごとに決めた答えを返し、受けた要求を記録する。"""

    def __init__(self, default_rates: dict[str, Any]) -> None:
        """既定の値段を受け取り、答えの表と受けた要求の記録を空で始める。"""
        self.default_rates = default_rates
        self.canned: dict[str, Any] = {}
        self.hits: list[str] = []

    def answer_for(self, currencies: str) -> dict[str, Any]:
        """currencies の値に決めた答え（無ければ、頼まれた金属の既定の値段を入れた成功の答え）。"""
        canned = self.canned.get(currencies)
        if canned is not None:
            return canned
        rates = {}
        for code in currencies.split(","):
            if code in self.default_rates:
                rates[f"JPY{code}"] = self.default_rates[code]
        return {"json": {"success": True, "base": "JPY", "rates": rates}}

    async def handle(self, request: Any) -> Any:
        """要求を 1 つ受ける。送られてきたままの場所と問い合わせを控えて、決めた答えを返す。"""
        from aiohttp import web

        self.hits.append(request.raw_path)
        canned = self.answer_for(request.query.get("currencies", ""))
        if "json" in canned:
            body = json.dumps(canned["json"], ensure_ascii=False).encode()
        else:
            body = str(canned.get("body", "")).encode()
        headers = {}
        content_type = canned.get("type", "application/json")
        if content_type:
            headers["Content-Type"] = content_type
        return web.Response(status=int(canned.get("status", 200)), body=body, headers=headers)

    async def start(self) -> str:
        """127.0.0.1 の空いている口で待ち受け、その場所（URL）を返す。"""
        from aiohttp import web

        app = web.Application()
        app.router.add_get(API_PATH, self.handle)
        runner = web.AppRunner(app)
        await runner.setup()
        site = web.TCPSite(runner, "127.0.0.1", 0)
        await site.start()
        port = site._server.sockets[0].getsockname()[1]
        return f"http://127.0.0.1:{port}{API_PATH}"


def closed_url() -> str:
    """誰も待ち受けていない口の URL（いったん取って閉じる）。"""
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    return f"http://127.0.0.1:{port}{API_PATH}"


def encode_error(service: Any, error: Exception) -> dict[str, Any]:
    """例外を、Rust のテストが比べる形にする（kind・型の名前・文）。"""
    if isinstance(error, service.MetalPriceError):
        kind = "price"
    elif isinstance(error, ValueError):
        kind = "value"
    else:
        kind = "other"
    return {"kind": kind, "type": type(error).__name__, "message": str(error)}


async def run_case(service: Any, api: FakeApi, base_url: str, case: dict[str, Any]) -> dict[str, Any]:
    """例を 1 つ回す（覚えた値段は空から始め、例の中では持ち越す）。"""
    api.canned = case.get("api", {})
    service._price_cache.clear()
    closed = closed_url() if case.get("closed") else None
    service.METALPRICE_BASE_URL = closed or base_url
    service.METALPRICE_API_KEY = None if case.get("no_key") else API_KEY
    service.METALPRICE_CACHE_TTL_SECONDS = int(case.get("ttl", DEFAULT_TTL_SECONDS))
    calls = []
    for codes in case["calls"]:
        start = len(api.hits)
        try:
            prices = await service.fetch_metal_prices_per_gram(codes)
            result: dict[str, Any] = {"prices": [[code, repr(price)] for code, price in prices.items()]}
        except Exception as error:
            result = {"error": encode_error(service, error)}
            if closed is not None:
                # 閉じた口の番号は、回すたびに変わる（OS が空いている口をくれる）。aiohttp の「つながらない」の文には
                # 番号が入るので、そのまま書くと基準が作るたびに変わる（2 回目の作り直しで差分になって分かった）。
                port = closed.split(":")[2].split("/")[0]
                result["error"]["message"] = result["error"]["message"].replace(port, "<port>")
        calls.append({"codes": codes, "hits": api.hits[start:], "result": result})
    recorded: dict[str, Any] = {"name": case["name"]}
    if case.get("note"):
        recorded["note"] = case["note"]
    recorded["calls"] = calls
    return recorded


def check_cases(document: dict[str, Any]) -> None:
    """例の名前が重ならず、どの例も calls を持つこと（Rust のテストは同じ順に回す）。"""
    names = [case["name"] for case in document["cases"]]
    duplicated = sorted({name for name in names if names.count(name) > 1})
    if duplicated:
        raise SystemExit(f"例の名前が重なっている: {', '.join(duplicated)}")
    for case in document["cases"]:
        if not isinstance(case.get("calls"), list) or not case["calls"]:
            raise SystemExit(f"{case['name']}: calls（呼ぶ金属のコードの並びの並び）が無い")


async def _run(document: dict[str, Any]) -> list[dict[str, Any]]:
    """偽物の API を立て、例を順に回す。"""
    import services.metal_service as service

    api = FakeApi(document["default_rates"])
    base_url = await api.start()
    return [await run_case(service, api, base_url, case) for case in document["cases"]]


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る。"""
    check_cases(document)
    if str(ROOT) not in sys.path:
        sys.path.insert(0, str(ROOT))
    cases = asyncio.run(_run(document))
    return {
        "generated_by": GENERATED_BY,
        "api_key": API_KEY,
        "default_ttl_seconds": DEFAULT_TTL_SECONDS,
        "default_rates": document["default_rates"],
        "cases": cases,
    }


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    document = json.loads(source.read_text(encoding="utf-8"))
    data = build(document)
    target.write_text(json.dumps(data, ensure_ascii=False, indent=1) + "\n", encoding="utf-8", newline="\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
