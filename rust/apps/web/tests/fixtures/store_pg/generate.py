"""値段の置き場の読み方の基準（expected.json）を、本物の Python と空の Postgres から作る（W3-3）。

対象は webapp/snapshot_service.py の load_latest_rows・load_history・load_earliest_snapshot_date
（/api/prices/history・/api/prices/calculate が呼ぶ 3 つ）。Rust の rust/apps/web/src/store_pg.rs を、
tests/store_pg_golden.rs が同じ行・同じ引数で突き合わせる。

手順:

1. 本物の webapp.db.init_db で表を作る（Alembic の移行を head まで流す。本番の Web の起動と同じ）
2. 表の形（information_schema.columns）と alembic_version の版を書く。Rust のテストは、自分で作った表の形を
   これと比べ（Alembic の表と同じ形で確かめていることの確かめ）、Rust の Web が確かめる版をこれと比べる
3. steps を順に回す（cases.json）:
   insert  行を入れる（INSERT_SQL。日付と値段は文字を Postgres に読ませる。Rust のテストも同じ文で入れる）
   sql     その文を流す（行を消して、最新の行が変わるのを見る）
   fn      本物の関数を呼んで答えを書く。load_latest_rows は金属の鍵の順に並べ、値段は str(Decimal)。
           load_history はそのまま（値段は float）。load_earliest_snapshot_date は isoformat か null

同じ日の中の行の並びは Python では決まっていない（ORDER BY は日付だけ）。答えの形に効くのは、表にだけある金属が
同じ日に初めて 2 つ以上出てくるときだけなので、例ではそうならない行にしてある。

W3-5（取り込み・修復）は、この基準に store_snapshot・repair_metalprice_integrity の step を足す。

作り直すとき（本番と同じ依存 requirements.txt と、空の Postgres。CI の「基準」が tools/fixtures/regen.py から回す。
regen.py が USER_STATE_POSTGRES_DSN に新しいデータベースを入れる。ここでは、それを POSTGRES_DSN として Web に渡す）:

    USER_STATE_POSTGRES_DSN=postgresql+asyncpg://… python rust/apps/web/tests/fixtures/store_pg/generate.py
"""

import asyncio
import json
import os
import sys
from datetime import date
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import web_harness as harness  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/web/tests/fixtures/store_pg/generate.py"
# insert の step の行が持つ列（全部を書く）。
ROW_COLUMNS = ("metal_key", "metal_code", "snapshot_date", "price_per_gram", "delta_from_previous")
# 行を入れる文（SQLAlchemy の text() の :名前 の書き方。日付と値段は文字を Postgres に読ませる）。
INSERT_SQL = (
    "INSERT INTO metal_price_daily (metal_key, metal_code, snapshot_date, price_per_gram, delta_from_previous) "
    "VALUES (:metal_key, :metal_code, (:snapshot_date)::text::date, (:price_per_gram)::text::numeric, "
    "(:delta_from_previous)::text::numeric)"
)
# 表の形（Rust のテストも同じ文で、自分の作った表を読む）。
COLUMNS_SQL = (
    "SELECT column_name::text, data_type::text, character_maximum_length::int, numeric_precision::int, "
    "numeric_scale::int, is_nullable::text FROM information_schema.columns "
    "WHERE table_schema = current_schema() AND table_name = 'metal_price_daily' ORDER BY ordinal_position"
)
# 表の版（Rust の Web の db::check_schema と同じ読み方）。
ALEMBIC_SQL = "SELECT version_num::text FROM alembic_version ORDER BY version_num"
# fn の step で呼べる関数。
FUNCTIONS = ("load_latest_rows", "load_history", "load_earliest_snapshot_date")


def database_url() -> str:
    """基準を作る Postgres の接続先（regen.py が USER_STATE_POSTGRES_DSN に空のデータベースを入れる）。"""
    url = os.environ.get("USER_STATE_POSTGRES_DSN")
    if not url:
        raise SystemExit("USER_STATE_POSTGRES_DSN が無い（空の Postgres が要る。tools/fixtures/regen.py が入れる）")
    return url


def row_parameters(row: dict[str, Any]) -> dict[str, Any]:
    """insert の step の 1 行を、INSERT_SQL の引数にする（足りない列・知らない列があれば止める）。"""
    missing = [column for column in ROW_COLUMNS if column not in row]
    unknown = [column for column in row if column not in ROW_COLUMNS]
    if missing or unknown:
        raise SystemExit(f"行 {row}: 足りない列 {missing}・知らない列 {unknown}")
    return {column: row[column] for column in ROW_COLUMNS}


