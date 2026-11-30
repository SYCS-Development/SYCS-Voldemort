"""SQL エディタの 5 本の経路の基準（expected.json）を、本物の Python の管理画面と偽物の asyncpg の接続から作る。

対象は webapp_admin/api/sql.py の list_servers・list_objects・table_ddl・run_query・cancel_query。Rust の
rust/apps/admin/src/sql/mod.rs を、tests/sql_api_golden.rs が、同じ偽物（Rust の Backend・Connection の実装）で
突き合わせる。本物の管理画面（webapp_admin/app.py の app）に、セッション・確かめ・CSRF・回数の制限・エラーの答えごと
通す。差し替えるのは sql._sources（接続先の DSN）と sql._connect（つなぐ。偽物の接続を返す）だけ。

偽物の接続は、Python が asyncpg に対して呼ぶ操作（transaction・start・commit・rollback・prepare・cursor・
cursor.fetch・statement.fetch・get_statusmsg・execute・fetch・fetchval・close）を、例に書いた答えで返し、
呼ばれた順に控える（引数・timeout・prepare と execute のときの _RUNNING の中身まで）。Rust のテストは同じ並びが
届くことを確かめる（読み取り専用の宣言・巻き戻し・後始末・印を文の前に覚えること）。

例（cases.json の cases）に書けるもの:

    sources       [ラベル, DSN] の並び（無ければ文書の sources）
    dev_user_id   DEV_USER_ID（無ければ文書の dev_user_id）
    running       はじめの _RUNNING（[token, server_id, database, pid] の並び）
    connect       _connect が呼ばれるたびに 1 つずつ使う答え。{"$http": "…"} は HTTPException(502)、
                  {"$raise": "RuntimeError", "message": "…"} は例外、ほかは偽物の接続:
                    pid・plan（prepare と execute が 1 つずつ使う）・fetch（conn.fetch の答えの並び）・
                    fetchval（conn.fetchval の答えの並び）・start_error・commit_error・rollback_error
                  plan の 1 つ: {"columns": [[名前, 型]], "rows": [[値…]], "status": …, "cursor_error": …,
                    "fetch_error": …}（行を返す文）・{"status": "UPDATE 1"}（返さない文）・execute なら状態の文字。
                    どれも、失敗の印（{"$pg": {...}}・{"$timeout": true}・{"$raise": …}）でもよい
    steps         要求の並び（method・target・session・headers・json・body・repeat・expect_status）

値は ../sql_values.py の印で書く。$pg は asyncpg.PostgresError（message・sqlstate・detail・hint・position を属性に。
args があれば例外の引数〔str(exc) の頭〕）。例の偽物の答えを使い切って足りなくなったら、作り直しを止める。

基準には、要求ごとに、送った要求（本文は文字、UTF-8 でなければ 16 進）・答え・偽物に届いた操作・あとの _RUNNING・
監査の記録（webapp_admin.api.sql の WARNING の文）を書く。elapsedMs は、sql.py の時計を止めて 0.0 にする。

作り直すとき（本番と同じ依存 requirements.txt で。CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/admin/tests/fixtures/sql_api/generate.py

**`from __future__ import annotations` を書かないこと**（FastAPI が注釈を引けなくなる。errors/generate.py の説明）。
"""

import asyncio
import builtins
import json
import logging
import os
import sys
from contextlib import ExitStack
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import admin_harness as harness  # noqa: E402
import sql_values  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/admin/tests/fixtures/sql_api/generate.py"
LOGGER = "webapp_admin.api.sql"


class Exhausted(Exception):
    """例に書いた偽物の答えが足りない（例の書き漏らし）。"""


def failure(spec: Any) -> Any:
    """失敗の印なら、投げる例外を作る（印でなければ None）。"""
    import asyncpg
    from fastapi import HTTPException

    if not isinstance(spec, dict):
        return None
    if "$pg" in spec:
        fields = spec["$pg"]
        exc = asyncpg.PostgresError(fields.get("args", fields.get("message")))
        for name in ("message", "sqlstate", "detail", "hint", "position"):
            setattr(exc, name, fields.get(name))
        return exc
    if "$timeout" in spec:
        return asyncio.TimeoutError()
    if "$http" in spec:
        return HTTPException(status_code=502, detail=spec["$http"])
    if "$raise" in spec:
        kind = getattr(builtins, str(spec["$raise"]), None)
        if not (isinstance(kind, type) and issubclass(kind, Exception)):
            raise SystemExit(f"$raise に書けるのは組み込みの例外だけ: {spec['$raise']}")
        return kind(str(spec.get("message", "")))
    return None


