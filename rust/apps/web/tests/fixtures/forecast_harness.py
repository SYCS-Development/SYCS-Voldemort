"""予測（W3-6）の基準を作る道具が共有する部品。Rust のテストの道具（rust/apps/web/tests/forecast_support/mod.rs）と
同じ決めごとで書いてある。

- 値の書き方: float は {"$float": repr}、64 ビットに収まらない int は {"$int": "…"}。例の文書の値も同じ印で書け、
  {"$ref": 名前, "with": {…}} で library の辞書を写して鍵を上書きできる（浅く。鍵の並びは写した辞書のまま、
  無い鍵は後ろに足す。Python の {**base, **with} と同じ）
- 時計: モジュールが import した datetime の now() だけを止める。fromisoformat は本物の datetime を返す（止めた型の
  値を asyncpg に渡さないため）
- 偽の為替・ニュース・Groq: 1 つの HTTP の受け口がパスで兼ねる（/frankfurter/…・/news/…・/groq/…）。届いた要求を
  役（fx・news:<金属>・groq:signal・groq:summary）と一緒に控え、例の script のとおりに答える。Groq の要求は本文
  （JSON を読んだもの）・Authorization・Content-Type を、為替とニュースは User-Agent を控える（groq SDK と Rust で
  送り手の名前が違うので、Groq の User-Agent は控えない）。控えは役の順に並べる（同じ役の中は届いた順。為替と
  ニュースは同時に送るので、届いた順は決まらない）
- 表の中身: 予測の 3 つの表を id の順に、列を json_build_array で 1 つの JSON の並びにして読む（Rust も同じ文）
"""

import json
from datetime import datetime
from decimal import Decimal
from typing import Any
from urllib.parse import parse_qsl, urlsplit

# 予測の表（中身を比べる 3 つと、値段の表）。
TABLES = ("metal_price_daily", "weekly_forecast_meta", "weekly_forecast_daily", "forecast_accuracy_log")
# 例ごとに表を空にする（id も 1 から）。
TRUNCATE_SQL = f"TRUNCATE {', '.join(TABLES)} RESTART IDENTITY"
# 表の形（Rust のテストは、自分で作った表をこれと比べる）。
COLUMNS_SQL = (
    "SELECT table_name::text, column_name::text, data_type::text, character_maximum_length::int, "
    "numeric_precision::int, numeric_scale::int, is_nullable::text FROM information_schema.columns "
    "WHERE table_schema = current_schema() AND table_name IN ("
    + ", ".join(f"'{name}'" for name in TABLES)
    + ") ORDER BY table_name, ordinal_position"
)
# 索引（同じ索引でなければ、ORDER BY の無い読み方の並びが Python と同じになる保証が無い）。
INDEXES_SQL = (
    "SELECT tablename::text, indexname::text, replace(indexdef, schemaname || '.', '')::text FROM pg_indexes "
    "WHERE schemaname = current_schema() AND tablename IN ("
    + ", ".join(f"'{name}'" for name in TABLES)
    + ") ORDER BY tablename, indexname"
)
# 書いたあとの表（id の順。日時は UTC のマイクロ秒まで。作った・直した時刻の列は比べない）。
TABLE_SQL = {
    "weekly_forecast_meta": (
        "SELECT json_build_array(id, to_char(as_of_date, 'YYYY-MM-DD'), "
        "to_char(generated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US'), horizon_days, model_name, "
        "model_description, usd_jpy_available, usd_jpy_source, usd_jpy_latest::text, "
        "usd_jpy_weekly_change_pct::text, news_available, news_source, news_sentiment_json, "
        "news_article_counts_json, news_headlines_json)::text FROM weekly_forecast_meta ORDER BY id"
    ),
    "weekly_forecast_daily": (
        "SELECT json_build_array(id, metal_key, to_char(as_of_date, 'YYYY-MM-DD'), "
        "to_char(forecast_date, 'YYYY-MM-DD'), start_price_per_gram::text, projected_price_per_gram::text, "
        "price_per_gram::text, delta_from_previous::text, projected_change_pct_7d::text, confidence::text, "
        "implied_daily_return_pct::text, lower_price_per_gram::text, upper_price_per_gram::text, "
        "drivers_json)::text FROM weekly_forecast_daily ORDER BY id"
    ),
    "forecast_accuracy_log": (
        "SELECT json_build_array(id, metal_key, to_char(as_of_date, 'YYYY-MM-DD'), "
        "to_char(forecast_date, 'YYYY-MM-DD'), horizon_offset_days, predicted_price_per_gram::text, "
        "model_variant, actual_price_per_gram::text, error_pct::text, lower_price_per_gram::text, "
        "upper_price_per_gram::text, within_interval, baseline_price_per_gram::text, tilt_pct_per_day::text, "
        "baseline_error_pct::text)::text FROM forecast_accuracy_log ORDER BY id"
    ),
}
# 偽の Groq が JSON の求め方を断るときの答え（400）。
JSON_MODE_REFUSAL = {"error": {"message": "response_format is not supported", "type": "invalid_request_error"}}
# 偽の Groq の補完の答えの、決まった部分。
COMPLETION_ID = "chatcmpl-fixture"
COMPLETION_CREATED = 1764432000
# 役を見分ける system プロンプトの頭（webapp/forecast_signals.py の _llm_prompts・_summary_prompts）。
SIGNAL_PROMPT_HEAD = "You are a conservative financial signal analyst"
SUMMARY_PROMPT_HEAD = "You are a friendly Japanese financial writer"


