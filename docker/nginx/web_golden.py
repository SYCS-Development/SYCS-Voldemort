"""nginx が自分で返す Web の答えを、Python の Web から作った基準と 1 つ残らず突き合わせる。

docker/nginx/smoke.sh が、作ったばかりの nginx のイメージを立ててから回す（CI の web-images。手元では回さない）:

    python3 docker/nginx/web_golden.py <nginx の Web の URL> <nginx に渡した許すホスト> <expected.json>...

基準は rust/apps/web/tests/fixtures/ の static_files と web_shell の expected.json。本物の Python の Web に
同じ要求を送った答え（Python の Web を 2026-11-30 に消す前に作って、固定したもの。Python から作り直す道具は無い）。
ただし、Web の静的ファイルの中身で決まる値（本文の sha256・長さ・Content-Length。答えに "body_of" の印が
あるもの）は、tools/web_goldens.py が今の webapp/static から作り直す（CI の Format）。印は本文の出どころの
覚え書きで、ここでは読まない。
要求ごとに、記録された要求（method・target・見出し）をそのまま nginx に送り、次を比べる:

- 状態
- 見出し: Python の答えにある見出しが、同じ値で全部あること（同じ名前が 2 つ以上なら値の組で）。
  nginx にしか無い見出しは NGINX_EXTRA のもの（日付・サーバー名・接続など）だけ許す
- 本文: 圧縮を戻してからの sha256（基準も、圧縮を戻したあとの本文の sha256 を持つ）

比べないもの: ETag と Last-Modified（どちらもファイルの mtime で決まり、作り方も違う。再検証が 1 回
起きるだけ）。nginx が圧縮した答えには Accept-Ranges が付かない（Python は付けたまま）ので、圧縮した
答えでは Accept-Ranges も比べない。

わざと違えたところは、基準の例の "nginx" にある（例の文書 cases.json に理由つきで書き、道具が写す）:

- {"status": 404, "why": "…"}           状態だけを比べる（/docs を出さない・HEAD に 200 など）
- {"ignore_headers": [...], "why": "…"}  書いた見出しを比べない（ほかは全部比べる）

nginx に渡した許すホストが、基準を作ったときの ALLOWED_HOSTS（基準の env）と違えば止まる。
"""

import gzip
import hashlib
import http.client
import json
import sys
from pathlib import Path
from urllib.parse import urlsplit

# どちらも値がファイルの mtime で決まり、作り方も違う（Python は md5、nginx は mtime と大きさの 16 進）。
IGNORED = frozenset({"etag", "last-modified"})
# nginx にしか無くてよい見出し（Python の TestClient は日付・サーバー名・接続を付けない）。
NGINX_EXTRA = frozenset(
    {
        "date",
        "server",
        "connection",
        "keep-alive",
        "transfer-encoding",
        "etag",
        "last-modified",
    }
)
TIMEOUT_SECONDS = 15

Answer = tuple[int, list[tuple[str, str]], bytes]
Report = tuple[int, list[str], list[str]]


def send(base_url: str, request: dict, default_host: str) -> Answer:
    """記録された要求を nginx にそのまま送り、（状態, 見出し〔名前は小文字〕, 本文）を返す。

    target は % のまま送る（http.client は戻さない）。Host が記録に無ければ、基準の base_url の
    Host を付ける（TestClient が付けたもの）。要求ごとに接続を作り直す（状態を持ち越さない）。
    """
    parts = urlsplit(base_url)
    headers = {name: value for name, value in request["headers"]}
    headers.setdefault("host", default_host)
    connection = http.client.HTTPConnection(parts.hostname, parts.port or 80, timeout=TIMEOUT_SECONDS)
    try:
        connection.request(request["method"], request["target"], headers=headers)
        response = connection.getresponse()
        body = response.read()
        pairs = [(name.lower(), value) for name, value in response.getheaders()]
        return response.status, pairs, body
    finally:
        connection.close()


