"""予測の計算の純粋な関数の基準を作る道具（rust/apps/web/tests/fixtures/forecast_pure/。W3-4）のテスト。

道具は CI の「基準」でしか回らず、そこで壊れても、何が壊れたかは基準の差分からしか読めない。ここでは、リポジトリの
cases.json のまま道具を 2 回通し、次を確かめる:

- 最後まで回り、2 回作ってバイトまで同じこと（乱数の種・辞書の順・控えの並べ方を決めているか）
- 全部の例が同じ並びで書かれ、部品の行の数が例の文書と合うこと（Rust のテストは並びと名前で突き合わせる）
- 小数が 1 つ残らず repr の文字（{"$float": …}）で書かれていること（Rust は serde_json の小数の読み方に頼らない）
- tests の ForecastForMetalGoldenTests と同じ入力の 2 つの例が、そのテストの固定値と 1 項目も違わないこと
  （道具が本番と同じ係数・同じ入力で forecast_for_metal を呼んでいる確かめ）
- Python が例外を投げる例が、型の名前と文で書かれていること・libm の控えが書かれていること

道具は別のプロセスで回す（import の前に環境変数を消して入れ直すので、同じプロセスで回すとほかのテストの環境を壊す）。
"""

import importlib
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIXTURE = ROOT / "rust" / "apps" / "web" / "tests" / "fixtures" / "forecast_pure"
FLOAT_ARGS = ("fx_daily_factor", "news_score", "llm_score", "llm_confidence", "recent_mae_pct", "recent_coverage")


def _generate() -> tuple[subprocess.CompletedProcess, str | None]:
    """リポジトリの cases.json を道具に通す（別のプロセスで）。書き出した基準の文字列も返す。"""
    with tempfile.TemporaryDirectory(prefix="web-forecast-pure-test-") as tmp:
        output = Path(tmp) / "expected.json"
        done = subprocess.run(
            [sys.executable, str(FIXTURE / "generate.py"), str(FIXTURE / "cases.json"), str(output)],
            cwd=ROOT,
            env={**os.environ, "PYTHONIOENCODING": "utf-8"},
            capture_output=True,
            encoding="utf-8",
            timeout=600,
        )
        text = output.read_text(encoding="utf-8") if output.exists() else None
    return done, text


def _plain(value):
    """基準の書き方（{"$float": …}）を、Python の値に戻す。"""
    if isinstance(value, list):
        return [_plain(item) for item in value]
    if isinstance(value, dict):
        if set(value) == {"$float"}:
            return float(value["$float"])
        return {key: _plain(item) for key, item in value.items()}
    return value


def _entry_count(entry) -> int:
    """例の文書の部品の 1 行が、基準で何行になるか（pow の $squares・$roots は道具が開く）。"""
    if isinstance(entry, dict) and "$squares" in entry:
        return entry["$squares"]["count"]
    if isinstance(entry, dict) and "$roots" in entry:
        return entry["$roots"]["upto"] - 1
    return 1


