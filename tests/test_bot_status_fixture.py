"""Bot のステータス欄の基準を作る道具（rust/apps/bot/tests/fixtures/status_text/。B12）のテスト。

道具は CI の「基準」でしか回らず、そこで壊れても、何が壊れたかは基準の差分からしか読めない。ここでは、リポジトリの
cases.json のまま道具を 2 回通し、次を確かめる:

- 最後まで回り、2 回作ってバイトまで同じこと（置き場の名前などが答えに出ていないか）
- 全部の例が同じ並びで書かれること（Rust のテストは並びで突き合わせる）
- 本物の _format_status_text と discord.py が使われていること（読んだコードから決まる答え）
- 偽物の /proc が本物の psutil に効いていて、差の起点が import したときと同じに作られていること
- 例の文書が崩れていれば止まること

道具は別のプロセスで回す（psutil の PROCFS_PATH と差の起点を書き換え、events を読み込むので、同じプロセスで回すと
ほかのテストが測る値を壊す）。
"""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIXTURE = ROOT / "rust" / "apps" / "bot" / "tests" / "fixtures" / "status_text"
GENERATOR = FIXTURE / "generate.py"
SHIPPED_CASES = FIXTURE / "cases.json"


def _generate(cases: Path) -> tuple[subprocess.CompletedProcess, str | None]:
    """例の文書を道具に通す（別のプロセスで）。書き出した基準の文字列も返す（失敗なら None）。"""
    with tempfile.TemporaryDirectory(prefix="bot-status-fixture-test-") as tmp:
        output = Path(tmp) / "expected.json"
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


class StatusTextFixtureTests(unittest.TestCase):
    """status_text/generate.py を、リポジトリの cases.json のまま 2 回通して確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具を 2 回回す（2 回目は、同じものを作るかを見るため）。"""
        cls.first, cls.first_text = _generate(SHIPPED_CASES)
        cls.second, cls.second_text = _generate(SHIPPED_CASES)
        cls.output = json.loads(cls.first_text) if cls.first_text else {}
        cls.document = json.loads(SHIPPED_CASES.read_text(encoding="utf-8"))

    def _text(self, name: str) -> dict:
        """その名前の texts の答え。"""
        found = [case for case in self.output.get("texts", []) if case["name"] == name]
        self.assertEqual(len(found), 1, name)
        return found[0]

    def _steps(self, name: str) -> list:
        """その名前の cpu_sequences の手順の答え。"""
        found = [case for case in self.output.get("cpu_sequences", []) if case["name"] == name]
        self.assertEqual(len(found), 1, name)
        return found[0]["steps"]

    def test_the_generator_succeeds_and_is_stable(self):
        """道具が最後まで回り、2 回作ってバイトまで同じであること。"""
        self.assertEqual(self.first.returncode, 0, self.first.stderr)
        self.assertEqual(self.second.returncode, 0, self.second.stderr)
        self.assertEqual(self.first_text, self.second_text)

    def test_every_case_is_written_in_order(self):
        """2 つの節の全部の例が、同じ並びで書かれること（手順の数も同じ）。"""
        for section in ("texts", "cpu_sequences"):
            want = [case["name"] for case in self.document[section]]
            got = [case["name"] for case in self.output[section]]
            self.assertEqual(got, want, section)
        for sequence in self.document["cpu_sequences"]:
            self.assertEqual(len(self._steps(sequence["name"])), len(sequence["steps"]), sequence["name"])

    def test_texts_come_from_the_real_function(self):
        """_format_status_text の答え（Ping は 1000 倍して丸める・有限でなければ N/A・CPU と MEM は str()）。"""
        self.assertEqual(self._text("typical")["text"], "Ping: 123ms | CPU: 4.2% | MEM: 37.1%")
        self.assertEqual(self._text("python_unit_test")["text"], "Ping: 50ms | CPU: 1.0% | MEM: 2.0%")
        for name in ("latency_inf", "latency_negative_inf", "latency_nan", "latency_none"):
            self.assertEqual(self._text(name)["text"], "Ping: N/A | CPU: 4.2% | MEM: 37.1%", name)
        self.assertEqual(self._text("latency_int")["text"], "Ping: 2000ms | CPU: 12.3% | MEM: 45.6%")
        self.assertEqual(self._text("cpu_mem_int")["text"], "Ping: 42ms | CPU: 5% | MEM: 100%")
        self.assertEqual(self._text("overflows"), {"name": "overflows", "error": "OverflowError"})

    def test_the_payload_is_what_discord_py_sends(self):
        """discord.py が送る op 3（status は online・since は 0.0・活動は Game の 5 つの項目）。"""
        payload = json.loads(self._text("python_unit_test")["payload"])
        self.assertEqual(payload["op"], 3)
        self.assertEqual(list(payload["d"]), ["activities", "afk", "since", "status"])
        self.assertEqual((payload["d"]["afk"], payload["d"]["since"], payload["d"]["status"]), (False, 0.0, "online"))
        activity = payload["d"]["activities"][0]
        self.assertEqual(list(activity), ["type", "name", "timestamps", "platform", "assets"])
        self.assertEqual(activity["name"], "Ping: 50ms | CPU: 1.0% | MEM: 2.0%")
        self.assertIn('"since":0.0,', self._text("python_unit_test")["payload"])

    def test_sequences_use_the_fake_proc(self):
        """偽物の /proc を読み、差の起点は import したときの stat（読めなかった手順では前のまま）であること。"""
        steps = self._steps("baseline_at_import")
        self.assertEqual(
            [step["cpu_percent"] for step in steps],
            [
                {"value": "50.0"},
                {"value": "0.0"},
                {"error": "FileNotFoundError"},
                {"value": "100.0"},
                {"value": "0.0"},
            ],
        )
        self.assertEqual(steps[0]["memory_percent"], {"value": "37.1"})
        self.assertEqual(steps[3]["memory_percent"], {"error": "FileNotFoundError"})
        no_baseline = self._steps("no_baseline")
        self.assertEqual([step["cpu_percent"] for step in no_baseline], [{"value": "0.0"}, {"value": "20.0"}])
        failed_first = self._steps("first_read_fails_without_baseline")
        self.assertEqual(
            [step["cpu_percent"] for step in failed_first],
            [{"error": "FileNotFoundError"}, {"value": "0.0"}, {"value": "66.7"}],
        )

    def test_a_broken_document_stops_the_generator(self):
        """名前が重なる例の文書では、道具が 0 以外で止まること（基準を黙って作らない）。"""
        document = json.loads(SHIPPED_CASES.read_text(encoding="utf-8"))
        document["texts"].append(dict(document["texts"][0]))
        with tempfile.TemporaryDirectory(prefix="bot-status-fixture-broken-") as tmp:
            cases = Path(tmp) / "cases.json"
            cases.write_text(json.dumps(document, ensure_ascii=False), encoding="utf-8")
            done, text = _generate(cases)
        self.assertNotEqual(done.returncode, 0)
        self.assertIsNone(text)


if __name__ == "__main__":
    unittest.main()
