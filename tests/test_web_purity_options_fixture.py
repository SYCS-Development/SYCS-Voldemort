"""Web の純度の一覧と /health の基準を作る道具（rust/apps/web/tests/fixtures/purity_options/）のテスト。

道具は CI の「基準」でしか回らない。ここでは小さな例の文書を道具に通して、Rust のテストが頼りにする決めごと
（道具の既定に重ねた環境変数が効いて基準の env にも書かれる・純度の一覧が config.METAL_COMMANDS の形で出る・
www. への付け替えが記録される・何度作っても同じ）を確かめる。リポジトリに置いた例の文書の形も確かめる。

道具は別のプロセスで回す（tests/test_web_fixture_harness.py と同じ理由。道具は環境変数を消して入れ直し、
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
FIXTURE = ROOT / "rust" / "apps" / "web" / "tests" / "fixtures" / "purity_options"
GENERATOR = FIXTURE / "generate.py"
SHIPPED_CASES = FIXTURE / "cases.json"

DOCUMENT = {
    "now": "2026-11-28T10:00:00+09:00",
    "library": {},
    "cases": [
        {"name": "options", "requests": [{"method": "GET", "target": "/api/purity/options", "expect_status": 200}]},
        {
            "name": "www",
            "requests": [{"method": "GET", "target": "/api/purity/options?a=1", "headers": {"host": "example.com"}}],
        },
        {
            "name": "wildcard",
            "requests": [{"method": "GET", "target": "/api/purity/options", "headers": {"host": "a.wild.example"}}],
        },
    ],
}


def _generate(document: dict) -> tuple[subprocess.CompletedProcess, str | None]:
    """例の文書を道具に通す（別のプロセスで）。書き出した基準の文字列も返す（失敗なら None）。"""
    with tempfile.TemporaryDirectory(prefix="web-purity-fixture-test-") as tmp:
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


class PurityOptionsFixtureTests(unittest.TestCase):
    """小さな例の文書を 2 回道具に通し、書き出したものを確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具は重い（webapp/app.py を読み込む）ので、2 回だけ回す。"""
        cls.first, cls.first_text = _generate(DOCUMENT)
        cls.second, cls.second_text = _generate(DOCUMENT)
        cls.output = json.loads(cls.first_text) if cls.first_text else {}
        cls.cases = {case["name"]: case for case in cls.output.get("cases", [])}

    def _response(self, name: str) -> dict:
        """その例の最初の応答。"""
        return self.cases[name]["steps"][0]["response"]

    def test_the_generator_succeeds(self):
        """道具が最後まで回ること（回らなければ、Rust のテストは比べる相手を持てない）。"""
        self.assertEqual(self.first.returncode, 0, self.first.stderr)
        self.assertEqual(sorted(self.cases), ["options", "wildcard", "www"])

    def test_the_extra_environment_is_applied_and_recorded(self):
        """重ねた環境変数（許すホストの *. と www.・CF を信じる）が Web に効き、基準の env にも書かれること。

        Rust のテストは基準の env から設定を組むので、書かれていないと Rust だけ既定の許すホストで答えてしまう。
        """
        env = self.output["env"]
        self.assertIn("*.wild.example", env["ALLOWED_HOSTS"].split(","))
        self.assertIn("www.example.com", env["ALLOWED_HOSTS"].split(","))
        self.assertEqual(env["TRUST_CF_HEADERS"], "true")
        self.assertEqual(self._response("wildcard")["status"], 200)

    def test_the_payload_follows_metal_commands(self):
        """純度の一覧が config.METAL_COMMANDS の並びと形（表示名・純度の名前と float の割合）で出ること。"""
        payload = self._response("options")["json"]
        self.assertEqual(list(payload["metals"]), ["gold", "silver", "platinum"])
        gold = payload["metals"]["gold"]
        self.assertEqual(gold["display_name"], "金")
        self.assertEqual(gold["purity"][1], {"grade": "22K", "ratio": 0.9167})
        self.assertIn('"ratio":1.0', self._response("options")["body"])

    def test_the_www_redirect_is_recorded(self):
        """許すホストに www. の形があれば、www. を付けた URL への 307 が記録されること（付け替えは追わない）。"""
        response = self._response("www")
        self.assertEqual(response["status"], 307)
        location = dict(response["headers"])["location"]
        self.assertEqual(location, "http://www.example.com/api/purity/options?a=1")

    def test_two_runs_write_the_same_bytes(self):
        """同じ文書から、2 回とも同じ基準ができること（揺れると CI の「基準」が毎回差分を出す）。"""
        self.assertEqual(self.second.returncode, 0, self.second.stderr)
        self.assertEqual(self.first_text, self.second_text)


class ShippedPurityCasesTests(unittest.TestCase):
    """リポジトリに置いた例の文書（purity_options/cases.json）の形のテスト。道具は回さない。"""

    @classmethod
    def setUpClass(cls) -> None:
        """例の文書を読む。"""
        cls.document = json.loads(SHIPPED_CASES.read_text(encoding="utf-8"))

    def test_case_names_are_unique(self):
        """例の名前が重ならないこと（Rust のテストは名前で引く。道具も重なれば止まる）。"""
        names = [case["name"] for case in self.document["cases"]]
        self.assertEqual(len(names), len(set(names)))

    def test_every_request_is_complete(self):
        """要求ごとに method と target（/ から始まる）があり、repeat と expect_status は整数であること。"""
        for case in self.document["cases"]:
            self.assertTrue(case["requests"], case["name"])
            for request in case["requests"]:
                self.assertIn(request["method"], {"GET", "HEAD", "POST", "OPTIONS"}, case["name"])
                self.assertTrue(request["target"].startswith("/"), case["name"])
                self.assertGreaterEqual(int(request.get("repeat", 1)), 1, case["name"])
                self.assertIsInstance(request.get("expect_status", 0), int, case["name"])
                self.assertNotIn("json", request, "本文つきの要求は Rust のテストがまだ組み直せない")
                self.assertNotIn("content", request, "本文つきの要求は Rust のテストがまだ組み直せない")

    def test_no_case_reads_the_database(self):
        """この 2 つの経路は DB を読まないので、例に service を書かないこと。"""
        for case in self.document["cases"]:
            self.assertNotIn("service", case, case["name"])


if __name__ == "__main__":
    unittest.main()
