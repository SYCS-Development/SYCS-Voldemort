"""SQL エディタを本物の Postgres に当てる基準（expected.json）を、本物の Python（api/sql.py）と asyncpg から作る。

Rust の rust/apps/admin/src/sql/（types.rs・wire.rs・pg.rs・mod.rs）を、tests/sql_cells_golden.rs が、本物の Postgres
（CI の Postgres 16）に当てて突き合わせる。この基準だけが、Rust が自前で書いた Postgres の手順（wire.rs）と、型ごとの
読み方（types.rs）を、本物の Postgres と本物の asyncpg の答えに照らして確かめる。書くもの（cases.json の節ごと）:

    pg_types   pg_catalog.pg_type の oid と typname（oid が pg_type_oid_below より小さいもの）。Rust の型の表を確かめる
    cells      sql を、読み取り専用のトランザクションの中で本物の sql._run_one に流した答え（列の名前と型の名前・
               行・truncated・status）。数や日時などの 1 セルの JSON が、型の OID ごとの読み方で Python と同じになるか。
               limit（既定 500）。python_only のある例は、Python が asyncpg 独自の値（Record・Range など）を
               作るので、Rust は同じ形にならない。答えは書くが、Rust は列だけ比べる
    live       本物の管理画面（webapp_admin.app の app。セッション・確かめ・CSRF・回数の制限ごと）に、接続先をこの
               Postgres に向けて要求を送った答え。読み取り専用で書き込みが通らないこと・書き込みで確定すること・
               文が失敗したら巻き戻ること・打ち切り（statement_timeout と手元の時間切れ）・止める（別の接続から
               pg_cancel_backend）・トランザクションの外の VACUUM・木と定義文の問い合わせ

live の steps（1 つの要求）:

    method・target・json   要求。target と json の文字の "$server"（接続先の ID）・"$database"（DSN のデータベース）は、
                           実行のときの値に置き換える（target では % で逃がす）。Rust のテストも同じ置き換えをする
    loose                  true なら、答えは「打ち切りの印」だけを比べる（sqlstate・statementIndex・committed・
                           results の数）。サーバー側の statement_timeout と手元の時間切れは、ほぼ同時に来て、文面が
                           変わるため
    pick_table             [スキーマ, 表]。木の答えから、その表の項目だけを取り出す（approxRows・bytes は除く）。
                           ほかの表やスキーマは、実行する場所によって違うため
    within_seconds         Rust のテストだけが見る。答えが、この秒数のうちに返ること。手元の時間切れのあとで
                           Postgres に止める依頼が届いていないと、答えは同じでも、文が終わるまで返らない
                           （`SET LOCAL statement_timeout = 0` で、サーバー側の打ち切りを外した例に付ける）

cancel_scenario（止めるの確かめ）は、query の要求を別のスレッドで送り、pg_stat_activity で、その文（marker を含む）が
走り出したのを見てから cancel を送り、query が終わるのを待ち、again（もう一度止める）を送る。token は 64 文字より
長くしてある（実行する側も止める側も先頭の 64 文字で切るので、同じ印になって止まる）。

答えの `elapsedMs` は除く（実際に測るので、毎回変わる）。ほかは、同じ版の Postgres なら 2 回作ってバイトまで同じ。

作り直すとき（本番と同じ依存 requirements.txt と、空の Postgres。CI の「基準」が tools/fixtures/regen.py から回す。
regen.py が USER_STATE_POSTGRES_DSN に新しいデータベースを入れる）:

    USER_STATE_POSTGRES_DSN=postgresql+asyncpg://… python rust/apps/admin/tests/fixtures/sql_cells/generate.py

**`from __future__ import annotations` を書かないこと**（FastAPI が注釈を引けなくなる。errors/generate.py の説明）。
"""

import asyncio
import importlib.util
import json
import os
import sys
import threading
import time
from contextlib import ExitStack
from pathlib import Path
from typing import Any
from unittest.mock import patch
from urllib.parse import quote, urlsplit

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import admin_harness as harness  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/admin/tests/fixtures/sql_cells/generate.py"
# 走り出した文を見つける問い合わせ（自分の接続は除く。Rust のテストも同じ文を使う）。
ACTIVE_SQL = (
    "SELECT count(*) FROM pg_stat_activity "
    "WHERE state = 'active' AND pid <> pg_backend_pid() AND query LIKE '%' || $1 || '%'"
)
# 文が走り出すのを待つ上限（秒）。
ACTIVE_WAIT_SECONDS = 30


