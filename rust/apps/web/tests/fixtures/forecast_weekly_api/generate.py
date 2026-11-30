"""予測の API（GET /api/prices/forecast-weekly）の基準（expected.json）を、本物の Python の Web から作る（W3-6）。

対象は webapp/app.py の weekly_forecast と、その前後で効くもの:

- 入力の検証と 422 の言葉（days は int の 1〜7。pydantic の読み方そのもの）
- 予測のキャッシュ（鍵は JST の今日と days。2 回目は保存済みを読まない。無いとき〔503〕はキャッシュに入れない）
- Cache-Control の no-store・503 の文・405・500・既定の枠のレート制限

Rust の Web（rust/apps/web）の tests/forecast_weekly_api_golden.rs が読む。差し替えるのは保存済みの予測を読む 1 つ
（webapp/app.py が import した名前のところで）:

    load_stored_weekly_forecast(session, days=…) → 予測の辞書か None

例（cases.json）の service に、偽物が返すものを書く（日数で切るのは本物の load_stored_weekly_forecast の仕事なので、
偽物は書いたものをそのまま返す。切り方は forecast_store_pg の基準が確かめる）。小数は小数点つきの数で書く。
それ以外の書き方（値の印・要求の並び・接続元・時計・環境変数）は ../web_harness.py の説明のとおり。

作り直すとき（本番と同じ依存 requirements.txt で。CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/web/tests/fixtures/forecast_weekly_api/generate.py
"""

import json
import sys
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import web_harness as harness  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/web/tests/fixtures/forecast_weekly_api/generate.py"


def _patches(service: dict[str, Any], calls: list[dict[str, Any]], library: dict[str, Any]) -> list[Any]:
    """例の service から、webapp/app.py の DB や外へ行く名前を差し替える patch を作る（書いていなければ止める）。"""
    return harness.service_patches(harness.WEB_SERVICES, service, calls, library)


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る（環境変数は道具の既定のまま）。"""
    web, env = harness.load_web()
    return {**harness.header(document, env, GENERATED_BY), "cases": harness.run_cases(web, document, _patches)}


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    document = json.loads(source.read_text(encoding="utf-8"))
    harness.write_json(target, build(document))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
