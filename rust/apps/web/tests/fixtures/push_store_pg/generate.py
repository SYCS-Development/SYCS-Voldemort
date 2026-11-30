"""購読の表（push_subscription）の読み書きの基準（expected.json）を、本物の Python と空の Postgres から作る（W3-7）。

対象は webapp/app.py の push_subscribe・push_unsubscribe が表に触るところ（SQLAlchemy の SELECT と count・INSERT・
変わった列だけの UPDATE と onupdate の updated_at・列より長い値の誤り〔IntegrityError でないので 500〕・DELETE の
rowcount）。Rust の src/push/store_pg.rs を、tests/push_store_pg_golden.rs が同じ順・同じ値で突き合わせる。

手順:

1. 本物の webapp.db.init_db で表を作る（Alembic の移行を head まで流す。本番の Web の起動と同じ）
2. 表の形（information_schema.columns）を書く。Rust のテストは、自分で作った表の形をこれと比べる
3. steps を順に回す（cases.json）:
   subscribe    本物の push_subscribe を、検証したモデル（PushSubscribeRequest）・User-Agent（user_agent。null なら
                見出しなし）・本物のセッションで呼ぶ。有効かは真、送り先の確かめ（名前を引く）は何もしない偽物にする
                （送り先の確かめは基準 push_api が見る）
   unsubscribe  本物の push_unsubscribe
   sql          その文を流す（行をまとめて入れる・消す）
   答え（200 の JSON・HTTPException の状態と文・ほかの例外の型）と、そのあとの表（TABLE_SQL。bulk の行は数だけ）を書く

値の {"$repeat": [[文字, 回数], …]} は、つないだ文字にする（列の長さの境目を例に書くため）。

作り直すとき（本番と同じ依存 requirements.txt と、空の Postgres。CI の「基準」が tools/fixtures/regen.py から回す。
regen.py が USER_STATE_POSTGRES_DSN に新しいデータベースを入れる。ここでは、それを POSTGRES_DSN として Web に渡す）:

    USER_STATE_POSTGRES_DSN=postgresql+asyncpg://… python rust/apps/web/tests/fixtures/push_store_pg/generate.py
"""

import asyncio
import json
import os
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import web_harness as harness  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/web/tests/fixtures/push_store_pg/generate.py"
# webapp/app.py が import のときに読む設定（購読の数の上限は下限の 100 にして、境目を行 100 本で確かめる）。
ENV = {"PUSH_MAX_SUBSCRIPTIONS": "100"}
# 表の形（Rust のテストも同じ文で、自分の作った表を読む）。
COLUMNS_SQL = (
    "SELECT column_name::text, data_type::text, character_maximum_length::int, numeric_precision::int, "
    "numeric_scale::int, is_nullable::text FROM information_schema.columns "
    "WHERE table_schema = current_schema() AND table_name = 'push_subscription' ORDER BY ordinal_position"
)
# 表の中身（bulk の行は数だけ。updated は updated_at が created_at と違うか〔書き換えた行〕）。Rust のテストも同じ文。
TABLE_SQL = (
    "SELECT id::int8, endpoint::text, p256dh_key::text, auth_key::text, user_agent::text, "
    "(updated_at <> created_at) AS updated FROM push_subscription "
    "WHERE endpoint NOT LIKE 'https://bulk.example/%' ORDER BY id"
)
COUNT_SQL = "SELECT count(*)::int8 FROM push_subscription"
# step の種類。
KINDS = ("subscribe", "unsubscribe", "sql")


def database_url() -> str:
    """基準を作る Postgres の接続先（regen.py が USER_STATE_POSTGRES_DSN に空のデータベースを入れる）。"""
    url = os.environ.get("USER_STATE_POSTGRES_DSN")
    if not url:
        raise SystemExit("USER_STATE_POSTGRES_DSN が無い（空の Postgres が要る。tools/fixtures/regen.py が入れる）")
    return url


def expand(value: Any) -> Any:
    """{"$repeat": [[文字, 回数], …]} を、つないだ文字にする（ほかはそのまま。入れ子もたどる）。"""
    if isinstance(value, list):
        return [expand(item) for item in value]
    if isinstance(value, dict):
        if set(value) == {"$repeat"}:
            return "".join(str(text) * int(count) for text, count in value["$repeat"])
        return {key: expand(item) for key, item in value.items()}
    return value