def enc(value: Any) -> Any:
    """Python の値を、基準の書き方の JSON にする（モジュールの説明。タプルは配列）。"""
    if value is None or isinstance(value, (bool, str)):
        return value
    if isinstance(value, float):
        return {"$float": repr(value)}
    if isinstance(value, int):
        return value if -(2**63) <= value < 2**63 else {"$int": str(value)}
    if isinstance(value, Decimal):
        return {"$decimal": str(value)}
    if isinstance(value, (list, tuple)):
        return [enc(item) for item in value]
    if isinstance(value, dict):
        return {str(key): enc(item) for key, item in value.items()}
    raise TypeError(f"基準に書けない値: {value!r}")


def dec(value: Any, library: dict[str, Any]) -> Any:
    """例の JSON を Python の値にする（印は $float・$int・$ref と with）。"""
    if isinstance(value, list):
        return [dec(item, library) for item in value]
    if not isinstance(value, dict):
        return value
    if set(value) == {"$float"}:
        return float(value["$float"])
    if set(value) == {"$int"}:
        return int(value["$int"])
    if "$ref" in value and set(value) <= {"$ref", "with"}:
        base = dec(library[value["$ref"]], library)
        if "with" in value:
            base = {**base, **dec(value["with"], library)}
        return base
    return {key: dec(item, library) for key, item in value.items()}


def error_record(error: BaseException) -> dict[str, Any]:
    """例外を、基準の書き方（型の名前と文）にする。"""
    return {"error": {"type": type(error).__name__, "message": str(error)}}


def frozen_datetime(now: datetime) -> type:
    """now() だけを止めた datetime の型を作る（fromisoformat は本物の datetime を返す）。"""

    class Frozen(datetime):
        """now() を止めた datetime。"""

        @classmethod
        def now(cls, tz: Any = None) -> datetime:
            """止めた時刻を、渡された時差で返す（時差が無ければ地方時の、時差の無い時刻）。"""
            if tz is None:
                return now.astimezone().replace(tzinfo=None)
            return now.astimezone(tz)

        @classmethod
        def fromisoformat(cls, text: str) -> datetime:
            """本物の datetime.fromisoformat。"""
            return datetime.fromisoformat(text)

    return Frozen


async def read_schema(engine: Any) -> tuple[list[list[Any]], list[list[Any]]]:
    """表の形と索引を読む（Alembic の移行で作った表）。"""
    async with engine.connect() as conn:
        columns = [list(row) for row in (await conn.exec_driver_sql(COLUMNS_SQL)).all()]
        indexes = [list(row) for row in (await conn.exec_driver_sql(INDEXES_SQL)).all()]
    return columns, indexes


async def read_tables(engine: Any) -> dict[str, list[Any]]:
    """予測の 3 つの表の中身（id の順の、行ごとの JSON の並び）。"""
    tables: dict[str, list[Any]] = {}
    async with engine.connect() as conn:
        for name, sql in TABLE_SQL.items():
            tables[name] = [json.loads(row[0]) for row in (await conn.exec_driver_sql(sql)).all()]
    return tables


async def run_sql(engine: Any, statements: list[str]) -> None:
    """文を順に流す（1 つのトランザクション）。"""
    async with engine.begin() as conn:
        for sql in statements:
            await conn.exec_driver_sql(sql)


def news_role(raw_path: str, queries: dict[str, str]) -> str:
    """ニュースの要求の役（検索語から金属を引く。知らない検索語は news:?）。"""
    params = dict(parse_qsl(urlsplit(raw_path).query, keep_blank_values=True))
    query = params.get("q")
    for metal, text in queries.items():
        if query == text:
            return f"news:{metal}"
    return "news:?"


