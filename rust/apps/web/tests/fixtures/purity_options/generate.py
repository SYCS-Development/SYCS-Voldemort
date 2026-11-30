"""純度の一覧（GET /api/purity/options）と /health の基準（expected.json）を、本物の Python の Web から作る。

対象は webapp/app.py の purity_options・health と、それを通して見る層:

- 経路の引き方（% を戻す・末尾の改行・受け皿の予約の先頭・405）
- 許すホスト（*. の形・www. への付け替え・IPv6 の Host）
- レート制限の数える相手（CF-Connecting-IP・X-Real-IP の書き方・読めない接続元）

Rust の Web（rust/apps/web）の tests/purity_options_golden.rs が読む。この 2 つの経路は DB を読まないので、
例に service は書かない（書いていない関数が呼ばれたら、道具が作り直しを止める）。

道具の決めごと（値の印・要求の並び・接続元・時計）は ../web_harness.py の説明のとおり。環境変数は、道具の既定
（FIXTURE_ENV）に EXTRA_ENV を重ねる（許すホストに www. と *. の形を足し、CF-Connecting-IP を信じる）。
重ねたものも基準の env に書くので、Rust のテストは同じ設定で app を組む。

作り直すとき（本番と同じ依存 requirements.txt で。CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/web/tests/fixtures/purity_options/generate.py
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
GENERATED_BY = "rust/apps/web/tests/fixtures/purity_options/generate.py"
# 道具の既定に重ねる環境変数（モジュールの説明）。
EXTRA_ENV = {
    "ALLOWED_HOSTS": "testserver,localhost,127.0.0.1,::1,www.example.com,*.wild.example",
    "TRUST_CF_HEADERS": "true",
}


def _patches(service: dict[str, Any], calls: list[dict[str, Any]], library: dict[str, Any]) -> list[Any]:
    """webapp/app.py の DB や外へ行く名前を、書いていなければ止める偽物に差し替える patch を作る。"""
    return harness.service_patches(harness.WEB_SERVICES, service, calls, library)


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る。"""
    web, env = harness.load_web(EXTRA_ENV)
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