def check_steps(steps: list[dict[str, Any]]) -> None:
    """step の名前が重ならず、どれも subscribe・unsubscribe・sql のちょうど 1 つを持つこと。"""
    names = [step["name"] for step in steps]
    duplicated = sorted({name for name in names if names.count(name) > 1})
    if duplicated:
        raise SystemExit(f"step の名前が重なっている: {', '.join(duplicated)}")
    for step in steps:
        kinds = [kind for kind in KINDS if kind in step]
        if len(kinds) != 1:
            raise SystemExit(f"{step['name']}: subscribe・unsubscribe・sql のどれか 1 つを書く（{kinds}）")


async def no_endpoint_check(url: str, *, allow_http: bool = True) -> None:
    """送り先の確かめの代わり（何もしない。名前を引かない）。"""
    return None


async def read_table(engine: Any) -> dict[str, Any]:
    """表の中身と行の数。"""
    from sqlalchemy import text

    async with engine.connect() as conn:
        rows = [list(row) for row in (await conn.execute(text(TABLE_SQL))).all()]
        count = (await conn.execute(text(COUNT_SQL))).scalar_one()
    return {"table": rows, "count": count}


async def call_endpoint(web: Any, db: Any, step: dict[str, Any]) -> dict[str, Any]:
    """subscribe・unsubscribe の step を、本物の関数と本物のセッションで回し、答えを返す。"""
    from fastapi import HTTPException

    async with db.SessionLocal() as session:
        try:
            if "subscribe" in step:
                payload = web.PushSubscribeRequest.model_validate(step["subscribe"])
                agent = step.get("user_agent")
                request = SimpleNamespace(headers={} if agent is None else {"user-agent": agent})
                answer = await web.push_subscribe(payload, request, session)
            else:
                payload = web.PushUnsubscribeRequest.model_validate(step["unsubscribe"])
                answer = await web.push_unsubscribe(payload, session)
            return {"status": 200, "json": answer}
        except HTTPException as error:
            return {"status": error.status_code, "detail": error.detail}
        except Exception as error:
            return {"status": 500, "raises": type(error).__name__}


async def run_step(web: Any, db: Any, step: dict[str, Any]) -> dict[str, Any]:
    """step を 1 つ回し、基準に書くもの（開いた入力・答え・そのあとの表）を返す。"""
    from sqlalchemy import text

    recorded: dict[str, Any] = {"name": step["name"]}
    for key in ("subscribe", "unsubscribe", "user_agent", "sql"):
        if key in step:
            recorded[key] = step[key]
    if "sql" in step:
        async with db.engine.begin() as conn:
            await conn.execute(text(step["sql"]))
    else:
        recorded["result"] = await call_endpoint(web, db, step)
    return {**recorded, **(await read_table(db.engine))}


async def run(document: dict[str, Any]) -> dict[str, Any]:
    """表を作り、形を読み、steps を順に回す。"""
    from sqlalchemy import text
    from webapp import app as web
    from webapp import db

    await db.init_db()
    async with db.engine.connect() as conn:
        columns = [list(row) for row in (await conn.execute(text(COLUMNS_SQL))).all()]
    steps = [expand(step) for step in document["steps"]]
    results = []
    with (
        patch.object(web, "validate_public_http_url_async", no_endpoint_check),
        patch.object(web, "is_push_enabled", lambda: True),
    ):
        for step in steps:
            results.append(await run_step(web, db, step))
    await db.close_db()
    return {"columns": columns, "steps": results}


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る（webapp は import のときに環境変数を読むので、先に入れる）。"""
    url = database_url()
    check_steps(document["steps"])
    env = harness.prepare_environment(ENV)
    os.environ["POSTGRES_DSN"] = url
    return {"generated_by": GENERATED_BY, "env": dict(sorted(env.items())), **asyncio.run(run(document))}


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    document = json.loads(source.read_text(encoding="utf-8"))
    harness.write_json(target, build(document))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