def groq_role(body: Any) -> str:
    """Groq の要求の役（system プロンプトの頭で見分ける）。"""
    messages = body.get("messages") if isinstance(body, dict) else None
    first = messages[0] if isinstance(messages, list) and messages else {}
    system = first.get("content") if isinstance(first, dict) else None
    if isinstance(system, str) and system.startswith(SIGNAL_PROMPT_HEAD):
        return "groq:signal"
    if isinstance(system, str) and system.startswith(SUMMARY_PROMPT_HEAD):
        return "groq:summary"
    return "groq:other"


def completion(spec: dict[str, Any], body: Any) -> dict[str, Any]:
    """偽の Groq の補完の答え（content と finish_reason は例のとおり）。"""
    model = body.get("model") if isinstance(body, dict) else None
    choice = {
        "index": 0,
        "message": {"role": "assistant", "content": spec["content"]},
        "finish_reason": spec.get("finish_reason", "stop"),
        "logprobs": None,
    }
    return {
        "id": COMPLETION_ID,
        "object": "chat.completion",
        "created": COMPLETION_CREATED,
        "model": model,
        "choices": [choice],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
    }


class FakeRemote:
    """偽の為替・ニュース・Groq（aiohttp の受け口。モジュールの説明）。"""

    def __init__(self, script: dict[str, Any], news_queries: dict[str, str]) -> None:
        """例の script（fx・news・groq）と、金属ごとの検索語を受け取る。"""
        self.script = script
        self.news_queries = news_queries
        self.records: list[dict[str, Any]] = []
        self.runner: Any = None
        self.base = ""

    async def start(self) -> str:
        """127.0.0.1 の空いた口で待ち受け、行き先の頭（http://127.0.0.1:口）を返す。"""
        from aiohttp import web

        app = web.Application()
        app.router.add_route("*", "/{tail:.*}", self.handle)
        self.runner = web.AppRunner(app)
        await self.runner.setup()
        site = web.TCPSite(self.runner, "127.0.0.1", 0)
        await site.start()
        port = self.runner.addresses[0][1]
        self.base = f"http://127.0.0.1:{port}"
        return self.base

    async def stop(self) -> None:
        """待ち受けをやめる。"""
        if self.runner is not None:
            await self.runner.cleanup()
            self.runner = None

    def role(self, raw_path: str, body: Any) -> str:
        """要求の役。"""
        if raw_path.startswith("/frankfurter/"):
            return "fx"
        if raw_path.startswith("/news/"):
            return news_role(raw_path, self.news_queries)
        if raw_path.startswith("/groq/"):
            return groq_role(body)
        return "other"

    def spec_for(self, role: str, body: Any) -> Any:
        """役に当てる例の答え（JSON の求め方を断る例では、それを付けた Groq の要求に 400）。"""
        if role == "fx":
            return self.script.get("fx")
        if role.startswith("news:"):
            return (self.script.get("news") or {}).get(role[len("news:") :])
        if role.startswith("groq:"):
            groq = self.script.get("groq") or {}
            if groq.get("reject_json_mode") and isinstance(body, dict) and "response_format" in body:
                return {"status": 400, "content_type": "application/json", "body": json.dumps(JSON_MODE_REFUSAL)}
            return groq.get(role[len("groq:") :])
        return None

    async def handle(self, request: Any) -> Any:
        """要求を控え、例のとおりに答える（例に無ければ 404）。"""
        from aiohttp import web

        raw = await request.read()
        raw_path = request.raw_path
        is_groq = raw_path.startswith("/groq/")
        body = json.loads(raw) if is_groq and raw else None
        role = self.role(raw_path, body)
        self.records.append(
            {
                "role": role,
                "method": request.method,
                "target": raw_path,
                "user_agent": None if is_groq else request.headers.get("User-Agent"),
                "authorization": request.headers.get("Authorization") if is_groq else None,
                "content_type": request.headers.get("Content-Type") if is_groq else None,
                "json": body,
            }
        )
        spec = self.spec_for(role, body)
        if spec is None:
            return web.Response(status=404, body=b"not scripted", headers={"Content-Type": "text/plain"})
        if "content" in spec:
            return web.json_response(completion(spec, body))
        headers = {"Content-Type": spec.get("content_type", "application/octet-stream")}
        return web.Response(status=int(spec.get("status", 200)), body=spec["body"].encode("utf-8"), headers=headers)

    def sorted_records(self) -> list[dict[str, Any]]:
        """控えを役の順に（同じ役の中は届いた順のまま）。"""
        return sorted(self.records, key=lambda record: record["role"])
