"""管理画面の開発者パネル（中で済むもの）の基準を作る道具（rust/apps/admin/tests/fixtures/dev_local）のテスト。

道具は CI の「基準」でしか回らず、そこで壊れても、何が壊れたかは基準の差分からしか読めない。ここでは、
リポジトリの cases.json をそのまま道具に 2 回通して、Rust のテストが頼りにする決めごと（Bot への依頼が本物の
dev_signals の規則で表に残る・キャッシュの掃除が期限切れだけを消す・時刻と置き場が決まっている・何度作っても同じ）を
確かめる。

道具は別のプロセスで回す（import の前に環境変数を消して入れ直し、webapp_admin を読み込むため。a5・a6 のテストと同じ）。
"""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIXTURES = ROOT / "rust" / "apps" / "admin" / "tests" / "fixtures"
GUILD = "900000000000000001"


def _generate(name: str) -> tuple[subprocess.CompletedProcess, str | None]:
    """その基準のリポジトリの cases.json を道具に通す（別のプロセスで）。書き出した文字列も返す（失敗なら None）。"""
    folder = FIXTURES / name
    with tempfile.TemporaryDirectory(prefix=f"admin-{name}-fixture-test-") as tmp:
        output = Path(tmp) / "expected.json"
        done = subprocess.run(
            [sys.executable, str(folder / "generate.py"), str(folder / "cases.json"), str(output)],
            cwd=ROOT,
            env={**os.environ, "PYTHONIOENCODING": "utf-8"},
            capture_output=True,
            encoding="utf-8",
            timeout=900,
        )
        text = output.read_text(encoding="utf-8") if output.exists() else None
    return done, text


def _iso(seconds: float) -> str:
    """dev.py の datetime.now(timezone.utc).isoformat() と同じ書き方（その時刻の UTC）。"""
    return datetime.fromtimestamp(seconds, timezone.utc).isoformat()


