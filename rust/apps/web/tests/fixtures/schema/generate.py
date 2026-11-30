"""相場の DB（metal_prices）の表の形の基準（expected.json）を、本物の Alembic と空の Postgres から作る。

R2-schema。Python を破棄するので、表を作る役を Rust の Web（rust/apps/web/src/schema.rs の ensure）へ
移した。Rust が空の DB に作る表が、本物の webapp.db.init_db（advisory lock で直列にして
alembic upgrade head。0001〜0005）が作る表と同じこと（列の並び・型・長さ・桁・NULL・既定値・
主キーと一意の制約の名前・索引・SERIAL のシーケンスの持ち方まで）を、
rust/apps/web/tests/schema_golden.rs が比べる。

手順:

1. 本物の webapp.db.init_db で表を作る（本番の Python の Web の起動と同じ）
2. 例の文書（cases.json）の queries（表・列・索引・制約・シーケンス）を流し、答えを書く。
   どの query も、どの列も ::text にしてあり、1 列目が表の名前。Rust のテストは expected.json の
   queries を、Rust の口で作った表に同じまま流して比べる
3. excluded の表（0002 が相場の DB にも作る user_state_current・user_state_event。Rust は作らない。
   理由は例の文書）の行は、どの query の答えからも落とす。落とす前の表の名前の一覧は
   alembic_tables に書く（Rust のテストは、版の印・作る表・作らない表がこれと同じことを確かめる。
   移行が足されたら、そこで分かる）
4. version_query で alembic_version の中身を書く

作り直すとき（本番と同じ依存 requirements.txt と、空の Postgres。CI の「基準」が
tools/fixtures/regen.py から回す。regen.py が USER_STATE_POSTGRES_DSN に新しいデータベースを
入れる。ここでは、それを POSTGRES_DSN として Web に渡す）:

    USER_STATE_POSTGRES_DSN=postgresql+asyncpg://… python rust/apps/web/tests/fixtures/schema/generate.py
"""

import asyncio
import json
import os
import sys
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import web_harness as harness  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/web/tests/fixtures/schema/generate.py"
# 例の文書の queries に書く文の名前（どれも 1 列目が表の名前。Rust のテストは同じ名前で読む）。
QUERY_KINDS = ("tables", "columns", "indexes", "constraints", "sequences")


def database_url() -> str:
    """基準を作る Postgres の接続先（regen.py が USER_STATE_POSTGRES_DSN に空のデータベースを入れる）。"""
    url = os.environ.get("USER_STATE_POSTGRES_DSN")
    if not url:
        raise SystemExit("USER_STATE_POSTGRES_DSN が無い（空の Postgres が要る。tools/fixtures/regen.py が入れる）")
    return url


def check_document(document: dict[str, Any]) -> None:
    """例の文書の形を確かめる（queries は 5 つの SELECT・excluded は表の名前と外す理由・version_query）。"""
    queries = document.get("queries")
    if not isinstance(queries, dict) or sorted(queries) != sorted(QUERY_KINDS):
        raise SystemExit(f"queries には {', '.join(QUERY_KINDS)} の 5 つを書く")
    for name, sql in queries.items():
        if not isinstance(sql, str) or not sql.startswith("SELECT "):
            raise SystemExit(f"queries の {name} は SELECT の文にする")
    excluded = document.get("excluded")
    if not isinstance(excluded, dict) or not all(isinstance(reason, str) and reason for reason in excluded.values()):
        raise SystemExit("excluded は、表の名前 → 外す理由（空でない文）")
    if not isinstance(document.get("version_query"), str):
        raise SystemExit("version_query（alembic_version を読む文）が無い")


def drop_excluded(rows: list[list[Any]], excluded: dict[str, Any]) -> list[list[Any]]:
    """1 列目（表の名前）が外す表である行を落とす（残す行の並びは変えない）。"""
    return [row for row in rows if row[0] not in excluded]


def table_names(rows: list[list[Any]]) -> list[str]:
    """tables の答えから、表の名前を取り出して並べ替える。"""
    return sorted(str(row[0]) for row in rows)


async def read_rows(conn: Any, sql: str) -> list[list[Any]]:
    """文を流し、行をリストで返す（どの列も文字か None）。"""
    return [list(row) for row in (await conn.exec_driver_sql(sql)).all()]


async def _read(engine: Any, document: dict[str, Any]) -> dict[str, Any]:
    """表の形と版を読み、外す表の行を落とす。"""
    async with engine.connect() as conn:
        found = {name: await read_rows(conn, sql) for name, sql in document["queries"].items()}
        versions = await read_rows(conn, document["version_query"])
    shape = {name: drop_excluded(rows, document["excluded"]) for name, rows in found.items()}
    return {"alembic_tables": table_names(found["tables"]), "shape": shape, "alembic_version": versions}


async def _run(document: dict[str, Any]) -> dict[str, Any]:
    """本物の init_db で表を作り、形を読む。"""
    from webapp import db

    await db.init_db()
    try:
        return await _read(db.engine, document)
    finally:
        await db.close_db()


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書から基準の中身を作る（webapp.db は import のときに POSTGRES_DSN を読むので、先に入れる）。"""
    url = database_url()
    check_document(document)
    os.environ["POSTGRES_DSN"] = url
    if str(harness.ROOT) not in sys.path:
        sys.path.insert(0, str(harness.ROOT))
    return {
        "generated_by": GENERATED_BY,
        "excluded": sorted(document["excluded"]),
        "queries": document["queries"],
        "version_query": document["version_query"],
        **asyncio.run(_run(document)),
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
