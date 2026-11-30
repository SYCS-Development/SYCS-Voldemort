"""予測の保存・読み出し・答え合わせの基準（expected.json）を、本物の Python と空の Postgres から作る。

W3-6（計画 5.6 の 3.）。
対象は webapp/forecast_service.py の store_weekly_forecast・load_stored_weekly_forecast と、
webapp/forecast_accuracy_service.py の record_forecast_snapshot・reconcile_forecast_accuracy・
load_recent_forecast_error。Rust の rust/apps/web/src/forecast/store.rs を、tests/forecast_store_pg_golden.rs が
同じ順・同じ引数で突き合わせる。

手順:

1. 本物の webapp.db.init_db で表を作る（Alembic の移行を head まで流す）
2. 表の形（列と索引。../forecast_harness.py の COLUMNS_SQL・INDEXES_SQL）を書く。Rust のテストは、自分で作った
   表の形をこれと比べる
3. steps を順に回す（cases.json）:
   sql  その文を順に流す（行を入れる・消す。Rust のテストも同じ文を流す）
   fn   本物の関数を呼ぶ。答え（../forecast_harness.py の書き方。例外は型の名前と文）と、呼んだあとの予測の 3 つの表
        （id の順）を書く。payload は例の値（$ref・with・$float が使える）。時計（JST の今日と、生成の時刻が読めない
        ときの今）は step の now（無ければ文書の now）に止める

作り直すとき（本番と同じ依存 requirements.txt と、空の Postgres。CI の「基準」が tools/fixtures/regen.py から回す。
regen.py が USER_STATE_POSTGRES_DSN に新しいデータベースを入れる。ここでは、それを POSTGRES_DSN として Web に渡す）:

    USER_STATE_POSTGRES_DSN=postgresql+asyncpg://… python rust/apps/web/tests/fixtures/forecast_store_pg/generate.py
"""

import asyncio
import json
import os
import sys
from contextlib import ExitStack
from datetime import datetime
from pathlib import Path
from typing import Any
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import forecast_harness as fh  # noqa: E402
import web_harness as harness  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/web/tests/fixtures/forecast_store_pg/generate.py"
# fn の step で呼べる関数。
FUNCTIONS = (
    "store_weekly_forecast",
    "record_forecast_snapshot",
    "reconcile_forecast_accuracy",
    "load_recent_forecast_error",
    "load_stored_weekly_forecast",
)
# 時計を止めるモジュール（生成の時刻の代わりの今と、JST の今日）。
CLOCK_MODULES = ("webapp.forecast_service", "webapp.snapshot_service")


def database_url() -> str:
    """基準を作る Postgres の接続先（regen.py が USER_STATE_POSTGRES_DSN に空のデータベースを入れる）。"""
    url = os.environ.get("USER_STATE_POSTGRES_DSN")
    if not url:
        raise SystemExit("USER_STATE_POSTGRES_DSN が無い（空の Postgres が要る。tools/fixtures/regen.py が入れる）")
    return url


def check_steps(steps: list[dict[str, Any]]) -> None:
    """step の名前が重ならず、どれも sql か fn のちょうど 1 つを持ち、fn は知っている関数であること。"""
    names = [step["name"] for step in steps]
    duplicated = sorted({name for name in names if names.count(name) > 1})
    if duplicated:
        raise SystemExit(f"step の名前が重なっている: {', '.join(duplicated)}")
    for step in steps:
        kinds = [kind for kind in ("sql", "fn") if kind in step]
        if len(kinds) != 1:
            raise SystemExit(f"{step['name']}: sql・fn のどれか 1 つを書く（{kinds}）")
        if "fn" in step and step["fn"] not in FUNCTIONS:
            raise SystemExit(f"{step['name']}: 知らない fn {step['fn']}")


async def call(modules: dict[str, Any], session: Any, step: dict[str, Any], library: dict[str, Any]) -> Any:
    """fn の step の本物の関数を呼び、答えを返す。"""
    service, accuracy = modules["service"], modules["accuracy"]
    name = step["fn"]
    if name == "store_weekly_forecast":
        payload = fh.dec(step["payload"], library)
        return await service.store_weekly_forecast(session, payload, horizon_days=int(step.get("horizon_days", 7)))
    if name == "record_forecast_snapshot":
        return await accuracy.record_forecast_snapshot(session, fh.dec(step["payload"], library))
    if name == "reconcile_forecast_accuracy":
        return await accuracy.reconcile_forecast_accuracy(session, max_rows=int(step.get("max_rows", 500)))
    if name == "load_recent_forecast_error":
        return await accuracy.load_recent_forecast_error(session, lookback_days=int(step.get("lookback_days", 14)))
    return await service.load_stored_weekly_forecast(session, days=int(step.get("days", 7)))


async def run_fn(db: Any, modules: dict[str, Any], step: dict[str, Any], document: dict[str, Any]) -> dict[str, Any]:
    """fn の step を時計を止めて回し、答えと、呼んだあとの表を返す（例外は答えとして書く）。"""
    now = datetime.fromisoformat(step.get("now", document["now"]))
    frozen = fh.frozen_datetime(now)
    with ExitStack() as stack:
        for module in CLOCK_MODULES:
            stack.enter_context(patch(f"{module}.datetime", frozen))
        async with db.SessionLocal() as session:
            try:
                result = fh.enc(await call(modules, session, step, document.get("library") or {}))
            except Exception as error:
                result = fh.error_record(error)
    tables = await fh.read_tables(db.engine)
    return {"name": step["name"], "fn": step["fn"], "result": result, "tables": tables}


async def _run(document: dict[str, Any]) -> dict[str, Any]:
    """表を作り、形を読み、steps を順に回す。"""
    from webapp import db
    from webapp import forecast_accuracy_service as accuracy
    from webapp import forecast_service as service

    await db.init_db()
    columns, indexes = await fh.read_schema(db.engine)
    modules = {"service": service, "accuracy": accuracy}
    steps = []
    for step in document["steps"]:
        if "sql" in step:
            await fh.run_sql(db.engine, list(step["sql"]))
            steps.append({"name": step["name"], "sql": step["sql"]})
        else:
            steps.append(await run_fn(db, modules, step, document))
    await db.close_db()
    return {"columns": columns, "indexes": indexes, "steps": steps}


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る（webapp.db は import のときに POSTGRES_DSN を読むので、先に入れる）。"""
    url = database_url()
    check_steps(document["steps"])
    harness.prepare_environment()
    os.environ["POSTGRES_DSN"] = url
    return {"generated_by": GENERATED_BY, "now": document["now"], **asyncio.run(_run(document))}


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    document = json.loads(source.read_text(encoding="utf-8"))
    harness.write_json(target, build(document))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
