"""予測の材料の読み方とプロンプトの文字の基準（expected.json）を、本物の Python から作る（W3-6。計画 5.6 の 2.）。

対象は webapp/forecast_signals.py と webapp/forecast_utils.py。Rust の rust/apps/web/src/forecast/signals.rs・
pyjson.rs・store.rs（as_decimal）を、tests/forecast_signals_golden.rs が同じ入力で突き合わせる。節ごとに:

- fx: 偽の Frankfurter（../forecast_harness.py の FakeRemote）の答え → fetch_usdjpy_signal の答えと、届いた要求の
  パスと問い合わせ（今日は文書の now の UTC の日付）
- news: 偽の Google News の答え（RSS の本文） → _fetch_news_for_query の（見出し, 感情）と、届いた要求
- news_signals: 3 つの金属の答え → fetch_news_signals の答え
- news_score: 文 → _news_score
- llm: 材料と、Groq の答え（create_json_chat_completion を差し替えた偽物が返す） → fetch_llm_signal の答えと、
  偽物に届いた呼び出し（_get_groq_client の秒数・bucket・model・messages〔プロンプトの文字そのもの〕・temperature・
  max_completion_tokens・reasoning_effort）
- summaries: 予測と Groq の答え → fetch_forecast_summaries の答えと、偽物に届いた呼び出し
- extract・json_loads・json_dumps・as_decimal: forecast_utils の純粋な関数（Python の json.loads と serde_json の
  違い〔NaN・重なった鍵・大きい整数〕を確かめる）

設定（FORECAST_LLM_ENABLED など forecast_signals のモジュールの定数）は、例の settings で上書きする（ほかは環境変数を
消した既定のまま）。値の書き方は ../forecast_harness.py の説明のとおり。

作り直すとき（本番と同じ依存 requirements.txt で。CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/web/tests/fixtures/forecast_signals/generate.py
"""

import asyncio
import json
import sys
from contextlib import ExitStack
from datetime import datetime
from decimal import Decimal
from pathlib import Path
from typing import Any
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import forecast_harness as fh  # noqa: E402
import web_harness as harness  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/web/tests/fixtures/forecast_signals/generate.py"
# 節の名前（基準もこの順に書く）。
SECTIONS = (
    "fx",
    "news",
    "news_signals",
    "news_score",
    "llm",
    "summaries",
    "extract",
    "json_loads",
    "json_dumps",
    "as_decimal",
)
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
# 偽の Groq に渡す鍵（本物には届かない。差し替えた create_json_chat_completion が受ける）。
FAKE_KEY = "fixture-key"


def check_document(document: dict[str, Any]) -> None:
    """節が全部あり、節の中の例の名前が重ならず、settings が知っている名前だけであること。"""
    for section in SECTIONS:
        names = [case["name"] for case in document[section]]
        duplicated = sorted({name for name in names if names.count(name) > 1})
        if duplicated:
            raise SystemExit(f"{section}: 例の名前が重なっている: {', '.join(duplicated)}")
    for case in document["llm"] + document["summaries"]:
        unknown = sorted(set(case.get("settings") or {}) - set(SETTINGS))
        if unknown:
            raise SystemExit(f"{case['name']}: 知らない settings: {', '.join(unknown)}")


def session_for() -> Any:
    """為替とニュースを取る aiohttp のセッション（送り手の名前は道具の既定。基準には書かない）。"""
    import aiohttp

    return aiohttp.ClientSession(timeout=aiohttp.ClientTimeout(total=30))


async def run_fx(signals: Any, case: dict[str, Any], now: datetime) -> dict[str, Any]:
    """偽の Frankfurter の答えから、fetch_usdjpy_signal の答えを作る。"""
    fake = fh.FakeRemote({"fx": case["response"]}, dict(signals.NEWS_QUERY_BY_METAL))
    base = await fake.start()
    try:
        with ExitStack() as stack:
            stack.enter_context(patch.object(signals, "USDJPY_TIMESERIES_BASE_URL", f"{base}/frankfurter/v1"))
            stack.enter_context(patch.object(signals, "datetime", fh.frozen_datetime(now)))
            async with session_for() as session:
                result = await signals.fetch_usdjpy_signal(session)
    except Exception as error:
        result = fh.error_record(error)
    finally:
        await fake.stop()
    targets = [record["target"] for record in fake.sorted_records()]
    return {"name": case["name"], "targets": targets, "result": fh.enc(result)}


async def run_news(signals: Any, case: dict[str, Any]) -> dict[str, Any]:
    """偽の Google News の答えから、_fetch_news_for_query の（見出し, 感情）を作る。"""
    metal = case.get("metal", "gold")
    fake = fh.FakeRemote({"news": {metal: case["response"]}}, dict(signals.NEWS_QUERY_BY_METAL))
    base = await fake.start()
    template = f"{base}/news/rss/search?q={{query}}&hl=en-US&gl=US&ceid=US:en"
    try:
        with patch.object(signals, "GOOGLE_NEWS_RSS_URL", template):
            async with session_for() as session:
                titles, score = await signals._fetch_news_for_query(session, signals.NEWS_QUERY_BY_METAL[metal])
        result = {"titles": titles, "score": fh.enc(score)}
    finally:
        await fake.stop()
    targets = [record["target"] for record in fake.sorted_records()]
    return {"name": case["name"], "targets": targets, "result": result}


