"""予測（W3-6）の基準を作る道具のテスト（rust/apps/web/tests/fixtures/forecast_harness.py と、forecast_signals・
forecast_store_pg・forecast_weekly_api・forecast_e2e の generate.py と cases.json）。

道具は CI の「基準」でしか回らず、そこで壊れても、何が壊れたかは基準の差分からしか読めない。ここでは:

- 値の書き方（$float・$int・$ref と with）が Rust のテストの読み方と同じ決まりであること
- 止めた時計が now だけを止め、fromisoformat は本物の datetime を返すこと（止めた型を asyncpg に渡さない）
- 偽の受け口が要求の役を見分けること
- 4 つの例の文書が、道具の確かめ（名前の重なり・知らない settings・step の形）を通ること
- forecast_signals の道具が最後まで回り、2 回作ってバイトまで同じで、JSON の小数を 1 つも書かないこと

道具は importlib で読み込む（sys.modules に入れてから。@dataclass などが自分のモジュールを引けるように）。
forecast_signals の道具は別のプロセスで回す（import の前に環境変数を消して入れ直すので、同じプロセスで回すと
ほかのテストの環境を壊す）。Postgres が要る 2 つの道具は回さない（CI の「基準」が回す）。
"""

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent.parent
FIXTURES = ROOT / "rust" / "apps" / "web" / "tests" / "fixtures"


def _load(name: str, path: Path) -> Any:
    """道具を読み込む（sys.modules に入れてから exec する）。"""
    if str(FIXTURES) not in sys.path:
        sys.path.insert(0, str(FIXTURES))
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"読み込めない: {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def _document(fixture: str) -> dict[str, Any]:
    """その基準の例の文書。"""
    return json.loads((FIXTURES / fixture / "cases.json").read_text(encoding="utf-8"))


class ForecastHarnessTests(unittest.TestCase):
    """forecast_harness.py の部品。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具を 1 回だけ読み込む。"""
        cls.fh = _load("forecast_harness", FIXTURES / "forecast_harness.py")

    def test_values_are_written_with_marks(self):
        """float は repr の文字、64 ビットに収まらない int は桁の文字、ほかはそのまま（タプルは配列）。"""
        enc = self.fh.enc
        self.assertEqual(enc(1.0), {"$float": "1.0"})
        self.assertEqual(enc(float("nan")), {"$float": "nan"})
        self.assertEqual(enc(1e-05), {"$float": "1e-05"})
        self.assertEqual(enc(2**70), {"$int": str(2**70)})
        self.assertEqual(enc(-(2**63)), -(2**63))
        self.assertEqual(enc(2**63), {"$int": str(2**63)})
        self.assertIs(enc(True), True)
        self.assertEqual(enc((1, 2.5, None)), [1, {"$float": "2.5"}, None])
        self.assertEqual(enc({"a": [0.5]}), {"a": [{"$float": "0.5"}]})

    def test_marks_are_read_back(self):
        """$float・$int を戻し、$ref と with は浅く重ねる（鍵の並びは写した辞書のまま、無い鍵は後ろ）。"""
        library = {"base": {"x": 1, "y": {"$float": "nan"}, "z": [{"$ref": "leaf"}]}, "leaf": {"k": "v"}}
        value = self.fh.dec({"$ref": "base", "with": {"y": 2, "w": {"$int": "123456789012345678901234"}}}, library)
        self.assertEqual(list(value), ["x", "y", "z", "w"])
        self.assertEqual(value["y"], 2)
        self.assertEqual(value["z"], [{"k": "v"}])
        self.assertEqual(value["w"], 123456789012345678901234)
        nan = self.fh.dec({"$float": "nan"}, {})
        self.assertNotEqual(nan, nan)

    def test_the_frozen_clock_only_stops_now(self):
        """now は止めた時刻を渡された時差で返し、fromisoformat は本物の datetime を返す。"""
        jst = timezone(timedelta(hours=9))
        frozen = self.fh.frozen_datetime(datetime(2026, 11, 30, 6, 5, 0, 250000, tzinfo=jst))
        self.assertEqual(frozen.now(timezone.utc).isoformat(), "2026-11-29T21:05:00.250000+00:00")
        self.assertEqual(frozen.now(jst).date().isoformat(), "2026-11-30")
        parsed = frozen.fromisoformat("2026-11-30T06:05:00+09:00")
        self.assertIs(type(parsed), datetime)

    def test_requests_are_told_apart(self):
        """ニュースは検索語で金属を、Groq は system プロンプトの頭で判定か要約かを見分ける。"""
        queries = {"gold": "gold price xau", "silver": "silver price"}
        self.assertEqual(self.fh.news_role("/news/rss/search?q=gold+price+xau&hl=en-US", queries), "news:gold")
        self.assertEqual(self.fh.news_role("/news/rss/search?q=copper", queries), "news:?")
        signal = {"messages": [{"role": "system", "content": self.fh.SIGNAL_PROMPT_HEAD + " for metals."}]}
        summary = {"messages": [{"role": "system", "content": self.fh.SUMMARY_PROMPT_HEAD + " explaining."}]}
        self.assertEqual(self.fh.groq_role(signal), "groq:signal")
        self.assertEqual(self.fh.groq_role(summary), "groq:summary")
        self.assertEqual(self.fh.groq_role({}), "groq:other")
        answer = self.fh.completion({"content": "{}"}, {"model": "m"})
        self.assertEqual(answer["choices"][0]["message"]["content"], "{}")
        self.assertEqual(answer["choices"][0]["finish_reason"], "stop")
        self.assertEqual(answer["model"], "m")

    def test_the_prompt_heads_match_forecast_signals(self):
        """役を見分ける頭が、webapp/forecast_signals.py のプロンプトの頭と同じであること。"""
        source = (ROOT / "webapp" / "forecast_signals.py").read_text(encoding="utf-8")
        self.assertIn(f'"{self.fh.SIGNAL_PROMPT_HEAD}', source)
        self.assertIn(f'"{self.fh.SUMMARY_PROMPT_HEAD}', source)