def check_steps(steps: list[dict[str, Any]]) -> None:
    """step の名前が重ならず、どれも insert・sql・fn のちょうど 1 つを持つこと（Rust のテストは同じ順に回す）。"""
    names = [step["name"] for step in steps]
    duplicated = sorted({name for name in names if names.count(name) > 1})
    if duplicated:
        raise SystemExit(f"step の名前が重なっている: {', '.join(duplicated)}")
    for step in steps:
        kinds = [kind for kind in ("insert", "sql", "fn") if kind in step]
        if len(kinds) != 1:
            raise SystemExit(f"{step['name']}: insert・sql・fn のどれか 1 つを書く（{kinds}）")
        if "fn" in step and step["fn"] not in FUNCTIONS:
            raise SystemExit(f"{step['name']}: 知らない fn {step['fn']}")


def call_arguments(step: dict[str, Any]) -> tuple[list[Any], dict[str, Any]]:
    """fn の step の、セッションのあとの位置引数と名前つき引数（引数を持つのは load_history だけ）。"""
    if step["fn"] == "load_history":
        return [int(step["days"])], {"end_date": date.fromisoformat(step["end_date"])}
    return [], {}


def encode_latest(rows: dict[str, Any]) -> dict[str, Any]:
    """load_latest_rows の答え（金属の鍵 → 行）を、鍵の順に並べた JSON にする（値段は str(Decimal)）。"""
    encoded: dict[str, Any] = {}
    for key in sorted(rows):
        row = rows[key]
        delta = row.delta_from_previous
        encoded[key] = {
            "snapshot_date": row.snapshot_date.isoformat(),
            "price_per_gram": str(row.price_per_gram),
            "delta_from_previous": None if delta is None else str(delta),
        }
    return encoded


def encode_result(name: str, result: Any) -> Any:
    """関数の答えを、Rust のテストと同じ形の JSON にする（モジュールの説明の 3.）。"""
    if name == "load_latest_rows":
        return encode_latest(result)
    if name == "load_earliest_snapshot_date":
        return None if result is None else result.isoformat()
    return result


async def _read_table(engine: Any) -> tuple[list[list[Any]], list[str]]:
    """表の形と alembic_version の版を読む。"""
    from sqlalchemy import text

    async with engine.connect() as conn:
        columns = [list(row) for row in (await conn.execute(text(COLUMNS_SQL))).all()]
        versions = [row[0] for row in (await conn.execute(text(ALEMBIC_SQL))).all()]
    return columns, versions


async def _run_step(db: Any, snapshot: Any, step: dict[str, Any]) -> dict[str, Any]:
    """step を 1 つ回し、基準に書くものを返す。"""
    from sqlalchemy import text

    if "insert" in step:
        async with db.engine.begin() as conn:
            for row in step["insert"]:
                await conn.execute(text(INSERT_SQL), row_parameters(row))
        return {"name": step["name"], "insert": len(step["insert"])}
    if "sql" in step:
        async with db.engine.begin() as conn:
            await conn.execute(text(step["sql"]))
        return {"name": step["name"], "sql": step["sql"]}
    name = step["fn"]
    args, kwargs = call_arguments(step)
    async with db.SessionLocal() as session:
        result = await getattr(snapshot, name)(session, *args, **kwargs)
    return {"name": step["name"], "fn": name, "result": encode_result(name, result)}


async def _run(document: dict[str, Any]) -> dict[str, Any]:
    """表を作り、形と版を読み、steps を順に回す。"""
    from webapp import db
    from webapp import snapshot_service as snapshot

    await db.init_db()
    columns, versions = await _read_table(db.engine)
    steps = [await _run_step(db, snapshot, step) for step in document["steps"]]
    await db.close_db()
    return {"alembic_version": versions, "columns": columns, "steps": steps}


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る（webapp.db は import のときに POSTGRES_DSN を読むので、先に入れる）。"""
    url = database_url()
    check_steps(document["steps"])
    os.environ["POSTGRES_DSN"] = url
    if str(harness.ROOT) not in sys.path:
        sys.path.insert(0, str(harness.ROOT))
    return {"generated_by": GENERATED_BY, **asyncio.run(_run(document))}


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    document = json.loads(source.read_text(encoding="utf-8"))
    harness.write_json(target, build(document))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
