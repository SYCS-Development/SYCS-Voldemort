"""予測の作り直しの通しの基準（expected.json）を、本物の Python・空の Postgres・偽の外のサービスから作る（W3-6。
計画 5.6 の 4.）。

対象は webapp/forecast_service.py の refresh_weekly_forecast_cache（材料を集めて予測を作り、保存し、答え合わせの
控えを書く）。偽の Frankfurter・Google News・Groq（../forecast_harness.py の FakeRemote。1 つの受け口がパスで兼ねる）を
立て、時計を文書の now に止めて回し、次を書く。Rust の tests/forecast_e2e_golden.rs が、同じ偽物・同じ表で
sycs_webapp::forecast::service::WeeklyForecasts を回して突き合わせる:

- requests: 偽物に届いた要求（役の順。為替とニュースは User-Agent、Groq は Authorization・Content-Type・本文）
- result: 作った payload（../forecast_harness.py の書き方）か、例外（型の名前と文）
- tables: 呼んだあとの予測の 3 つの表（id の順）

例ごとに表を空にし（id も 1 から）、文書の seed（と例の seed）の文を流してから回す（seed_base が偽なら文書の seed は
流さない）。外のサービスの行き先・Groq の鍵（GROQ_API_KEY）・forecast_signals の定数（例の settings）は差し替え、
groq_client が覚えたクライアントと間隔は例ごとに空にする。Groq の鍵は偽物にしか届かない。

作り直すとき（本番と同じ依存 requirements.txt と、空の Postgres。CI の「基準」が tools/fixtures/regen.py から回す）:

    USER_STATE_POSTGRES_DSN=postgresql+asyncpg://… python rust/apps/web/tests/fixtures/forecast_e2e/generate.py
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
GENERATED_BY = "rust/apps/web/tests/fixtures/forecast_e2e/generate.py"
# 時計を止めるモジュール（JST の今日と生成の時刻・為替の UTC の今日・履歴と精度の今日）。
CLOCK_MODULES = ("webapp.forecast_service", "webapp.forecast_signals", "webapp.snapshot_service")
# 偽の Groq に渡す鍵（偽物にしか届かない）。
FAKE_KEY = "fixture-key"
# 例の settings で上書きできる、forecast_signals のモジュールの定数。
SETTINGS = (
    "FORECAST_LLM_ENABLED",
    "FORECAST_LLM_MODEL",
    "FORECAST_LLM_TIMEOUT_SECONDS",
    "FORECAST_SUMMARY_ENABLED",
    "FORECAST_SUMMARY_TIMEOUT_SECONDS",
    "FORECAST_LLM_MAX_COMPLETION_TOKENS",
    "FORECAST_SUMMARY_MAX_COMPLETION_TOKENS",
    "FORECAST_LLM_REASONING_EFFORT",
)


def database_url() -> str:
    """基準を作る Postgres の接続先（regen.py が USER_STATE_POSTGRES_DSN に空のデータベースを入れる）。"""
    url = os.environ.get("USER_STATE_POSTGRES_DSN")
    if not url:
        raise SystemExit("USER_STATE_POSTGRES_DSN が無い（空の Postgres が要る。tools/fixtures/regen.py が入れる）")
    return url


def check_cases(document: dict[str, Any]) -> None:
    """例の名前が重ならず、settings が知っている名前だけであること。"""
    names = [case["name"] for case in document["cases"]]
    duplicated = sorted({name for name in names if names.count(name) > 1})
    if duplicated:
        raise SystemExit(f"例の名前が重なっている: {', '.join(duplicated)}")
    for case in document["cases"]:
        unknown = sorted(set(case.get("settings") or {}) - set(SETTINGS))
        if unknown:
            raise SystemExit(f"{case['name']}: 知らない settings: {', '.join(unknown)}")


def seed_statements(document: dict[str, Any], case: dict[str, Any]) -> list[str]:
    """例の前に流す文（表を空にする文・文書の seed・例の seed）。"""
    library = document.get("library") or {}
    statements = list(document["seed"]) if case.get("seed_base", True) else []
    statements += list(case.get("seed") or [])
    return [fh.TRUNCATE_SQL, *fh.dec(statements, library)]


def reset_groq(groq_client: Any) -> None:
    """groq_client が覚えたクライアント・枠・間隔を空にする（例ごとに偽物の行き先が変わる）。"""
    groq_client._clients.clear()
    groq_client._semaphores.clear()
    groq_client._interval_locks.clear()
    groq_client._last_call_at.clear()


def case_patches(modules: dict[str, Any], case: dict[str, Any], base: str, now: datetime) -> list[Any]:
    """例の patch（外のサービスの行き先・Groq の鍵と場所・時計・settings）。"""
    signals, groq_client = modules["signals"], modules["groq_client"]
    key = FAKE_KEY if case.get("has_key", True) else None
    template = f"{base}/news/rss/search?q={{query}}&hl=en-US&gl=US&ceid=US:en"
    frozen = fh.frozen_datetime(now)
    patchers = [
        patch.object(signals, "USDJPY_TIMESERIES_BASE_URL", f"{base}/frankfurter/v1"),
        patch.object(signals, "GOOGLE_NEWS_RSS_URL", template),
        patch.object(signals, "GROQ_API_KEY", key),
        patch.object(groq_client, "GROQ_API_KEY", key),
        patch.dict(os.environ, {"GROQ_BASE_URL": f"{base}/groq"}),
    ]
    patchers += [patch(f"{module}.datetime", frozen) for module in CLOCK_MODULES]
    patchers += [patch.object(signals, name, value) for name, value in (case.get("settings") or {}).items()]
    return patchers


async def run_case(
    db: Any, modules: dict[str, Any], document: dict[str, Any], case: dict[str, Any]
) -> dict[str, Any]:
    """1 つの例を回し、届いた要求・答え・表を返す。"""
    library = document.get("library") or {}
    await fh.run_sql(db.engine, seed_statements(document, case))
    fake = fh.FakeRemote(fh.dec(case["script"], library), dict(modules["signals"].NEWS_QUERY_BY_METAL))
    base = await fake.start()
    reset_groq(modules["groq_client"])
    try:
        with ExitStack() as stack:
            for patcher in case_patches(modules, case, base, datetime.fromisoformat(document["now"])):
                stack.enter_context(patcher)
            async with db.SessionLocal() as session:
                try:
                    payload = await modules["service"].refresh_weekly_forecast_cache(session, horizon_days=7)
                    result = {"payload": fh.enc(payload)}
                except Exception as error:
                    result = fh.error_record(error)
    finally:
        await fake.stop()
    record: dict[str, Any] = {"name": case["name"]}
    if case.get("note"):
        record["note"] = case["note"]
    record["requests"] = fake.sorted_records()
    record["result"] = result
    record["tables"] = await fh.read_tables(db.engine)
    return record


async def _run(document: dict[str, Any]) -> dict[str, Any]:
    """表を作り、形を読み、例を順に回す。"""
    from services import groq_client
    from webapp import db
    from webapp import forecast_service as service
    from webapp import forecast_signals as signals

    await db.init_db()
    columns, indexes = await fh.read_schema(db.engine)
    modules = {"service": service, "signals": signals, "groq_client": groq_client}
    cases = [await run_case(db, modules, document, case) for case in document["cases"]]
    await db.close_db()
    return {"columns": columns, "indexes": indexes, "cases": cases}


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る（webapp.db は import のときに POSTGRES_DSN を読むので、先に入れる）。"""
    url = database_url()
    check_cases(document)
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