class ForecastDocumentsTests(unittest.TestCase):
    """4 つの例の文書が、それぞれの道具の確かめを通ること。"""

    def test_signals_document(self):
        """節が全部あり、名前が重ならず、settings は知っている名前だけ。"""
        tool = _load("forecast_signals_generate", FIXTURES / "forecast_signals" / "generate.py")
        tool.check_document(_document("forecast_signals"))

    def test_store_document(self):
        """step は sql か fn のちょうど 1 つで、fn は知っている関数だけ。"""
        tool = _load("forecast_store_pg_generate", FIXTURES / "forecast_store_pg" / "generate.py")
        document = _document("forecast_store_pg")
        tool.check_steps(document["steps"])
        for step in document["steps"]:
            if "sql" in step:
                self.assertIsInstance(step["sql"], list, step["name"])

    def test_e2e_document(self):
        """例の名前が重ならず、settings は知っている名前だけ。seed の $ref は library にある。"""
        tool = _load("forecast_e2e_generate", FIXTURES / "forecast_e2e" / "generate.py")
        document = _document("forecast_e2e")
        tool.check_cases(document)
        for case in document["cases"]:
            statements = tool.seed_statements(document, case)
            self.assertTrue(all(isinstance(sql, str) for sql in statements), case["name"])

    def test_api_document(self):
        """例の名前が重ならず、service は load_stored_weekly_forecast だけ。"""
        document = _document("forecast_weekly_api")
        names = [case["name"] for case in document["cases"]]
        self.assertEqual(len(names), len(set(names)))
        for case in document["cases"]:
            self.assertEqual(set(case["service"]), {"load_stored_weekly_forecast"}, case["name"])


def _generate_signals() -> tuple[subprocess.CompletedProcess, str | None]:
    """forecast_signals の道具をリポジトリの cases.json に通す（別のプロセスで）。書き出した基準の文字列も返す。"""
    fixture = FIXTURES / "forecast_signals"
    with tempfile.TemporaryDirectory(prefix="web-forecast-signals-test-") as tmp:
        output = Path(tmp) / "expected.json"
        done = subprocess.run(
            [sys.executable, str(fixture / "generate.py"), str(fixture / "cases.json"), str(output)],
            cwd=ROOT,
            env={**os.environ, "PYTHONIOENCODING": "utf-8"},
            capture_output=True,
            encoding="utf-8",
            timeout=600,
        )
        text = output.read_text(encoding="utf-8") if output.exists() else None
    return done, text


class ForecastSignalsGeneratorTests(unittest.TestCase):
    """forecast_signals/generate.py を 2 回通して、書き出したものを確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具を 2 回だけ回して使い回す。"""
        cls.first, cls.first_text = _generate_signals()
        cls.second, cls.second_text = _generate_signals()

    def test_the_generator_succeeds_and_is_stable(self):
        """道具が最後まで回り、2 回作ってバイトまで同じであること（偽物の口の番号は基準に出ない）。"""
        self.assertEqual(self.first.returncode, 0, self.first.stderr)
        self.assertEqual(self.second.returncode, 0, self.second.stderr)
        self.assertEqual(self.first_text, self.second_text)

    def test_every_section_is_written_in_order(self):
        """節と例の名前が、例の文書と同じ並びで書かれていること。"""
        output = json.loads(self.first_text or "{}")
        document = _document("forecast_signals")
        for section in ("fx", "news", "news_signals", "news_score", "llm", "summaries", "extract", "as_decimal"):
            want = [case["name"] for case in document[section]]
            self.assertEqual([case["name"] for case in output[section]], want, section)

    def test_floats_are_written_as_repr_strings(self):
        """基準に JSON の小数が 1 つも無いこと（小数は全部 {"$float": repr} の文字）。"""

        def refuse(text: str) -> float:
            """JSON の小数を見つけたら落とす。"""
            raise AssertionError(f"JSON の小数がそのまま書かれている: {text}")

        json.loads(self.first_text or "{}", parse_float=refuse)


if __name__ == "__main__":
    unittest.main()
