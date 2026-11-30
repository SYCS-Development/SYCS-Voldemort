"""Bot の通知テストの基準を作る道具（rust/apps/bot/tests/fixtures/dev_test_notify/。B13-signals）のテスト。

道具は CI の「基準」でしか回らず、そこで壊れても、何が壊れたかは基準の差分からしか読めない。ここでは、リポジトリの
cases.json のまま道具を 2 回通し、次を確かめる:

- 最後まで回り、2 回作ってバイトまで同じこと（置き場の名前などが答えに出ていないか）
- 全部の例が同じ並びで書かれること（Rust のテストは並びで突き合わせる）
- 本物の services/dev_test_notify.py と discord.py が使われていること（読んだコードから決まる答え）
- 設定の鍵が Postgres の jsonb と同じ並びに直されていること（「最初のチャンネル」が Rust とそろう）
- 例の文書が崩れていれば止まること

道具は別のプロセスで回す（settings_store・tts_service などのモジュールの状態を書き換えるので、同じプロセスで回すと
ほかのテストを壊す）。
"""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIXTURE = ROOT / "rust" / "apps" / "bot" / "tests" / "fixtures" / "dev_test_notify"
GENERATOR = FIXTURE / "generate.py"
SHIPPED_CASES = FIXTURE / "cases.json"


def _generate(cases: Path) -> tuple[subprocess.CompletedProcess, str | None]:
    """例の文書を道具に通す（別のプロセスで）。書き出した基準の文字列も返す（失敗なら None）。"""
    with tempfile.TemporaryDirectory(prefix="bot-dev-test-notify-fixture-test-") as tmp:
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