async def run_news_signals(signals: Any, case: dict[str, Any]) -> dict[str, Any]:
    """3 つの金属の答えから、fetch_news_signals の答えを作る。"""
    fake = fh.FakeRemote({"news": case["responses"]}, dict(signals.NEWS_QUERY_BY_METAL))
    base = await fake.start()
    template = f"{base}/news/rss/search?q={{query}}&hl=en-US&gl=US&ceid=US:en"
    try:
        with patch.object(signals, "GOOGLE_NEWS_RSS_URL", template):
            async with session_for() as session:
                result = await signals.fetch_news_signals(session)
    finally:
        await fake.stop()
    targets = [record["target"] for record in fake.sorted_records()]
    return {"name": case["name"], "targets": targets, "result": fh.enc(result)}


def chat_fakes(case: dict[str, Any], calls: list[dict[str, Any]]) -> tuple[Any, Any]:
    """_get_groq_client と create_json_chat_completion の偽物（呼び出しを控え、例の answer を返す）。"""
    pending: dict[str, Any] = {}

    def get_client(timeout: float) -> str:
        """秒数を控える（次の create_json_chat_completion の控えに入れる）。"""
        pending["timeout"] = timeout
        return "fake-client"

    async def create(client: Any, **kwargs: Any) -> tuple[str, Any]:
        """呼び出しを控え、例の answer（content と finish_reason か、raise の文の RuntimeError）を返す。"""
        calls.append(
            {
                "timeout": fh.enc(pending.pop("timeout", None)),
                "bucket": kwargs.get("bucket"),
                "model": kwargs.get("model"),
                "messages": kwargs.get("messages"),
                "temperature": fh.enc(kwargs.get("temperature")),
                "max_completion_tokens": kwargs.get("max_completion_tokens"),
                "reasoning_effort": kwargs.get("reasoning_effort"),
            }
        )
        answer = case.get("answer") or {}
        if "raise" in answer:
            raise RuntimeError(answer["raise"])
        return answer.get("content", ""), answer.get("finish_reason")

    return get_client, create


def chat_patches(signals: Any, case: dict[str, Any], calls: list[dict[str, Any]]) -> list[Any]:
    """AI の判定と要約の例の patch（鍵・settings・偽の Groq）。"""
    get_client, create = chat_fakes(case, calls)
    key = FAKE_KEY if case.get("has_key", True) else None
    patchers = [
        patch.object(signals, "GROQ_API_KEY", key),
        patch.object(signals, "_get_groq_client", get_client),
        patch.object(signals, "create_json_chat_completion", create),
    ]
    for name, value in (case.get("settings") or {}).items():
        patchers.append(patch.object(signals, name, value))
    return patchers


async def run_chat(signals: Any, case: dict[str, Any], library: dict[str, Any], kind: str) -> dict[str, Any]:
    """AI の判定（llm）か要約（summaries）の例を回す。"""
    calls: list[dict[str, Any]] = []
    with ExitStack() as stack:
        for patcher in chat_patches(signals, case, calls):
            stack.enter_context(patcher)
        try:
            if kind == "llm":
                inputs = fh.dec(case["inputs"], library)
                result = fh.enc(await signals.fetch_llm_signal(**inputs))
            else:
                result = fh.enc(await signals.fetch_forecast_summaries(forecast=fh.dec(case["forecast"], library)))
        except Exception as error:
            result = fh.error_record(error)
    return {"name": case["name"], "calls": calls, "result": result}


def text_of(value: Any) -> Any:
    """例の文字（{"$repeat": [頭, 繰り返す文字, 回数, 尻]} なら組み立てる。長すぎる数を例の文書に書かないため）。"""
    if isinstance(value, dict) and set(value) == {"$repeat"}:
        head, piece, count, tail = value["$repeat"]
        return head + piece * int(count) + tail
    return value


def run_pure(utils: Any, section: str, case: dict[str, Any], library: dict[str, Any]) -> dict[str, Any]:
    """forecast_utils の純粋な関数の例を回す。"""
    try:
        if section == "extract":
            result = fh.enc(utils.extract_first_json_object(text_of(case["text"])))
        elif section == "json_loads":
            result = fh.enc(utils.json_loads(text_of(case["text"]), fh.dec(case["default"], library)))
        elif section == "json_dumps":
            result = utils.json_dumps(fh.dec(case["value"], library))
        else:
            result = fh.enc(utils.as_decimal(fh.dec(case["value"], library), Decimal(case["scale"])))
    except Exception as error:
        result = fh.error_record(error)
    return {"name": case["name"], "result": result}


async def _run(document: dict[str, Any]) -> dict[str, Any]:
    """節を順に回す。"""
    from webapp import forecast_signals as signals
    from webapp import forecast_utils as utils

    library = document.get("library") or {}
    now = datetime.fromisoformat(document["now"])
    output: dict[str, Any] = {}
    output["fx"] = [await run_fx(signals, case, now) for case in document["fx"]]
    output["news"] = [await run_news(signals, case) for case in document["news"]]
    output["news_signals"] = [await run_news_signals(signals, case) for case in document["news_signals"]]
    output["news_score"] = [
        {"name": case["name"], "result": signals._news_score(case["text"])} for case in document["news_score"]
    ]
    output["llm"] = [await run_chat(signals, case, library, "llm") for case in document["llm"]]
    output["summaries"] = [await run_chat(signals, case, library, "summaries") for case in document["summaries"]]
    for section in ("extract", "json_loads", "json_dumps", "as_decimal"):
        output[section] = [run_pure(utils, section, case, library) for case in document[section]]
    return output


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る（環境変数は道具の既定のまま。FORECAST_*・GROQ_* は消える）。"""
    check_document(document)
    harness.prepare_environment()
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
