"""Web の値段の履歴の基準を作る道具（rust/apps/web/tests/fixtures/prices_history/）のテスト。

道具は CI の「基準」でしか回らない。ここでは小さな例の文書を道具に通して、Rust のテストが頼りにする決めごと
（load_history の呼び出しに日数と end_date が引数ごと記録される・2 回目はキャッシュから返って呼び出しが無い・
任意の範囲の答えの形・何度作っても同じ）を確かめる。リポジトリに置いた例の文書の形も確かめる。

道具は別のプロセスで回す（tests/test_web_purity_options_fixture.py と同じ理由。道具は環境変数を消して入れ直し、
webapp/app.py を読み込むので、同じプロセスで回すとほかのテストの環境を壊す）。
"""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIXTURE = ROOT / "rust" / "apps" / "web" / "tests" / "fixtures" / "prices_history"
GENERATOR = FIXTURE / "generate.py"
SHIPPED_CASES = FIXTURE / "cases.json"
SERVICE_NAMES = {"load_history", "load_latest_rows", "load_earliest_snapshot_date"}
# webapp/app.py の price_history が答えに書く鍵（この並び）。
PAYLOAD_KEYS = [
    "timezone",
    "snapshot_policy",
    "range_start",
    "range_end",
    "days",
    "all_time",
    "custom_range",
    "metals",
    "latest",
]

ROWS = {
    "gold": {
        "$row": {
            "snapshot_date": {"$date": "2026-11-27"},
            "price_per_gram": {"$decimal": "21345.6789"},
            "delta_from_previous": {"$decimal": "-123.4500"},
        }
    }
}
HISTORY = {"gold": [{"date": "2026-11-27", "price_per_gram": 21345.6789, "delta_from_previous": None}]}
SERVICE = {"load_history": HISTORY, "load_latest_rows": ROWS, "load_earliest_snapshot_date": None}
DOCUMENT = {
    "now": "2026-11-28T00:30:00+09:00",
    "library": {},
    "cases": [
        {
            "name": "default",
            "service": SERVICE,
            "requests": [{"method": "GET", "target": "/api/prices/history", "repeat": 2, "expect_status": 200}],
        },
        {
            "name": "custom",
            "service": SERVICE,
            "requests": [{"method": "GET", "target": "/api/prices/history?start=2026-11-01&end=2026-11-20"}],
        },
    ],
}


def _generate(document: dict) -> tuple[subprocess.CompletedProcess, str | None]:
    """例の文書を道具に通す（別のプロセスで）。書き出した基準の文字列も返す（失敗なら None）。"""
    with tempfile.TemporaryDirectory(prefix="web-history-fixture-test-") as tmp:
        cases = Path(tmp) / "cases.json"
        output = Path(tmp) / "expected.json"
        cases.write_text(json.dumps(document, ensure_ascii=False), encoding="utf-8")
        done = subprocess.run(
            [sys.executable, str(GENERATOR), str(cases), str(output)],
            cwd=ROOT,
            env={**os.environ, "PYTHONIOENCODING": "utf-8"},
            capture_output=True,
            encoding="utf-8",
            timeout=300,
        )
        text = output.read_text(encoding="utf-8") if output.exists() else None
    return done, text


