"""値段の置き場の読み書きの基準（expected.json）を、本物の Python と空の Postgres から作る（W3-3・W3-5）。

対象は webapp/snapshot_service.py の load_latest_rows・load_history・load_earliest_snapshot_date
（/api/prices/history・/api/prices/calculate が呼ぶ 3 つ。W3-3）と、store_snapshot（日次の取り込み）・
webapp/repair_service.py の repair_metalprice_integrity（30 分ごとの修復。W3-5）。Rust の
rust/apps/web/src/store_pg.rs・ingest.rs・repair.rs を、tests/store_pg_golden.rs が同じ行・同じ引数で
突き合わせる。

手順:

1. 本物の webapp.db.init_db で表を作る（Alembic の移行を head まで流す。本番の Web の起動と同じ）
2. 表の形（information_schema.columns）と alembic_version の版を書く。Rust のテストは、自分で作った表の形を
   これと比べ（Alembic の表と同じ形で確かめていることの確かめ）、Rust の Web が確かめる版をこれと比べる
3. steps を順に回す（cases.json）:
   insert  行を入れる（INSERT_SQL。日付と値段は文字を Postgres に読ませる。Rust のテストも同じ文で入れる）
   sql     その文を流す（行を消して、最新の行が変わるのを見る）
   fn      本物の関数を呼んで答えを書く。load_latest_rows は金属の鍵の順に並べ、値段は str(Decimal)。
           load_history はそのまま（値段は float）。load_earliest_snapshot_date は isoformat か null。
           store_snapshot は書いた行（値段は str(Decimal)）か例外。repair_metalprice_integrity は数（stats）か
           例外。この 2 つは、偽物に届いた呼び出し（calls）と、呼んだあとの表（table。id の順）も書く

store_snapshot・repair_metalprice_integrity の偽物（W3-5）:

- 値段の API（snapshot_service が import した fetch_metal_prices_per_gram）は、
  step の prices（コード → 小数）を返すか、prices_raise の例外を投げる
- 保存済みの予測（repair_service が import した load_stored_weekly_forecast）は、
  step の stored_forecast を返す。作り直し（refresh_weekly_forecast_cache）は、
  何もしないか、refresh_raise の例外を投げる
- 時計（今日の JST とクールダウンの時刻）は step の now に止める
- クールダウンの「前に取り直しを試みた時刻」は、文書の始めに空にして、step をまたいで
  持ち越す（プロセスの中の変数のまま）。クールダウンは 6 時間（環境変数で決める）

同じ日の中の行の並びは Python では決まっていない（ORDER BY は日付だけ）。答えの形に効くのは、表にだけある金属が
同じ日に初めて 2 つ以上出てくるときだけなので、例ではそうならない行にしてある。

作り直すとき（本番と同じ依存 requirements.txt と、空の Postgres。CI の「基準」が tools/fixtures/regen.py から回す。
regen.py が USER_STATE_POSTGRES_DSN に新しいデータベースを入れる。ここでは、それを POSTGRES_DSN として Web に渡す）:

    USER_STATE_POSTGRES_DSN=postgresql+asyncpg://… python rust/apps/web/tests/fixtures/store_pg/generate.py
"""

import asyncio
import builtins
import json
import os
import sys
from contextlib import ExitStack
from datetime import date, datetime
from pathlib import Path
from typing import Any
from unittest.mock import patch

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
# 書いたあとの表（Rust のテストも同じ文で読む）。
TABLE_SQL = (
    "SELECT id, metal_key, metal_code, to_char(snapshot_date, 'YYYY-MM-DD'), price_per_gram::text, "
    "delta_from_previous::text FROM metal_price_daily ORDER BY id"
)
# fn の step で呼べる関数。
FUNCTIONS = (
    "load_latest_rows",
    "load_history",
    "load_earliest_snapshot_date",
    "store_snapshot",
    "repair_metalprice_integrity",
)
# 書く関数（偽物の呼び出しと、呼んだあとの表も書く）。
WRITERS = ("store_snapshot", "repair_metalprice_integrity")
# 基準を作るときに決める環境変数（repair_service が import のときに読む）。
FIXED_ENV = {"METAL_REPAIR_RETRY_COOLDOWN_HOURS": "6"}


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
        if step.get("fn") == "repair_metalprice_integrity" and "now" not in step:
            raise SystemExit(f"{step['name']}: 修復には now（止める時計）が要る")


def call_arguments(step: dict[str, Any]) -> tuple[list[Any], dict[str, Any]]:
    """fn の step の、セッションのあとの位置引数と名前つき引数。"""
    if step["fn"] == "load_history":
        return [int(step["days"])], {"end_date": date.fromisoformat(step["end_date"])}
    if step["fn"] == "store_snapshot":
        return [date.fromisoformat(step["snapshot_date"])], {"skip_if_exists": bool(step["skip_if_exists"])}
    if step["fn"] == "repair_metalprice_integrity":
        return [], {"force_forecast_refresh": bool(step.get("force_forecast_refresh", False))}
    return [], {}


def raise_for(spec: dict[str, Any]) -> Exception:
    """{"$raise": "RuntimeError", "message": "…"} から、投げる例外を作る（組み込みの例外だけ）。"""
    kind = getattr(builtins, str(spec["$raise"]), None)
    if not (isinstance(kind, type) and issubclass(kind, Exception)):
        raise SystemExit(f"$raise に書けるのは組み込みの例外だけ: {spec['$raise']}")
    return kind(str(spec.get("message", "")))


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


