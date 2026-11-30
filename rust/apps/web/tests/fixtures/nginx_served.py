"""nginx が自分で返す Web の答えの基準（expected.json）を作る道具の共通部分。

static_files/generate.py と web_shell/generate.py が使う。Python の Web のうち、中身がイメージを
作るときに決まるもの（/static/…・書き換えた index.html と sw.js・manifest・受け皿・予約の 404）は、
nginx が自分で返す（計画 7.・11. の 2。docker/nginx/sycs.conf.template）。その答えが Python と
同じかを、本物の Python の Web の答え（この基準）と突き合わせて確かめる。突き合わせるのは
docker/nginx/web_golden.py（CI の web-images が、作ったばかりの nginx のイメージに当てる）。
Rust のテストは読まない（Rust の Web はこれらの経路を受けない）。

要求の送り方と記録は ../web_harness.py のまま。偽物の services は使わない（どの経路も DB に
触らないので、触ったら道具が止まる）。web_harness の記録に、ここで足すこと・変えること:

- 本文は sha256 と長さで持つ（body_sha256・body_length。圧縮を戻したあと）。1024 バイトまでの
  文字の本文だけ body も残す。静的ファイル（数百 KB の JS やフォント）をそのまま書くと大きくなる
- ETag と Last-Modified の値は <mtime> にする。どちらもファイルの mtime で決まり、checkout の
  たびに変わる（そのまま書くと、CI の「基準」が作るたびに差分を出す）。突き合わせでも比べない
- 例に "nginx" があれば、基準にも写す。nginx の答えをわざと Python と違えたところで、理由（why）と、
  状態だけを比べるか（status）、比べない見出し（ignore_headers）を書く

web_harness は基準を作るときだけ読む（tests/test_nginx_web.py が例の形を確かめるときは読まない。
読むと webapp を読み込む道具が丸ごとカバレッジの数に入る）。
"""

import base64
import hashlib
import json
import sys
from pathlib import Path
from types import ModuleType
from typing import Any, Callable

HERE = Path(__file__).resolve().parent
BODY_KEEP_LIMIT = 1024
MTIME_HEADERS = ("etag", "last-modified")
MTIME_MARK = "<mtime>"
OVERRIDE_KEYS = {"status", "ignore_headers", "why"}


def _harness() -> ModuleType:
    """../web_harness.py を読む（基準を作るときだけ）。"""
    if str(HERE) not in sys.path:
        sys.path.insert(0, str(HERE))
    import web_harness

    return web_harness


def _patches(service: dict[str, Any], calls: list[dict[str, Any]], library: dict[str, Any]) -> list[Any]:
    """DB や外へ行く関数を、全部「呼ばれたら止まる」偽物にする（nginx が返す経路は DB に触らない）。"""
    harness = _harness()
    return harness.service_patches(harness.WEB_SERVICES, service, calls, library)


def summarize(response: dict[str, Any]) -> None:
    """応答の本文を sha256 と長さにし、mtime で決まる見出しの値を印に替える（その場で書き換える）。"""
    if "body_base64" in response:
        raw = base64.b64decode(response.pop("body_base64"))
    else:
        raw = str(response.get("body", "")).encode("utf-8")
    if len(raw) > BODY_KEEP_LIMIT:
        response.pop("body", None)
    response["body_length"] = len(raw)
    response["body_sha256"] = hashlib.sha256(raw).hexdigest()
    headers = response["headers"]
    response["headers"] = [[name, MTIME_MARK if name in MTIME_HEADERS else value] for name, value in headers]


def check_override(case: dict[str, Any]) -> None:
    """例の "nginx" が読める形か確かめる。違えば止める。

    why（理由）が必ずあり、status は整数、ignore_headers は小文字の見出しの名前の並び。書き間違えたまま
    写すと、web_golden.py は黙って全部比べる（か、比べなさすぎる）。
    """
    override = case["nginx"]
    name = case["name"]
    if not isinstance(override, dict) or not str(override.get("why", "")).strip():
        raise SystemExit(f"{name}: nginx には理由（why）を書く")
    unknown = sorted(set(override) - OVERRIDE_KEYS)
    if unknown:
        raise SystemExit(f"{name}: nginx に知らない鍵がある: {', '.join(unknown)}")
    if "status" in override and not isinstance(override["status"], int):
        raise SystemExit(f"{name}: nginx の status は整数で書く")
    headers = override.get("ignore_headers", [])
    if not isinstance(headers, list) or any(not isinstance(h, str) or h != h.lower() for h in headers):
        raise SystemExit(f"{name}: nginx の ignore_headers は小文字の見出しの名前の並び")


def build(document: dict[str, Any], generated_by: str) -> dict[str, Any]:
    """例の文書を本物の Python の Web に通して、基準の中身を作る。"""
    harness = _harness()
    web, env = harness.load_web()
    results = harness.run_cases(web, document, _patches)
    for case, result in zip(document["cases"], results):
        for step in result["steps"]:
            summarize(step["response"])
        if "nginx" in case:
            check_override(case)
            result["nginx"] = case["nginx"]
    return {**harness.header(document, env, generated_by), "cases": results}


def main(
    argv: list[str],
    cases: Path,
    output: Path,
    generated_by: str,
    extra_cases: Callable[[], list[dict[str, Any]]] | None = None,
) -> int:
    """cases.json（引数があればそのパス）を読み、extra_cases の例を後ろに足して、expected.json に書く。"""
    source = Path(argv[0]) if argv else cases
    target = Path(argv[1]) if len(argv) > 1 else output
    document = json.loads(source.read_text(encoding="utf-8"))
    if extra_cases is not None:
        document = {**document, "cases": [*document["cases"], *extra_cases()]}
    _harness().write_json(target, build(document, generated_by))
    return 0