class PricesHistoryFixtureTests(unittest.TestCase):
    """小さな例の文書を 2 回道具に通し、書き出したものを確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具は重い（webapp/app.py を読み込む）ので、2 回だけ回す。"""
        cls.first, cls.first_text = _generate(DOCUMENT)
        cls.second, cls.second_text = _generate(DOCUMENT)
        cls.output = json.loads(cls.first_text) if cls.first_text else {}
        cls.cases = {case["name"]: case for case in cls.output.get("cases", [])}

    def test_the_generator_succeeds(self):
        """道具が最後まで回ること（回らなければ、Rust のテストは比べる相手を持てない）。"""
        self.assertEqual(self.first.returncode, 0, self.first.stderr)
        self.assertEqual(sorted(self.cases), ["custom", "default"])

    def test_history_calls_record_days_and_end_date(self):
        """load_history は日数と end_date（JST の今日）を引数ごと記録し、最新の値段はそのあとに読むこと。

        Rust のテストは呼び出しを引数まで比べるので、記録の形（セッションの印・$date）が変わると全部の例が食い違う。
        """
        calls = self.cases["default"]["steps"][0]["calls"]
        session = {"$session": True}
        history = {"fn": "load_history", "args": [session, 365], "kwargs": {"end_date": {"$date": "2026-11-28"}}}
        latest = {"fn": "load_latest_rows", "args": [session], "kwargs": {}}
        self.assertEqual(calls, [history, latest])

    def test_the_second_request_is_cached(self):
        """同じ問い合わせの 2 回目は置き場を読まず、同じ本文を返すこと。"""
        first, second = self.cases["default"]["steps"]
        self.assertEqual(second["calls"], [])
        self.assertEqual(second["response"]["body"], first["response"]["body"])

    def test_the_payload_has_the_python_shape(self):
        """答えの鍵の並びと、任意の範囲の値（始め・終わり・日数・custom_range）が Python のとおりであること。"""
        payload = self.cases["custom"]["steps"][0]["response"]["json"]
        self.assertEqual(list(payload), PAYLOAD_KEYS)
        got = (payload["range_start"], payload["range_end"], payload["days"])
        self.assertEqual(got, ("2026-11-01", "2026-11-20", 20))
        self.assertTrue(payload["custom_range"])
        self.assertEqual(payload["latest"]["gold"]["price_per_gram"], 21345.6789)
        self.assertIsNone(payload["latest"]["silver"]["date"])

    def test_two_runs_write_the_same_bytes(self):
        """同じ文書から、2 回とも同じ基準ができること（揺れると CI の「基準」が毎回差分を出す）。"""
        self.assertEqual(self.second.returncode, 0, self.second.stderr)
        self.assertEqual(self.first_text, self.second_text)


class ShippedHistoryCasesTests(unittest.TestCase):
    """リポジトリに置いた例の文書（prices_history/cases.json）の形のテスト。道具は回さない。"""

    @classmethod
    def setUpClass(cls) -> None:
        """例の文書を読む。"""
        cls.document = json.loads(SHIPPED_CASES.read_text(encoding="utf-8"))

    def test_case_names_are_unique(self):
        """例の名前が重ならないこと（Rust のテストは名前で引く。道具も重なれば止まる）。"""
        names = [case["name"] for case in self.document["cases"]]
        self.assertEqual(len(names), len(set(names)))

    def test_every_request_is_complete(self):
        """要求ごとに method と target（履歴の経路）があり、本文を持たず、1 つの例の要求が回数の制限を超えないこと。

        基準の env の既定の枠は 8 回／60 秒。超えるのは、429 を確かめる例だけ（最後の 1 回が 429）。
        """
        for case in self.document["cases"]:
            count = 0
            for request in case["requests"]:
                self.assertIn(request["method"], {"GET", "HEAD", "POST"}, case["name"])
                self.assertTrue(request["target"].startswith("/api/prices/"), case["name"])
                self.assertNotIn("json", request, case["name"])
                self.assertNotIn("content", request, case["name"])
                count += int(request.get("repeat", 1))
            if count > 8:
                self.assertEqual(case["requests"][-1].get("expect_status"), 429, case["name"])
                self.assertEqual(count, 9, case["name"])

    def test_every_case_fakes_all_three_readers(self):
        """どの例も 3 つの読む関数を全部書くこと（書き漏らすと、Python の読み方の見立てが外れたときに道具が止まる）。"""
        for case in self.document["cases"]:
            self.assertEqual(set(case["service"]), SERVICE_NAMES, case["name"])

    def test_history_prices_are_floats(self):
        """例の履歴の値段と前日差は小数か null で書くこと（本物の load_history は float を返す）。"""
        histories = [self.document["library"]["history"], self.document["library"]["empty_history"]]
        for case in self.document["cases"]:
            extra = case["service"]["load_history"].get("with")
            if extra:
                histories.append(extra)
        for history in histories:
            for points in history.values():
                for point in points:
                    self.assertIsInstance(point["price_per_gram"], float, point)
                    self.assertIsInstance(point["delta_from_previous"], (float, type(None)), point)


if __name__ == "__main__":
    unittest.main()