def raise_if_failure(spec: Any) -> None:
    """失敗の印なら投げる。"""
    exc = failure(spec)
    if exc is not None:
        raise exc


class Recorder:
    """偽物に届いた操作を控える（_RUNNING の中身も）。"""

    def __init__(self, sql: Any) -> None:
        """控えを空にする。"""
        self.sql = sql
        self.calls: list[dict[str, Any]] = []

    def running(self) -> list[list[Any]]:
        """いまの _RUNNING（入れた順。[token, server_id, database, pid]）。"""
        return [[token, *value] for token, value in self.sql._RUNNING.items()]

    def log(self, entry: dict[str, Any]) -> None:
        """1 つ控える。"""
        self.calls.append(entry)


def take(queue: list[Any], recorder: Recorder, name: str) -> Any:
    """偽物の答えを 1 つ使う（足りなければ控えて止める）。"""
    if not queue:
        recorder.log({"fn": name, "exhausted": True})
        raise Exhausted(name)
    return queue.pop(0)


class FakeTransaction:
    """asyncpg の Transaction の偽物。"""

    def __init__(self, connection: "FakeConnection") -> None:
        """接続を覚える。"""
        self.connection = connection

    async def start(self) -> None:
        """BEGIN（例の start_error があれば投げる）。"""
        self.connection.recorder.log({"fn": "start"})
        raise_if_failure(self.connection.spec.get("start_error"))

    async def commit(self) -> None:
        """COMMIT（例の commit_error があれば投げる）。"""
        self.connection.recorder.log({"fn": "commit"})
        raise_if_failure(self.connection.spec.get("commit_error"))

    async def rollback(self) -> None:
        """ROLLBACK（例の rollback_error があれば投げる）。"""
        self.connection.recorder.log({"fn": "rollback"})
        raise_if_failure(self.connection.spec.get("rollback_error"))


class FakeCursor:
    """asyncpg の Cursor の偽物。"""

    def __init__(self, recorder: Recorder, spec: dict[str, Any]) -> None:
        """文の例を覚える。"""
        self.recorder = recorder
        self.spec = spec

    async def fetch(self, n: int, timeout: Any = None) -> list[list[Any]]:
        """先頭から n 行（例の fetch_error があれば投げる）。"""
        self.recorder.log({"fn": "fetch_rows", "n": n, "timeout": float(timeout)})
        raise_if_failure(self.spec.get("fetch_error"))
        rows = [[sql_values.py_value(value) for value in row] for row in self.spec.get("rows", [])]
        return rows[:n]


class FakeStatement:
    """asyncpg の PreparedStatement の偽物。"""

    def __init__(self, recorder: Recorder, spec: dict[str, Any]) -> None:
        """文の例を覚える。"""
        self.recorder = recorder
        self.spec = spec

    def get_attributes(self) -> tuple[Any, ...]:
        """列（名前と型の名前）。"""
        columns = self.spec.get("columns") or []
        return tuple(SimpleNamespace(name=name, type=SimpleNamespace(name=kind)) for name, kind in columns)

    async def cursor(self, timeout: Any = None) -> FakeCursor:
        """入口を開く（例の cursor_error があれば投げる）。"""
        self.recorder.log({"fn": "cursor", "timeout": float(timeout)})
        raise_if_failure(self.spec.get("cursor_error"))
        return FakeCursor(self.recorder, self.spec)

    async def fetch(self, timeout: Any = None) -> list[Any]:
        """行を返さない文を流す（例の fetch_error があれば投げる）。"""
        self.recorder.log({"fn": "statement_fetch", "timeout": float(timeout)})
        raise_if_failure(self.spec.get("fetch_error"))
        return []

    def get_statusmsg(self) -> Any:
        """例の status（行を返す文の本物は None）。"""
        return self.spec.get("status")