class DevTestNotifyFixtureTests(unittest.TestCase):
    """dev_test_notify/generate.py を、リポジトリの cases.json のまま 2 回通して確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具を 2 回回す（2 回目は、同じものを作るかを見るため）。"""
        cls.first, cls.first_text = _generate(SHIPPED_CASES)
        cls.second, cls.second_text = _generate(SHIPPED_CASES)
        cls.output = json.loads(cls.first_text) if cls.first_text else {}
        cls.document = json.loads(SHIPPED_CASES.read_text(encoding="utf-8"))

    def _case(self, name: str) -> dict:
        """その名前の例の答え。"""
        found = [case for case in self.output.get("cases", []) if case["name"] == name]
        self.assertEqual(len(found), 1, name)
        return found[0]

    def test_the_generator_succeeds_and_is_stable(self):
        """道具が最後まで回り、2 回作ってバイトまで同じであること。"""
        self.assertEqual(self.first.returncode, 0, self.first.stderr)
        self.assertEqual(self.second.returncode, 0, self.second.stderr)
        self.assertEqual(self.first_text, self.second_text)

    def test_every_case_is_written_in_order(self):
        """全部の例が、例の文書と同じ並びで書かれること。"""
        want = [case["name"] for case in self.document["cases"]]
        got = [case["name"] for case in self.output["cases"]]
        self.assertEqual(got, want)

    def test_welcome_uses_the_production_template(self):
        """歓迎は本番の既定の文面（services.welcome_service.DEFAULT_WELCOME）に、テスト用の値を差し込んで送る。"""
        case = self._case("welcome_default_text")
        sent = {"outcome": "sent", "channel": 1001, "result": "ウェルカムメッセージを送りました"}
        self.assertEqual(case["outcome"], sent)
        kind, channel, message = case["effects"][0]
        self.assertEqual((kind, channel), ("send", 1001))
        head = "🧪 **[テスト送信 — ウェルカム]**\n新たなる者よ、**@テストユーザー**"
        self.assertTrue(message["content"].startswith(head))
        self.assertIn("**Media Server**", message["content"])
        self.assertIn("（現在 2 名）", message["content"])
        self.assertEqual(message["embeds"], [])

    def test_reasons_come_from_resolve_channel(self):
        """送り先が決まらない理由は resolve_channel の文（サーバーが先・指定・設定の順）。"""
        self.assertEqual(
            self._case("welcome_unset")["outcome"]["reason"],
            "「ウェルカム」のチャンネルが未設定です（送信先チャンネルIDの指定もありません）",
        )
        self.assertEqual(
            self._case("payload_guild_not_cached")["outcome"]["reason"],
            "bot がこのギルドをまだキャッシュしていません（未参加、または再起動直後）",
        )
        self.assertEqual(
            self._case("payload_channel_false")["outcome"]["reason"],
            "指定チャンネル（False）が見つからないか、テキストチャンネルではありません",
        )
        self.assertEqual(
            self._case("welcome_setting_is_voice")["outcome"]["reason"],
            "設定されているチャンネル（1003）が見つからないか、テキストチャンネルではありません",
        )

    def test_logging_builds_the_production_embed(self):
        """ログ出力は本番の build_log_embed（色はレベルの色・時刻は例の now）。知らないレベルは light_grey。"""
        message = self._case("logging_debug")["effects"][0][2]
        self.assertEqual(message["content"], "🧪 **[テスト送信 — ログ出力]**")
        embed = message["embeds"][0]
        self.assertEqual(embed["title"], "[DEBUG] ボットログ")
        self.assertEqual(embed["color"], 0x607D8B)
        self.assertEqual(embed["footer"], "時刻 (JST): 2026-11-30 12:34:56")
        self.assertEqual(embed["fields"][1], ["ログレベル設定", "DEBUG", False])
        unknown = self._case("logging_unknown_level")["effects"][0][2]["embeds"][0]
        self.assertEqual(unknown["color"], 0x979C9F)
        self.assertEqual(self._case("logging_null_level")["outcome"]["result"], "ログ出力テスト（NONE）を送りました")

    def test_sticky_posts_and_writes_the_id_back(self):
        """スティッキーは本番の post_sticky（古いものを消し、送り、ID を書き戻して pending を消す）。"""
        case = self._case("sticky_pending_post")
        self.assertEqual(
            [effect[:2] for effect in case["effects"]],
            [["delete", 1001], ["send", 1001]],
        )
        self.assertEqual(case["effects"][1][2]["content"], "📌 貼って")
        self.assertEqual(case["after"]["sticky_messages"]["1001"], {"content": "貼って", "message_id": 900})
        gone = self._case("sticky_old_message_gone")
        self.assertEqual([effect[0] for effect in gone["effects"]], ["send"])

    def test_settings_are_in_jsonb_order(self):
        """設定の鍵は jsonb の並び（短い鍵が先、同じ長さはバイトの順）で書かれ、最初のチャンネルは 1001 になる。"""
        case = self._case("sticky_first_channel_wins")
        self.assertEqual(case["outcome"]["channel"], 1001)
        self.assertEqual(list(case["after"]["sticky_messages"]), ["1001", "1006"])

    def test_reaction_roles_follow_the_python_reading(self):
        """リアクションロールは dev_test_notify の読み方のまま（実際の設定の形では未設定・絵文字なしになる）。"""
        self.assertEqual(self._case("reaction_roles_real_shape")["outcome"]["outcome"], "skipped")
        shown = self._case("reaction_roles_real_shape_override")
        self.assertEqual(shown["outcome"]["result"], "2 件を表示し、0 個の絵文字を実際に付けました")
        test_shape = self._case("reaction_roles_test_shape")
        reactions = [effect[3] for effect in test_shape["effects"] if effect[0] == "react"]
        self.assertEqual(reactions, ["👍", "✅", "nope", ":blob:123", "7"])
        self.assertEqual(test_shape["effects"][-1][2]["content"], "⚠️ 付けられなかった絵文字: nope")
        self.assertEqual(test_shape["outcome"]["result"], "6 件を表示し、4 個の絵文字を実際に付けました")

    def test_tts_goes_through_enqueue_message(self):
        """読み上げは本番の enqueue_message（読み手の名前・辞書・声と速さ）を通し、人の居ない VC では合成しない。"""
        queued = self._case("tts_queued")
        self.assertEqual(queued["effects"][0], ["synth", "読み上げ係。これは読み上げのテストです。", "Kyoko", 200])
        voiced = self._case("tts_voice_settings")
        spoken = "よみあげがかり。これは読み上げのてすとです。"
        self.assertEqual(voiced["effects"][0], ["synth", spoken, "Hattori", 150])
        self.assertEqual([effect[0] for effect in self._case("tts_empty_vc")["effects"]], ["send"])
        self.assertEqual(self._case("tts_no_members")["effects"], [])

    def test_errors_are_written_as_errors(self):
        """Python で例外になる例は error（読めない依頼・壊れた設定・送れなかった）。"""
        for name in ("payload_not_json", "welcome_block_broken", "welcome_send_forbidden", "tts_max_length_broken"):
            self.assertEqual(self._case(name)["outcome"], {"outcome": "error"}, name)

    def test_a_broken_document_stops_the_generator(self):
        """名前が重なる例の文書では、道具が 0 以外で止まること（基準を黙って作らない）。"""
        document = json.loads(SHIPPED_CASES.read_text(encoding="utf-8"))
        document["cases"].append(dict(document["cases"][0]))
        with tempfile.TemporaryDirectory(prefix="bot-dev-test-notify-fixture-broken-") as tmp:
            cases = Path(tmp) / "cases.json"
            cases.write_text(json.dumps(document, ensure_ascii=False), encoding="utf-8")
            done, text = _generate(cases)
        self.assertNotEqual(done.returncode, 0)
        self.assertIsNone(text)


if __name__ == "__main__":
    unittest.main()
