"""docker/statuspage-report-smoke.sh が立てる、にせの相手（nginx・管理画面・Statuspage の API）。

    python statuspage-report-mock.py <状態を置くディレクトリ>

statuspage-report は、nginx（5001 と 8000）・管理画面（5001）・Statuspage の API を呼ぶ。確かめのときは、この 1 つの
プロセスが 5001 と 8000 で待ち受けて、3 つとも演じる（コンテナに nginx・管理画面の名前を付けて、スクリプトの既定の
URL のまま届くようにする）。本物の Statuspage へは出ない。

状態はファイルで持つ（確かめる側が `docker exec` で書き換え、受けた要求を読む）。

    bot                 /metrics の sycs_up{app="bot"} の値。absent なら行を出さない。Discord への ping
                        （sycs_bot_gateway_latency_seconds）は、0（落ちた）でも出す。本物も、Bot が最後に報告した
                        数を 2 分残すので
    admin               down なら、ログイン画面が 503 を返す
    web-delay-ms        /health が答える前に待つミリ秒（Web だけを遅くして、遅いほうを送ることを確かめる）
    component-<ID>      その ID のコンポーネントの、いまの状態（PATCH で書き換わる）
    requests.log        API（/v1/…）に来た要求。1 行に 1 つの JSON

標準ライブラリだけで動く（tools/requirements.txt の頭に書いた決まり）。
"""

import json
import re
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

STATE = Path(sys.argv[1])
# 確かめ用の鍵。本物の鍵と同じ形（Authorization: OAuth <鍵>）で来なければ、本物と同じく 401 で断る。
AUTHORIZATION = "OAuth smoke-only-key"
COMPONENT = re.compile(r"^/v1/pages/smokepage/components/([a-z0-9]+)$")
METRIC = re.compile(r"^/v1/pages/smokepage/metrics/([a-z0-9]+)/data$")
LOCK = threading.Lock()


def state(name: str, default: str) -> str:
    path = STATE / name
    return path.read_text(encoding="utf-8").strip() if path.exists() else default


class Handler(BaseHTTPRequestHandler):
    def log_message(self, format: str, *args: object) -> None:
        """要求ごとの行は出さない（確かめが落ちたときに見るのは requests.log）。"""

    def answer(self, status: int, body: str, kind: str = "text/plain; charset=utf-8") -> None:
        data = body.encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def body(self) -> str:
        return self.rfile.read(int(self.headers.get("Content-Length") or 0)).decode("utf-8")

    def record(self, body: str) -> None:
        line = json.dumps(
            {
                "method": self.command,
                "path": self.path,
                "authorization": self.headers.get("Authorization"),
                "body": body,
            }
        )
        with LOCK, (STATE / "requests.log").open("a", encoding="utf-8") as log:
            log.write(line + "\n")

    def stack(self) -> None:
        """nginx と管理画面の役（Statuspage の API ではない道）。"""
        if self.path == "/admin/login":
            if state("admin", "up") == "down":
                self.answer(503, "down")
            else:
                self.answer(200, "<title>ログイン - SYCS Voldemort</title>")
        elif self.path == "/health":
            time.sleep(int(state("web-delay-ms", "0")) / 1000)
            # 本物の Web と同じく、許したホスト（localhost）でなければ 400 で断る。
            if self.headers.get("Host") == "localhost":
                self.answer(200, '{"status":"ok"}', "application/json")
            else:
                self.answer(400, "bad host")
        elif self.path == "/metrics":
            lines = ['sycs_up{app="admin"} 1', 'sycs_up{app="cdn"} 1', 'sycs_up{app="web-1"} 1']
            bot = state("bot", "1")
            if bot != "absent":
                lines.append(f'sycs_up{{app="bot"}} {bot}')
                lines.append('sycs_bot_gateway_latency_seconds{app="bot"} 0.0432')
            self.answer(200, "\n".join(lines) + "\n")
        else:
            self.answer(404, "not found")

    def api(self) -> None:
        """Statuspage の API の役。来た要求は、断ったものも含めて全部控える。"""
        body = self.body()
        self.record(body)
        if self.headers.get("Authorization") != AUTHORIZATION:
            self.answer(401, '{"error":"Could not authenticate"}', "application/json")
            return
        component = COMPONENT.match(self.path)
        if component and self.command in ("GET", "PATCH"):
            name = f"component-{component.group(1)}"
            if self.command == "PATCH":
                (STATE / name).write_text(json.loads(body)["component"]["status"], encoding="utf-8")
            status = state(name, "operational")
            self.answer(200, json.dumps({"id": component.group(1), "status": status}), "application/json")
        elif METRIC.match(self.path) and self.command == "POST":
            self.answer(201, json.dumps({"data": json.loads(body)["data"]}), "application/json")
        else:
            self.answer(404, '{"error":"Not found"}', "application/json")

    def route(self) -> None:
        if self.path.startswith("/v1/"):
            self.api()
        else:
            self.stack()

    do_GET = route
    do_PATCH = route
    do_POST = route


def main() -> None:
    STATE.mkdir(parents=True, exist_ok=True)
    (STATE / "requests.log").touch()
    servers = [ThreadingHTTPServer(("0.0.0.0", port), Handler) for port in (5001, 8000)]
    for server in servers[1:]:
        threading.Thread(target=server.serve_forever, daemon=True).start()
    print("ready", flush=True)
    servers[0].serve_forever()


if __name__ == "__main__":
    main()