def _grouped(pairs: list) -> dict[str, list[str]]:
    """見出しの並びを、名前ごとの値の並びにする。"""
    grouped: dict[str, list[str]] = {}
    for name, value in pairs:
        grouped.setdefault(name, []).append(value)
    return grouped


def compare(expected: dict, actual: Answer, override: dict) -> list[str]:
    """基準の答えと nginx の答えの食い違いを並べる（無ければ空）。override は例の "nginx"。"""
    status, pairs, body = actual
    problems: list[str] = []
    want_status = override.get("status", expected["status"])
    if status != want_status:
        problems.append(f"状態 {status}（基準 {want_status}）")
    if "status" in override:
        return problems
    got = _grouped(pairs)
    want = _grouped(expected["headers"])
    ignored = IGNORED | set(override.get("ignore_headers", []))
    if got.get("content-encoding") == ["gzip"]:
        ignored = ignored | {"accept-ranges"}
        try:
            body = gzip.decompress(body)
        except (OSError, EOFError) as exc:
            problems.append(f"gzip を戻せない: {exc}")
    for name, values in sorted(want.items()):
        if name not in ignored and sorted(got.get(name, [])) != sorted(values):
            problems.append(f"見出し {name}: {got.get(name)}（基準 {values}）")
    for name, values in sorted(got.items()):
        if name not in want and name not in NGINX_EXTRA and name not in ignored:
            problems.append(f"基準に無い見出し {name}: {values}")
    digest = hashlib.sha256(body).hexdigest()
    if digest != expected["body_sha256"]:
        got_body = f"{len(body)} バイト sha256={digest}"
        want_body = f"{expected['body_length']} バイト sha256={expected['body_sha256']}"
        problems.append(f"本文 {got_body}（基準 {want_body}）")
    return problems


def check_document(base_url: str, allowed_hosts: str, document: dict, label: str) -> Report:
    """1 つの基準の例を全部送って比べる。（比べた要求の数, 食い違い, わざと違えたところ）を返す。"""
    env_hosts = document.get("env", {}).get("ALLOWED_HOSTS")
    if env_hosts != allowed_hosts:
        raise SystemExit(f"{label}: 基準の ALLOWED_HOSTS「{env_hosts}」と nginx の「{allowed_hosts}」が違う")
    cases = document.get("cases") or []
    if not cases:
        raise SystemExit(f"{label}: 例が 1 つも無い")
    default_host = urlsplit(document["base_url"]).netloc
    checked = 0
    failures: list[str] = []
    notes: list[str] = []
    for case in cases:
        override = case.get("nginx") or {}
        if override:
            notes.append(f"{label} {case['name']}: {override.get('why', '')}")
        for index, step in enumerate(case["steps"], start=1):
            request = step["request"]
            where = f"{label} {case['name']} の {index} 回目 {request['method']} {request['target']}"
            try:
                actual = send(base_url, request, default_host)
            except OSError as exc:
                failures.append(f"{where}: {exc}")
                continue
            checked += 1
            failures.extend(f"{where}: {problem}" for problem in compare(step["response"], actual, override))
    return checked, failures, notes


def main(argv: list[str]) -> int:
    """基準を順に突き合わせ、食い違いがあれば並べて 1 を返す。"""
    if len(argv) < 3:
        print("使い方: python3 docker/nginx/web_golden.py <nginx の Web の URL> <許すホスト> <expected.json>...")
        return 2
    base_url, allowed_hosts, *paths = argv
    total = 0
    failures: list[str] = []
    notes: list[str] = []
    for path in paths:
        source = Path(path)
        if not source.is_file():
            raise SystemExit(f"{path} が無い（基準はリポジトリにあるもので固定してある。場所を確かめる）")
        document = json.loads(source.read_text(encoding="utf-8"))
        checked, found, noted = check_document(base_url, allowed_hosts, document, source.parent.name)
        total += checked
        failures.extend(found)
        notes.extend(noted)
    print(f"web_golden: {total} 回の要求を Python の基準と突き合わせた（わざと違えた例 {len(notes)} 個）")
    for note in notes:
        print(f"  違えてある: {note}")
    for failure in failures:
        print(f"NG: {failure}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
