"""値段の履歴の API（GET /api/prices/history）の基準（expected.json）を、本物の Python の Web から作る（W3-3）。

対象は webapp/app.py の price_history と、その前後で効くもの:

- 入力の検証と 422 の言葉（days は int の範囲、all は bool、start・end は date。pydantic の読み方そのもの）
- 範囲の計算（任意の範囲の丸め・all のときの最古の日からの日数・0001 年より前への溢れ）
- 呼ぶ順（all のときはキャッシュを見る前に最古の日を読む）と、履歴・最新の値段の 2 つのキャッシュ
- 既定の枠のレート制限・405・404・500

Rust の Web（rust/apps/web）の tests/prices_history_golden.rs が読む。差し替えるのは DB を読む 3 つ
（webapp/app.py が import した名前のところで）:

    load_history(session, days, end_date=…) → {金属の鍵: [{"date", "price_per_gram", "delta_from_previous"}]}
    load_latest_rows(session)               → {金属の鍵: 行}
    load_earliest_snapshot_date(session)    → 日付か None

例（cases.json）の service に、偽物が返すものを書く。本物の load_history は値段を float で返すので、例でも値段は
小数点つきの数で書く（整数で書くと、Python は整数のまま書き、Rust の型〔f64〕と食い違う）。
それ以外の書き方（値の印・要求の並び・接続元・時計・環境変数）は ../web_harness.py の説明のとおり。

作り直すとき（本番と同じ依存 requirements.txt で。CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/web/tests/fixtures/prices_history/generate.py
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
GENERATED_BY = "rust/apps/web/tests/fixtures/prices_history/generate.py"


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