def load_api_tool() -> Any:
    """sql_api/generate.py（偽物の接続で回す道具）を読み込む。要求を送る道具（send・record_request）を借りる。"""
    path = HERE.parent / "sql_api" / "generate.py"
    spec = importlib.util.spec_from_file_location("sql_api_generate", path)
    if spec is None or spec.loader is None:
        raise SystemExit(f"{path} を読み込めない")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def database_url() -> str:
    """基準を作る Postgres の接続先（regen.py が USER_STATE_POSTGRES_DSN に空のデータベースを入れる）。"""
    url = os.environ.get("USER_STATE_POSTGRES_DSN")
    if not url:
        raise SystemExit("USER_STATE_POSTGRES_DSN が無い（空の Postgres が要る。tools/fixtures/regen.py が入れる）")
    return url


async def open_connection(sql: Any, url: str) -> Any:
    """この Postgres への接続（asyncpg）。"""
    import asyncpg

    return await asyncpg.connect(sql._asyncpg_dsn(url), server_settings={"application_name": "sycs-admin-fixture"})


async def read_pg_types(sql: Any, url: str, below: int) -> list[list[Any]]:
    """pg_type の oid と typname（oid の小さい順）。"""
    conn = await open_connection(sql, url)
    try:
        rows = await conn.fetch(
            "SELECT oid::int8 AS oid, typname::text AS name FROM pg_catalog.pg_type WHERE oid::int8 < $1 ORDER BY oid",
            below,
        )
    finally:
        await conn.close()
    return [[row["oid"], row["name"]] for row in rows]


