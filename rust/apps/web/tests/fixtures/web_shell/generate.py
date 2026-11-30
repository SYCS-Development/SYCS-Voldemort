"""Web の /static の外で nginx が自分で返すものの基準（expected.json）を、本物の Python の Web から作る。

対象は webapp/app.py の index・index_html・fallback_page（書き換えた index.html。render_index_html）、
service_worker（書き換えた sw.js。render_service_worker）、manifest と、受け皿が予約の先頭で返す 404、
FastAPI が自動で出す文書（/docs・/redoc・/openapi.json）、許さない Host の 400、GET のほかの 405。
nginx はこれらを、イメージを作るときに書き換えたファイル（docker/nginx/web_assets.sh）から自分で返す。
その答えが Python と同じかを、CI の web-images が docker/nginx/web_golden.py でこの基準と突き合わせる。
書き方は ../nginx_served.py と ../web_harness.py のとおり。

作り直すとき（本番と同じ依存 requirements.txt で。CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/web/tests/fixtures/web_shell/generate.py
"""

import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import nginx_served  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/web/tests/fixtures/web_shell/generate.py"


if __name__ == "__main__":
    sys.exit(nginx_served.main(sys.argv[1:], CASES, OUTPUT, GENERATED_BY))
