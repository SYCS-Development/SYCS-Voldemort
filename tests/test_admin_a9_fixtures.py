"""管理画面の開発者パネル（外へ出るもの）の基準を作る道具（rust/apps/admin/tests/fixtures/dev_remote）のテスト。

道具は CI の「基準」でしか回らず、そこで壊れても、何が壊れたかは基準の差分からしか読めない。ここでは、
リポジトリの cases.json をそのまま道具に 2 回通して、Rust のテストが頼りにする決めごと（外へ出る要求が 1 つの偽物に
届いて控えられる・Groq は本物の SDK で偽物に届く・要約とチャンネルの一覧は使い回される・何度作っても同じ）を
確かめる。

道具は別のプロセスで回す（import の前に環境変数を消して入れ直し、webapp_admin を読み込むため。a5・a8 のテストと同じ）。
"""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FOLDER = ROOT / "rust" / "apps" / "admin" / "tests" / "fixtures" / "dev_remote"
CHANNEL = "800000000000000001"
GROQ_PATH = "/openai/v1/chat/completions"


def _generate() -> tuple[subprocess.CompletedProcess, str | None]:
    """リポジトリの cases.json を道具に通す（別のプロセスで）。書き出した文字列も返す（失敗なら None）。"""
    with tempfile.TemporaryDirectory(prefix="admin-dev-remote-fixture-test-") as tmp:
        output = Path(tmp) / "expected.json"
        done = subprocess.run(
            [sys.executable, str(FOLDER / "generate.py"), str(FOLDER / "cases.json"), str(output)],
            cwd=ROOT,
            env={**os.environ, "PYTHONIOENCODING": "utf-8"},
            capture_output=True,
            encoding="utf-8",
            timeout=900,
        )
        text = output.read_text(encoding="utf-8") if output.exists() else None
    return done, text


