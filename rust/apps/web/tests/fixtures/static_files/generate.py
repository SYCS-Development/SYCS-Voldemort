"""Web の /static/…（VersionedStaticFiles）の基準（expected.json）を、本物の Python の Web から作る。

nginx は /static/… を、焼き込んだ webapp/static から自分で返す（docker/nginx/sycs.conf.template）。
その答えが Python と同じか（型・Cache-Control・Vary・圧縮・404・405・.. の扱い・許すホスト）を、
CI の web-images が docker/nginx/web_golden.py でこの基準と突き合わせる。書き方は
../nginx_served.py と ../web_harness.py のとおり。

例は 2 つから作る:

- cases.json に書いた例（版の判定・HEAD・Range・無いファイル・ディレクトリ・..・405・許すホスト）
- webapp/static の全部のファイルの GET（file:<パス>。型と本文を全部の拡張子で確かめる）と、拡張子
  ごとに最初の 1 つを gzip で受ける GET（gzip:<拡張子>。starlette が圧縮する型と、しない型の両方）。
  ファイルを足せば例も増える（書き足し忘れが無い）

作り直すとき（本番と同じ依存 requirements.txt で。CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/web/tests/fixtures/static_files/generate.py
"""

import sys
from pathlib import Path
from typing import Any
from urllib.parse import quote

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import nginx_served  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/web/tests/fixtures/static_files/generate.py"
# リポジトリの直下（static_files → fixtures → tests → web → apps → rust → 直下）。
STATIC_DIR = HERE.parents[5] / "webapp" / "static"
FILE_NOTE = "置き場のファイルそのもの（型・大きさ・Cache-Control・Vary）"
GZIP_NOTE = "gzip を受ける要求。starlette が圧縮しない型（画像・フォント）は、圧縮せず Vary も付けない"


def _case(name: str, note: str, request: dict[str, Any]) -> dict[str, Any]:
    """要求 1 つの例（どれも 200 のはず。道具の確かめに使う）。"""
    return {"name": name, "note": note, "requests": [{**request, "expect_status": 200}]}


def file_cases() -> list[dict[str, Any]]:
    """webapp/static の全部のファイルの GET と、拡張子ごとに最初の 1 つの gzip の GET（パスの順）。"""
    files = sorted(path.relative_to(STATIC_DIR).as_posix() for path in STATIC_DIR.rglob("*") if path.is_file())
    if not files:
        raise SystemExit(f"{STATIC_DIR} にファイルが無い")
    cases: list[dict[str, Any]] = []
    compressed: set[str] = set()
    for relative in files:
        target = "/static/" + quote(relative)
        cases.append(_case(f"file:{relative}", FILE_NOTE, {"method": "GET", "target": target}))
        suffix = Path(relative).suffix.lower()
        if suffix in compressed:
            continue
        compressed.add(suffix)
        request = {"method": "GET", "target": target, "headers": {"accept-encoding": "gzip"}}
        cases.append(_case(f"gzip:{suffix}", GZIP_NOTE, request))
    return cases


if __name__ == "__main__":
    sys.exit(nginx_served.main(sys.argv[1:], CASES, OUTPUT, GENERATED_BY, file_cases))