class FakeConnection:
    """asyncpg の Connection の偽物（例の答えを順に返す）。"""

    def __init__(self, spec: dict[str, Any], recorder: Recorder) -> None:
        """例の答えの並びを写して持つ。"""
        self.spec = spec
        self.recorder = recorder
        self.plan = list(spec.get("plan") or [])
        self.fetch_queue = list(spec.get("fetch") or [])
        self.fetchval_queue = list(spec.get("fetchval") or [])

    def get_server_pid(self) -> int:
        """backend の pid。"""
        return int(self.spec.get("pid", 4242))

    def transaction(self, readonly: bool = False) -> FakeTransaction:
        """トランザクションを作る（作るだけ）。"""
        self.recorder.log({"fn": "transaction", "readonly": readonly})
        return FakeTransaction(self)

    async def prepare(self, sql_text: str, timeout: Any = None) -> FakeStatement:
        """文を準備する（plan を 1 つ使う）。"""
        entry = {"fn": "prepare", "sql": sql_text, "timeout": float(timeout), "running": self.recorder.running()}
        self.recorder.log(entry)
        item = take(self.plan, self.recorder, "prepare")
        raise_if_failure(item)
        return FakeStatement(self.recorder, item)

    async def execute(self, sql_text: str, timeout: Any = None) -> Any:
        """トランザクションの外の 1 文（plan を 1 つ使う。状態の文字を返す）。"""
        entry = {"fn": "execute", "sql": sql_text, "timeout": float(timeout), "running": self.recorder.running()}
        self.recorder.log(entry)
        item = take(self.plan, self.recorder, "execute")
        raise_if_failure(item)
        return item

    async def fetch(self, query: str, *args: Any, timeout: Any = None) -> list[dict[str, Any]]:
        """問い合わせの行（fetch を 1 つ使う。行は辞書）。"""
        entry = {"fn": "fetch", "query": query, "args": harness.encode(list(args)), "timeout": float(timeout)}
        self.recorder.log(entry)
        item = take(self.fetch_queue, self.recorder, "fetch")
        raise_if_failure(item)
        return [{key: sql_values.py_value(value) for key, value in row.items()} for row in item]

    async def fetchval(self, query: str, *args: Any, timeout: Any = None) -> Any:
        """問い合わせの値（fetchval を 1 つ使う）。"""
        entry = {"fn": "fetchval", "query": query, "args": harness.encode(list(args)), "timeout": float(timeout)}
        self.recorder.log(entry)
        item = take(self.fetchval_queue, self.recorder, "fetchval")
        raise_if_failure(item)
        return sql_values.py_value(item)

    async def close(self) -> None:
        """閉じる。"""
        self.recorder.log({"fn": "close"})


def fake_connect(connects: list[Any], recorder: Recorder) -> Any:
    """_connect の偽物（例の connect を 1 つずつ使う）。"""

    async def connect(server: dict[str, Any], database: Any, *, timeout_ms: Any = None) -> FakeConnection:
        """呼ばれた引数を控え、例の答えを返す（失敗の印なら投げる）。"""
        recorder.log({"fn": "connect", "server": server["id"], "database": database, "timeout_ms": timeout_ms})
        spec = take(connects, recorder, "connect")
        raise_if_failure(spec)
        return FakeConnection(spec, recorder)

    return connect


class AuditLog(logging.Handler):
    """webapp_admin.api.sql の記録を控える。"""

    def __init__(self) -> None:
        """控えを空にする。"""
        super().__init__(level=logging.WARNING)
        self.messages: list[str] = []

    def emit(self, record: logging.LogRecord) -> None:
        """文を控える。"""
        self.messages.append(record.getMessage())


def expand(value: Any) -> Any:
    """本文の印を開く（{"$repeat": [文字, 回数]} は文字をくり返したもの。並びと辞書の中も）。"""
    if isinstance(value, dict):
        if set(value) == {"$repeat"}:
            return str(value["$repeat"][0]) * int(value["$repeat"][1])
        return {key: expand(item) for key, item in value.items()}
    if isinstance(value, list):
        return [expand(item) for item in value]
    return value


def send(app: Any, step: dict[str, Any], cookie: Any) -> Any:
    """1 つの要求を送る（TestClient は要求ごとに作る。リダイレクトは追わない）。"""
    from starlette.testclient import TestClient

    headers = [(str(name).lower(), str(value)) for name, value in (step.get("headers") or {}).items()]
    if cookie is not None:
        headers.append(("cookie", f"{harness.COOKIE_NAME}={cookie}"))
    options: dict[str, Any] = {}
    if "json" in step:
        options["json"] = expand(step["json"])
    elif "body" in step:
        options["content"] = str(step["body"]).encode("utf-8")
    client = TestClient(app, base_url=harness.BASE_URL)
    try:
        return client.request(step["method"], step["target"], headers=headers, follow_redirects=False, **options)
    finally:
        client.close()