class DevRemoteFixtureTests(unittest.TestCase):
    """開発者パネル（外へ出るもの）の基準（fixtures/dev_remote）の道具。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具は重い（app.py を読み込み、例ごとに偽物と TestClient を作る）ので、2 回だけ回して使い回す。"""
        cls.first, cls.first_text = _generate()
        cls.second, cls.second_text = _generate()
        cls.output = json.loads(cls.first_text) if cls.first_text else {}
        cls.document = json.loads((FOLDER / "cases.json").read_text(encoding="utf-8"))

    def _steps(self, name: str) -> list[dict]:
        """その名前の例の要求の控え。"""
        found = [case for case in self.output.get("cases", []) if case["name"] == name]
        self.assertEqual(len(found), 1, name)
        return found[0]["steps"]

    @staticmethod
    def _paths(step: dict) -> list[str]:
        """その要求で偽物に届いたもの（メソッドとパス。並べ直したもの）。"""
        return sorted(f"{item['method']} {item['path']}" for item in step["fake"])

    def test_the_generator_succeeds_and_is_stable(self):
        """道具が最後まで回り、2 回作ってバイトまで同じであること（偽物の口の番号などが答えに出ないこと）。"""
        self.assertEqual(self.first.returncode, 0, self.first.stderr)
        self.assertEqual(self.second.returncode, 0, self.second.stderr)
        self.assertEqual(self.first_text, self.second_text)

    def test_every_case_is_written_in_order(self):
        """例の文書の全部の例が、同じ並びで、要求の数（repeat を開いたもの）も同じに書かれること。"""
        want = []
        for case in self.document["cases"]:
            count = sum(int(step.get("repeat", 1)) for step in case["steps"])
            want.append((case["name"], count))
        got = [(case["name"], len(case["steps"])) for case in self.output["cases"]]
        self.assertEqual(got, want)

    def test_the_news_goes_through_rss_groq_and_discord(self):
        """ニュースの即時送信は、RSS・本物の groq SDK の要求・Discord への送信が 1 つの偽物に届くこと。

        Embed には要約・日本時間の日付・配信元が載る。
        """
        step = self._steps("news_send_ok")[0]
        self.assertEqual(step["response"]["status"], 200)
        paths = self._paths(step)
        self.assertIn(f"POST {GROQ_PATH}", paths)
        self.assertIn(f"POST /channels/{CHANNEL}/messages", paths)
        self.assertTrue(any(path.startswith("GET /rss/search?q=AI%20") for path in paths), paths)
        groq = next(item for item in step["fake"] if item["path"] == GROQ_PATH)
        self.assertEqual(groq["authorization"], "Bearer " + self.document["groq_key"])
        request = json.loads(groq["body"])
        self.assertEqual(request["model"], self.output["summary_model"])
        self.assertIn("タイトル: 半導体の新工場が完成", request["messages"][1]["content"])
        sent = next(item for item in step["fake"] if item["method"] == "POST" and item["path"] != GROQ_PATH)
        embed = json.loads(sent["body"])["embeds"][0]
        self.assertEqual(embed["fields"][0]["value"], "熊本の新工場が稼働を始めた。\n\n量産は 来年から。")
        self.assertEqual(embed["footer"]["text"], "2026年11月27日 10:23")
        self.assertEqual(embed["author"]["name"], "日本経済新聞")

    def test_the_summary_is_reused_within_a_case(self):
        """同じ記事の 2 回目の送信は、要約を使い回して Groq を呼ばないこと（RSS はまた取る）。"""
        first, second = self._steps("news_send_summary_is_reused")
        self.assertIn(f"POST {GROQ_PATH}", self._paths(first))
        self.assertNotIn(f"POST {GROQ_PATH}", self._paths(second))
        self.assertTrue(any(path.startswith("GET /rss/search") for path in self._paths(second)))

    def test_channels_are_reused_for_a_minute(self):
        """チャンネルの一覧は 60 秒のあいだ使い回し、60 秒ちょうどで取り直すこと。"""
        steps = self._steps("channels_are_reused")
        self.assertEqual([len(step["fake"]) for step in steps], [1, 0, 1])
        names = [channel["name"] for channel in steps[0]["response"]["json"]["channels"]]
        self.assertEqual(names[:3], ["", "announcements", "false の種類"])

    def test_the_quake_history_is_asked_with_the_limit(self):
        """地震の一覧は codes=551 と limit を付けて取り、震度の名前と電文が答えに載ること。"""
        step = self._steps("earthquakes_default_limit")[0]
        self.assertEqual(self._paths(step), ["GET /v2/history?codes=551&limit=5"])
        events = step["response"]["json"]["events"]
        self.assertEqual(len(events), 7)
        self.assertEqual(events[0]["scale_label"], "震度4強")
        self.assertEqual(events[2]["scale_label"], "震度3")
        self.assertEqual(events[1]["place"], "不明")
        self.assertIsNone(step["response"]["json"]["error"])
        limits = self._steps("earthquakes_limits")
        self.assertEqual(self._paths(limits[2]), ["GET /v2/history?codes=551&limit=3"])

    def test_fullwidth_ids_are_sent_percent_encoded(self):
        """全角の数字の ID は、aiohttp が %XX にして送ること（Rust も同じ形で送る）。"""
        step = self._steps("user_lookup_variants")[3]
        self.assertEqual(self._paths(step), ["GET /users/%EF%BC%91%EF%BC%92%EF%BC%93"])
        self.assertEqual(step["response"]["json"]["created_at"], "2015/01/01 09:00:00")

    def test_sending_strips_and_normalizes_the_text(self):
        """送る文は NUL を落とし、改行を \\n にそろえ、前後の空白を落としてから送ること。"""
        step = self._steps("send_message_ok")[0]
        sent = step["fake"][0]
        self.assertEqual(json.loads(sent["body"]), {"content": "こんにちは\nworld!"})
        self.assertEqual(sent["content_type"], "application/json")
        self.assertEqual(sent["authorization"], "Bot " + self.document["discord"]["bot_token"])


if __name__ == "__main__":
    unittest.main()