class ForecastPureFixtureTests(unittest.TestCase):
    """forecast_pure/generate.py を 2 回通して、書き出したものを確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具を 2 回だけ回して使い回す。"""
        cls.first, cls.first_text = _generate()
        cls.second, cls.second_text = _generate()
        cls.output = json.loads(cls.first_text) if cls.first_text else {}
        cls.document = json.loads((FIXTURE / "cases.json").read_text(encoding="utf-8"))
        cls.cases = {case["name"]: case for case in cls.output.get("forecast_for_metal", [])}

    def test_the_generator_succeeds_and_is_stable(self):
        """道具が最後まで回り、2 回作ってバイトまで同じであること（同じでなければ、CI の「基準」が落ち続ける）。"""
        self.assertEqual(self.first.returncode, 0, self.first.stderr)
        self.assertEqual(self.second.returncode, 0, self.second.stderr)
        self.assertEqual(self.first_text, self.second_text)

    def test_every_case_is_written_in_order(self):
        """例の名前が同じ並びで書かれ、部品の節と行の数が例の文書と合うこと。"""
        want = [case["name"] for case in self.document["forecast_for_metal"]]
        self.assertEqual([case["name"] for case in self.output["forecast_for_metal"]], want)
        self.assertEqual(list(self.output["parts"]), list(self.document["parts"]))
        for name, entries in self.document["parts"].items():
            rows = sum(_entry_count(entry) for entry in entries)
            self.assertEqual(len(self.output["parts"][name]), rows, name)

    def test_floats_are_written_as_repr_strings(self):
        """基準に JSON の小数が 1 つも無いこと（小数は全部 {"$float": repr} の文字）。"""

        def refuse(text: str) -> float:
            raise AssertionError(f"JSON の小数がそのまま書かれている: {text}")

        json.loads(self.first_text, parse_float=refuse)

    def test_the_inputs_are_written_in_full(self):
        """どの例の入力にも base の鍵が全部あり、float の引数は小数（か None）で書かれていること。"""
        keys = list(self.document["base"])
        for case in self.output["forecast_for_metal"]:
            self.assertEqual(list(case["args"]), keys, case["name"])
            for key in FLOAT_ARGS:
                value = case["args"][key]
                self.assertTrue(value is None or set(value) == {"$float"}, f"{case['name']}.{key}: {value}")
            self.assertTrue(case["args"]["history_items"] is not None, case["name"])

    def test_the_golden_cases_match_the_python_golden_test(self):
        """ForecastForMetalGoldenTests と同じ入力の 2 つの例が、そのテストの固定値と同じであること。

        そのテストは係数を patch で固定して呼ぶ。道具は環境変数を消して既定のまま呼ぶので、既定の係数が同じなら
        （FORECAST_TILT_MAX_PCT_PER_DAY は 0.15 / 100 で、0.0015 と同じ値）同じ答えになる。
        """
        services = importlib.import_module("tests.test_webapp_services")
        golden = services.ForecastForMetalGoldenTests
        track = _plain(self.cases["golden_track_record"]["result"])
        self.assertEqual(golden._flatten(track), golden.TRACK_RECORD)
        clamped = _plain(self.cases["golden_no_record_gaps_clamped"]["result"])
        self.assertEqual(golden._flatten(clamped), golden.NO_RECORD_GAPS_CLAMPED)

    def test_exceptions_are_written_by_type_and_message(self):
        """Python が例外を投げる例が、型の名前と文で書かれていること（Rust は同じ型と文を返す）。"""
        self.assertEqual(
            self.cases["horizon_0_raises"]["result"],
            {"$raise": "IndexError", "message": "list index out of range"},
        )
        self.assertEqual(
            self.cases["horizon_negative_raises"]["result"],
            {"$raise": "ValueError", "message": "math domain error"},
        )
        self.assertEqual(self.cases["tilt_effect_missing_baseline"]["result"]["$raise"], "TypeError")
        self.assertIsNone(self.cases["one_point_is_none"]["result"])

    def test_the_payload_keys_follow_python(self):
        """返す辞書の鍵が _payload の並びで書かれていること（Rust のテストは鍵の並びも比べる）。"""
        result = self.cases["base_no_record"]["result"]
        head = ["start_price_per_gram", "projected_price_per_gram", "projected_lower_per_gram"]
        self.assertEqual(list(result)[:3], head)
        self.assertEqual(list(result)[-3:], ["daily", "drivers", "driver_breakdown"])
        day = ["date", "price_per_gram", "delta_from_previous", "lower_price_per_gram", "upper_price_per_gram"]
        self.assertEqual(list(result["daily"][0]), day)
        self.assertEqual(list(result["driver_breakdown"][0]), ["label", "value_pct_per_day", "role", "detail"])

    def test_libm_witnesses_are_recorded(self):
        """libm の控え（math.log・math.exp の入りと出）が、重なり無く並べて書かれていること。"""
        lines = self.output["libm"]
        self.assertTrue(lines)
        self.assertEqual(lines, sorted(set(lines)))
        self.assertTrue(all(line.split(" ")[0] in ("log", "exp") and len(line.split(" ")) == 3 for line in lines))


class ShippedForecastPureCasesTests(unittest.TestCase):
    """リポジトリに置いた例の文書（forecast_pure/cases.json）の形のテスト。道具は回さない。"""

    @classmethod
    def setUpClass(cls) -> None:
        """例の文書を読む。"""
        cls.document = json.loads((FIXTURE / "cases.json").read_text(encoding="utf-8"))

    def test_case_names_are_unique(self):
        """例の名前が重ならないこと（Rust のテストは名前で引く。道具も重なれば止まる）。"""
        names = [case["name"] for case in self.document["forecast_for_metal"]]
        self.assertEqual(len(names), len(set(names)))
        self.assertGreaterEqual(len(names), 40)
        self.assertLessEqual(len(names), 60)

    def test_overrides_use_known_arguments(self):
        """with に書いた鍵が base にあること（書き間違いは道具が止まるが、ここで先に見つける）。"""
        for case in self.document["forecast_for_metal"]:
            self.assertLessEqual(set(case.get("with", {})), set(self.document["base"]), case["name"])

    def test_float_arguments_are_written_as_floats(self):
        """float の引数を整数で書いていないこと（整数のまま渡すと、Python の答えの型が変わる）。"""
        for case in [{"name": "base", "with": self.document["base"]}, *self.document["forecast_for_metal"]]:
            for key in FLOAT_ARGS:
                value = case.get("with", {}).get(key)
                if value is not None and not isinstance(value, dict):
                    self.assertIsInstance(value, float, f"{case['name']}.{key}")


if __name__ == "__main__":
    unittest.main()