def record_request(response: Any) -> dict[str, Any]:
    """実際に送った要求（パス・見出し・本文。本文は UTF-8 なら文字、でなければ 16 進）。"""
    request = response.request
    record: dict[str, Any] = {
        "method": request.method,
        "target": request.url.raw_path.decode("ascii"),
        "headers": [[name.lower(), value] for name, value in request.headers.multi_items()],
    }
    try:
        record["body"] = request.content.decode("utf-8")
    except UnicodeDecodeError:
        record["body_hex"] = request.content.hex()
    return record


def run_case(app: Any, sql: Any, case: dict[str, Any], document: dict[str, Any]) -> dict[str, Any]:
    """1 つの例を回す（要求を順に送り、要求ごとに答え・届いた操作・あとの _RUNNING・記録を控える）。"""
    from webapp_admin.extensions import limiter

    limiter.reset()
    sql._RUNNING.clear()
    for token, server_id, database, pid in case.get("running") or []:
        sql._RUNNING[token] = (server_id, database, pid)
    recorder = Recorder(sql)
    connects = list(case.get("connect") or [])
    sources = [tuple(pair) for pair in case.get("sources", document["sources"])]
    audit = AuditLog()
    logging.getLogger(LOGGER).addHandler(audit)
    steps = []
    try:
        with ExitStack() as stack:
            stack.enter_context(patch.object(sql, "_sources", return_value=sources))
            stack.enter_context(patch.object(sql, "_connect", fake_connect(connects, recorder)))
            # 経過のミリ秒（elapsedMs）が毎回変わらないよう、sql.py が見る時計だけを止める（0.0 になる）。
            stack.enter_context(patch.object(sql, "time", SimpleNamespace(perf_counter=lambda: 100.0)))
            dev = str(case.get("dev_user_id", document["dev_user_id"]))
            stack.enter_context(patch.dict(os.environ, {"DEV_USER_ID": dev}))
            stack.enter_context(harness.frozen_signer_clock(int(document["now"])))
            for step in case["steps"]:
                steps.append(run_step(app, case, step, document, recorder, audit))
    finally:
        logging.getLogger(LOGGER).removeHandler(audit)
    return {"name": case["name"], "steps": steps}


def run_step(
    app: Any,
    case: dict[str, Any],
    step: dict[str, Any],
    document: dict[str, Any],
    recorder: Recorder,
    audit: AuditLog,
) -> dict[str, Any]:
    """1 つの要求（repeat があればその回数送り、最後の答えを控える）。"""
    cookie = None
    if "session" in step:
        session = document["sessions"][step["session"]]
        cookie = harness.session_cookie(session, document["secret"], signed_at=int(document["now"]))
    statuses = []
    response = None
    for _ in range(int(step.get("repeat", 1))):
        recorder.calls.clear()
        audit.messages.clear()
        response = send(app, step, cookie)
        statuses.append(response.status_code)
    exhausted = [call["fn"] for call in recorder.calls if call.get("exhausted")]
    if exhausted:
        raise SystemExit(f"{case['name']}: 偽物の答えが足りない: {', '.join(exhausted)}")
    expected = step.get("expect_status")
    if expected is not None and response.status_code != expected:
        shown = response.text[:300]
        raise SystemExit(f"{case['name']}: 状態が {response.status_code}（確かめでは {expected}）: {shown}")
    return {
        "request": record_request(response),
        "statuses": statuses,
        "response": harness.record_response(response),
        "calls": list(recorder.calls),
        "running": recorder.running(),
        "log": list(audit.messages),
    }


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る。"""
    harness.prepare_environment(document["secret"], {"DEV_USER_ID": str(document["dev_user_id"])})
    import webapp_admin.api.sql as sql
    from webapp_admin.app import app

    names = [case["name"] for case in document["cases"]]
    duplicated = sorted({name for name in names if names.count(name) > 1})
    if duplicated:
        raise SystemExit(f"例の名前が重なっている: {', '.join(duplicated)}")
    cases = [run_case(app, sql, case, document) for case in document["cases"]]
    return {**harness.header(document, GENERATED_BY), "sessions": document["sessions"], "cases": cases}


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    document = json.loads(source.read_text(encoding="utf-8"))
    harness.write_json(target, build(document))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