async def read_cells(sql: Any, url: str, cases: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """cells の例を、読み取り専用のトランザクションの中で sql._run_one に流す（1 つの接続を使い回す）。"""
    from webapp_admin.api.jsonsafe import SafeJSONResponse

    conn = await open_connection(sql, url)
    out = []
    try:
        for case in cases:
            transaction = conn.transaction(readonly=True)
            await transaction.start()
            try:
                result = await sql._run_one(conn, case["sql"], int(case.get("limit", 500)), 15.0)
                result.pop("elapsedMs")
                answer: Any = json.loads(SafeJSONResponse(result).body.decode("utf-8"))
            except Exception as exc:
                answer = {"$raise": type(exc).__name__, "message": str(exc)}
            finally:
                await transaction.rollback()
            entry = {"name": case["name"], "result": answer}
            if "python_only" in case:
                entry["python_only"] = case["python_only"]
            out.append(entry)
    finally:
        await conn.close()
    return out


async def run_setup(sql: Any, url: str, statements: list[str]) -> None:
    """live の例の前準備（普通の接続で、自動コミットで 1 文ずつ）。"""
    conn = await open_connection(sql, url)
    try:
        for statement in statements:
            await conn.execute(statement)
    finally:
        await conn.close()


async def wait_active(sql: Any, url: str, marker: str) -> None:
    """marker を含む文が走り出す（state が active になる）のを待つ。"""
    conn = await open_connection(sql, url)
    try:
        deadline = time.monotonic() + ACTIVE_WAIT_SECONDS
        while time.monotonic() < deadline:
            if await conn.fetchval(ACTIVE_SQL, marker):
                return
            await asyncio.sleep(0.05)
    finally:
        await conn.close()
    raise SystemExit(f"{marker} を含む文が走り出さなかった")


def fill(value: Any, server: str, database: str, *, escape: bool) -> Any:
    """要求の文字の "$server"・"$database" を実行のときの値にする（target では % で逃がす。並びと辞書の中も）。"""
    if isinstance(value, str):
        shown_server = quote(server, safe="") if escape else server
        shown_database = quote(database, safe="") if escape else database
        return value.replace("$server", shown_server).replace("$database", shown_database)
    if isinstance(value, list):
        return [fill(item, server, database, escape=escape) for item in value]
    if isinstance(value, dict):
        return {key: fill(item, server, database, escape=escape) for key, item in value.items()}
    return value


def view(body: Any, step: dict[str, Any]) -> Any:
    """答えの本文を、比べる形にする（モジュールの説明。elapsedMs を除く・pick_table・loose）。Rust も同じことをする。"""
    if isinstance(body, dict):
        body = {key: item for key, item in body.items() if key != "elapsedMs"}
        if isinstance(body.get("results"), list):
            body["results"] = [
                {key: item for key, item in result.items() if key != "elapsedMs"} for result in body["results"]
            ]
    if "pick_table" in step:
        schema, table = step["pick_table"]
        found = None
        for entry in body.get("schemas", []):
            for candidate in entry["tables"] if entry["name"] == schema else []:
                if candidate["name"] == table:
                    found = {key: item for key, item in candidate.items() if key not in ("approxRows", "bytes")}
        return found
    if step.get("loose"):
        error = body.get("error") or {}
        return {
            "sqlstate": error.get("sqlstate"),
            "statementIndex": error.get("statementIndex"),
            "committed": body.get("committed"),
            "results": len(body.get("results", [])),
        }
    return body


class Live:
    """live の例を回す（本物の app・接続先の置き換え・要求の送り方）。"""

    def __init__(self, app: Any, sql: Any, api: Any, url: str, document: dict[str, Any]) -> None:
        """app と、要求を送る道具を覚える。"""
        self.app = app
        self.sql = sql
        self.api = api
        self.url = url
        self.document = document
        self.database = urlsplit(url).path.lstrip("/")
        session = document["sessions"]["dev"]
        self.token = session["_csrf_token"]
        self.cookie = harness.session_cookie(session, document["secret"], signed_at=int(document["now"]))
        self.server = ""

    def send(self, step: dict[str, Any]) -> dict[str, Any]:
        """1 つの要求を送り、比べる形（状態と本文）と、送った見出し（Rust が同じ見出しで送る）を返す。"""
        request: dict[str, Any] = {
            "method": step["method"],
            "target": fill(step["target"], self.server, self.database, escape=True),
            "headers": {"x-csrftoken": self.token},
        }
        if "json" in step:
            request["json"] = fill(step["json"], self.server, self.database, escape=False)
        response = self.api.send(self.app, request, self.cookie)
        recorded = harness.record_response(response)
        sent = self.api.record_request(response)
        headers = [pair for pair in sent["headers"] if pair[0] != "content-length"]
        body = recorded["json"] if recorded["json"] is not None else recorded["body"]
        return {"status": response.status_code, "headers": headers, "view": view(body, step)}

    def run_steps(self, case: dict[str, Any]) -> list[dict[str, Any]]:
        """steps を順に送る。"""
        return [self.send(step) for step in case["steps"]]

    def run_cancel(self, scenario: dict[str, Any]) -> dict[str, Any]:
        """止めるの確かめ（モジュールの説明）。"""
        answers: dict[str, Any] = {}

        def run_query() -> None:
            """query の要求を送る（止められるまで答えが返らない）。"""
            answers["query"] = self.send(scenario["query"])

        thread = threading.Thread(target=run_query)
        thread.start()
        asyncio.run(wait_active(self.sql, self.url, scenario["marker"]))
        cancel = self.send(scenario["cancel"])
        thread.join(timeout=60)
        if thread.is_alive() or "query" not in answers:
            raise SystemExit("止めたのに query が終わらなかった")
        return {"query": answers["query"], "cancel": cancel, "again": self.send(scenario["again"])}

    def run(self, case: dict[str, Any]) -> dict[str, Any]:
        """1 つの例（前準備 → 要求）。答えは例の名前つき。"""
        from webapp_admin.extensions import limiter

        asyncio.run(run_setup(self.sql, self.url, case["setup"]))
        limiter.reset()
        self.sql._RUNNING.clear()
        entry: dict[str, Any] = {"name": case["name"]}
        if "cancel_scenario" in case:
            entry["cancel"] = self.run_cancel(case["cancel_scenario"])
        else:
            entry["steps"] = self.run_steps(case)
        return entry


def run_live(app: Any, sql: Any, url: str, document: dict[str, Any]) -> list[dict[str, Any]]:
    """live の例を全部回す（接続先は、この Postgres だけにする）。"""
    api = load_api_tool()
    live = Live(app, sql, api, url, document)
    with ExitStack() as stack:
        stack.enter_context(patch.object(sql, "_sources", return_value=[("live", url)]))
        stack.enter_context(patch.dict(os.environ, {"DEV_USER_ID": str(document["dev_user_id"])}))
        stack.enter_context(harness.frozen_signer_clock(int(document["now"])))
        live.server = next(iter(sql._servers().values()))["id"]
        return [live.run(case) for case in document["live"]]


def check_names(document: dict[str, Any]) -> None:
    """例の名前が重ならないこと（Rust のテストは名前で引く）。"""
    for section in ("cells", "live"):
        names = [case["name"] for case in document[section]]
        duplicated = sorted({name for name in names if names.count(name) > 1})
        if duplicated:
            raise SystemExit(f"{section}: 例の名前が重なっている: {', '.join(duplicated)}")


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る。"""
    url = database_url()
    harness.prepare_environment(document["secret"], {"DEV_USER_ID": str(document["dev_user_id"])})
    import webapp_admin.api.sql as sql
    from webapp_admin.app import app

    check_names(document)
    types = asyncio.run(read_pg_types(sql, url, int(document["pg_type_oid_below"])))
    cells = asyncio.run(read_cells(sql, url, document["cells"]))
    live = run_live(app, sql, url, document)
    return {
        **harness.header(document, GENERATED_BY),
        "sessions": document["sessions"],
        "pg_types": types,
        "cells": cells,
        "live": live,
    }


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    document = json.loads(source.read_text(encoding="utf-8"))
    harness.write_json(target, build(document))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