class DevLocalFixtureTests(unittest.TestCase):
    """開発者パネル（中で済むもの）の基準（fixtures/dev_local）の道具。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具は重い（app.py を読み込み、偽物と置き場を例ごとに立てる）ので、2 回だけ回して使い回す。"""
        cls.first, cls.first_text = _generate("dev_local")
        cls.second, cls.second_text = _generate("dev_local")
        cls.output = json.loads(cls.first_text) if cls.first_text else {}
        cls.document = json.loads((FIXTURES / "dev_local" / "cases.json").read_text(encoding="utf-8"))

    def _steps(self, name: str) -> list[dict]:
        """その名前の例の要求の控え。"""
        found = [case for case in self.output.get("cases", []) if case["name"] == name]
        self.assertEqual(len(found), 1, name)
        return found[0]["steps"]

    def test_the_generator_succeeds_and_is_stable(self):
        """道具が最後まで回り、2 回作ってバイトまで同じであること。

        回らなければ CI の「基準」は expected.json を作れない。同じにならなければ（時刻・ID・ファイルの更新時刻・
        偽物の口・依頼の番号が答えに出る）、作り直すたびに基準の差分が出て CI が落ち続ける。
        """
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

    def test_same_task_collapses_into_one_row(self):
        """定期の処理の依頼は用途ごとに 1 行に畳まれ（中身だけ新しい時刻になり）、番号は最初のままであること。"""
        steps = self._steps("signal_tasks")
        rows = steps[-1]["signals"]
        tasks = ["news_feeds", "sticky", "djaudio_cache", "earthquake_reconnect", "user_state_repair"]
        self.assertEqual([row[1] for row in rows], tasks)
        second_post = steps[1]
        payload = json.dumps({"task": "news_feeds", "created_at": _iso(second_post["now"])}, ensure_ascii=False)
        self.assertEqual(rows[0], [1, "news_feeds", "news_feeds", payload])
        self.assertEqual(second_post["response"]["json"]["pending_signals"], ["news_feeds"])

    def test_test_notifications_stay_apart_per_guild(self):
        """通知のテストは 1 回ごとに別の行（畳む鍵は無し）で、中身に対象のサーバーと時刻が入ること。"""
        steps = self._steps("test_notify_kinds")
        rows = steps[-1]["signals"]
        self.assertEqual(len(rows), 7)
        self.assertEqual([row[2] for row in rows], [None] * 7)
        self.assertEqual(rows[0][1], "test_welcome")
        payload = json.dumps(
            {"guild_id": int(GUILD), "channel_id": None, "created_at": _iso(steps[0]["now"])}, ensure_ascii=False
        )
        self.assertEqual(rows[0][3], payload)
        vc = json.loads(rows[2][3])
        self.assertEqual(vc["channel_id"], 800000000000000001)

    def test_earthquake_replay_without_a_guild_goes_to_every_server(self):
        """サーバーを選ばない地震のリプレイは、全サーバー宛として 1 行置かれること（サーバーごとの行）。"""
        step = self._steps("eq_replay_targets")[0]
        message = step["response"]["json"]["message"]
        self.assertEqual(
            message, "地震速報をリプレイキューに追加しました（送信先: 全サーバー）。数十秒以内に通知が送信されます。"
        )
        row = step["signals"][0]
        self.assertEqual((row[1], row[2]), ("eq_replay", None))
        payload = json.loads(row[3])
        self.assertIsNone(payload["guild_id"])
        self.assertIsNone(payload["channel_id"])
        self.assertIn("hypocenter", payload["event"]["earthquake"])

    def test_purge_removes_only_expired_entries(self):
        """掃除は、期限を過ぎた登録（token のあるもの）と、5 分より古い書きかけの一時ファイルだけを消すこと。

        期限が「いま」と同じ・token が無い・JSON でない・書きかけが 5 分ちょうど以下のものは残る。token が数のものは、
        その印のファイル（77.mp3）が消え、登録の JSON（p7.json）は残る。
        """
        step = self._steps("cache_purge")[0]
        self.assertEqual(
            step["cache"],
            ["edge.json.tmp", "new.json.tmp", "p2.json", "p2.mp3", "p3.json", "p4.json", "p6.json", "p7.json"],
        )

    def test_a_broken_entry_stops_the_whole_purge(self):
        """期限が null・辞書でない・UTF-8 でない登録があると、Python は拾わない例外（500）で止まること。"""
        for name in ("cache_purge_meta_not_dict", "cache_purge_expires_null", "cache_purge_not_utf8"):
            step = self._steps(name)[0]
            self.assertEqual(step["response"]["status"], 500, name)
            self.assertEqual(len(step["cache"]), 1, name)

    def test_secrets_are_masked_in_the_overview(self):
        """環境変数の一覧は、秘密の値を先頭 4 文字と * だけにし、全部の値が本文に出ないこと。"""
        step = self._steps("overview_full")[1]
        body = step["response"]["body"]
        token = self.output["import_env"]["DISCORD_BOT_TOKEN"]
        self.assertNotIn(token, body)
        rows = {row["key"]: row for row in step["response"]["json"]["env_rows"]}
        self.assertEqual(rows["DISCORD_BOT_TOKEN"]["value"], token[:4] + "*" * 20)
        self.assertEqual(rows["DISCORD_BOT_TOKEN"]["status"], "set")
        self.assertTrue(rows["DISCORD_BOT_TOKEN"]["secret"])
        self.assertEqual(rows["USER_STATE_POSTGRES_PASSWORD"]["value"], "abcd*")

    def test_guilds_are_sorted_by_lowercase_name(self):
        """Bot の参加サーバーは名前の小文字の順（同じ名前は元の並び）。名前が空なら Unknown。"""
        step = self._steps("overview_full")[1]
        guilds = step["response"]["json"]["guilds"]
        ids = [guild["id"] for guild in guilds]
        self.assertEqual(ids, ["3", GUILD, "None", "900000000000000002", "4"])
        self.assertEqual(guilds[0]["name"], "Unknown")
        self.assertEqual(step["response"]["json"]["pending_signals"], ["news_feeds"])

    def test_the_log_path_is_fixed(self):
        """答えにログのパスが出るので、置き場は決まった場所（Rust のテストも同じ場所に置く）であること。"""
        self.assertEqual(self.output["log_dir"], "/tmp/sycs-admin-a8-dev-local/logs")
        step = self._steps("logs_text_fallback")[0]
        self.assertEqual(step["response"]["json"]["path"], "/tmp/sycs-admin-a8-dev-local/logs/admin.log")
        self.assertFalse(step["response"]["json"]["structured"])

    def test_the_import_replaces_the_whole_guild(self):
        """設定の取り込みは丸ごと置き換え（差分ではない）で、版番号が上がること。"""
        before, after = self._steps("settings_import")[0:2]
        self.assertGreater(before["version"], 0)
        replaced = after["response"]["json"]["settings"]
        self.assertNotIn("sticky_messages", replaced)
        self.assertEqual(replaced["log_level"], "DEBUG")


if __name__ == "__main__":
    unittest.main()