def encode_records(records: list[Any]) -> list[dict[str, Any]]:
    """store_snapshot が返した行を、返した順のまま JSON にする（値段は str(Decimal)）。"""
    encoded = []
    for row in records:
        delta = row.delta_from_previous
        encoded.append(
            {
                "metal_key": row.metal_key,
                "snapshot_date": row.snapshot_date.isoformat(),
                "price_per_gram": str(row.price_per_gram),
                "delta_from_previous": None if delta is None else str(delta),
            }
        )
    return encoded


def encode_result(name: str, result: Any) -> Any:
    """関数の答えを、Rust のテストと同じ形の JSON にする（モジュールの説明の 3.）。"""
    if name == "load_latest_rows":
        return encode_latest(result)
    if name == "load_earliest_snapshot_date":
        return None if result is None else result.isoformat()
    if name == "store_snapshot":
        return encode_records(result)
    return result


def encode_error(error: Exception) -> dict[str, Any]:
    """例外を、Rust のテストと同じ形の JSON にする（型の名前と文）。"""
    return {"error": {"type": type(error).__name__, "message": str(error)}}


def fakes(step: dict[str, Any], calls: list[dict[str, Any]]) -> list[Any]:
    """書く関数の step の偽物（値段の API・保存済みの予測・作り直し）と、時計を止める patch。"""

    async def fetch(codes: Any) -> dict[str, float]:
        """値段の API の偽物（step の prices を返すか、prices_raise を投げる）。"""
        calls.append({"fn": "fetch_metal_prices_per_gram", "codes": list(codes)})
        if "prices_raise" in step:
            raise raise_for(step["prices_raise"])
        return {str(code): float(value) for code, value in (step.get("prices") or {}).items()}

    async def load_stored(_session: Any, *, days: int = 7) -> Any:
        """保存済みの予測の偽物（step の stored_forecast）。"""
        calls.append({"fn": "load_stored_weekly_forecast", "days": days})
        return step.get("stored_forecast")

    async def refresh(_session: Any, *, horizon_days: int = 7) -> None:
        """作り直しの偽物（何もしないか、refresh_raise を投げる）。"""
        calls.append({"fn": "refresh_weekly_forecast_cache", "horizon_days": horizon_days})
        if "refresh_raise" in step:
            raise raise_for(step["refresh_raise"])

    patchers = [
        patch("webapp.snapshot_service.fetch_metal_prices_per_gram", fetch),
        patch("webapp.repair_service.load_stored_weekly_forecast", load_stored),
        patch("webapp.repair_service.refresh_weekly_forecast_cache", refresh),
    ]
    if "now" in step:
        modules = ("webapp.snapshot_service", "webapp.repair_service")
        patchers.append(harness.frozen_clock(datetime.fromisoformat(step["now"]), modules))
    return patchers


async def _read_table(engine: Any) -> tuple[list[list[Any]], list[str]]:
    """表の形と alembic_version の版を読む。"""
    from sqlalchemy import text

    async with engine.connect() as conn:
        columns = [list(row) for row in (await conn.execute(text(COLUMNS_SQL))).all()]
        versions = [row[0] for row in (await conn.execute(text(ALEMBIC_SQL))).all()]
    return columns, versions


async def _read_rows(engine: Any) -> list[list[Any]]:
    """表の行を id の順に読む（書く関数のあと）。"""
    from sqlalchemy import text

    async with engine.connect() as conn:
        return [list(row) for row in (await conn.execute(text(TABLE_SQL))).all()]


async def _call_writer(db: Any, step: dict[str, Any], function: Any, calls: list[dict[str, Any]]) -> Any:
    """書く関数を偽物つきで呼ぶ（例外は答えとして書く。セッションは閉じるときに rollback する）。"""
    args, kwargs = call_arguments(step)
    with ExitStack() as stack:
        for patcher in fakes(step, calls):
            stack.enter_context(patcher)
        async with db.SessionLocal() as session:
            try:
                result = await function(session, *args, **kwargs)
            except Exception as error:
                return encode_error(error)
    return encode_result(step["fn"], result)


async def _run_step(db: Any, modules: dict[str, Any], step: dict[str, Any]) -> dict[str, Any]:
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
    if name in WRITERS:
        calls: list[dict[str, Any]] = []
        owner = modules["repair"] if name == "repair_metalprice_integrity" else modules["snapshot"]
        result = await _call_writer(db, step, getattr(owner, name), calls)
        table = await _read_rows(db.engine)
        return {"name": step["name"], "fn": name, "result": result, "calls": calls, "table": table}
    args, kwargs = call_arguments(step)
    async with db.SessionLocal() as session:
        result = await getattr(modules["snapshot"], name)(session, *args, **kwargs)
    return {"name": step["name"], "fn": name, "result": encode_result(name, result)}


async def _run(document: dict[str, Any]) -> dict[str, Any]:
    """表を作り、形と版を読み、steps を順に回す。"""
    from webapp import db
    from webapp import repair_service as repair
    from webapp import snapshot_service as snapshot

    repair._last_missing_data_repair_attempt = None
    await db.init_db()
    columns, versions = await _read_table(db.engine)
    modules = {"snapshot": snapshot, "repair": repair}
    steps = [await _run_step(db, modules, step) for step in document["steps"]]
    await db.close_db()
    return {"alembic_version": versions, "columns": columns, "steps": steps}


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る（webapp.db は import のときに POSTGRES_DSN を読むので、先に入れる）。"""
    url = database_url()
    check_steps(document["steps"])
    os.environ["POSTGRES_DSN"] = url
    os.environ.update(FIXED_ENV)
    if str(harness.ROOT) not in sys.path:
        sys.path.insert(0, str(harness.ROOT))
    return {"generated_by": GENERATED_BY, "env": dict(FIXED_ENV), **asyncio.run(_run(document))}


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    document = json.loads(source.read_text(encoding="utf-8"))
    harness.write_json(target, build(document))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
