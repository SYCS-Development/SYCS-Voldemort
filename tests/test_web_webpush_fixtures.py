"""Web Push の送り方と日次の配信の基準を作る道具（rust/apps/web/tests/fixtures/ の webpush・push_dispatch_pg と
fake_push_service.py。W3-8）のテスト。

道具は CI の「基準」でしか回らない。ここでは、Rust のテストが頼りにする決めごと（RFC 8291 の例の暗号文がそのまま出る・
乱数と時計を決めた値にするので本文まで毎回同じ・口の番号は $port にする・答えの種類の分け方・Authorization の分け方・
$ref の開き方・例の文書の形）を確かめる。

webpush の道具は別のプロセスで回す（環境変数を消して入れ直し、webapp を読み込むので、同じプロセスで回すとほかの
テストの環境を壊す。tests/test_web_push_fixtures.py と同じ理由）。push_dispatch_pg は Postgres が要るので、
Postgres の要らない部品だけを読み込んで確かめる。鍵はどれもテスト用（RFC 8291・RFC 6979 の例の値）。
"""

import base64
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIXTURES = ROOT / "rust" / "apps" / "web" / "tests" / "fixtures"
WEBPUSH = FIXTURES / "webpush"
DISPATCH = FIXTURES / "push_dispatch_pg"


def _load(name: str, path: Path):
    """道具のモジュールを読み込む（main は動かさない。sys.modules に入れてから。足された sys.path は戻す）。"""
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    saved = list(sys.path)
    sys.modules[name] = module
    try:
        spec.loader.exec_module(module)
    finally:
        sys.path[:] = saved
    return module


def _generate(document: dict) -> tuple[subprocess.CompletedProcess, str | None]:
    """例の文書を webpush の道具に通す（別のプロセスで）。書き出した基準の文字列も返す（失敗なら None）。"""
    with tempfile.TemporaryDirectory(prefix="web-webpush-fixture-test-") as tmp:
        cases = Path(tmp) / "cases.json"
        output = Path(tmp) / "expected.json"
        cases.write_text(json.dumps(document, ensure_ascii=False), encoding="utf-8")
        done = subprocess.run(
            [sys.executable, str(WEBPUSH / "generate.py"), str(cases), str(output)],
            cwd=ROOT,
            env={**os.environ, "PYTHONIOENCODING": "utf-8", "NO_PROXY": "127.0.0.1,localhost"},
            capture_output=True,
            encoding="utf-8",
            timeout=300,
        )
        text = output.read_text(encoding="utf-8") if output.exists() else None
    return done, text


class FakePushServiceTests(unittest.TestCase):
    """偽物の Push サービスと鍵の読み方（fake_push_service.py）。"""

    @classmethod
    def setUpClass(cls) -> None:
        """モジュールを読み込む。"""
        cls.fake = _load("web_fake_push_service", FIXTURES / "fake_push_service.py")

    def test_keys_are_read_like_pywebpush(self):
        """base64url は = 無しでも読め、購読の鍵は pywebpush の _repad（1 字余りでも = は 1 つ）で読む。"""
        self.assertEqual(self.fake.b64url_decode("Zm8"), b"fo")
        self.assertEqual(self.fake.b64url_encode(b"\xfb\xff"), "-_8")
        self.assertEqual(self.fake.pywebpush_key_bytes("Zm8"), b"fo")
        with self.assertRaises(ValueError):
            self.fake.pywebpush_key_bytes("A")

    def test_repeats_are_expanded(self):
        """$repeat はつないだ文字に、文字はそのまま、ほかの形は止める。"""
        self.assertEqual(self.fake.expand({"$repeat": [["ab", 2], ["c", 1]]}), "ababc")
        self.assertEqual(self.fake.expand("x"), "x")
        with self.assertRaises(SystemExit):
            self.fake.expand(3)

    def test_replies_and_marks(self):
        """場所ごとの答え・* の答え・既定の 201、口の番号は $port にする。"""
        service = self.fake.FakePushService()
        service.replies = {"/a": 410, "/b": {"status": 500, "body": "boom"}, "*": 202}
        self.assertEqual(service.reply_for("/a"), (410, ""))
        self.assertEqual(service.reply_for("/b"), (500, "boom"))
        self.assertEqual(service.reply_for("/c"), (202, ""))
        service.replies = {}
        self.assertEqual(service.reply_for("/c"), (201, ""))
        service.authority = "127.0.0.1:41234"
        self.assertEqual(service.mark('{"aud":"http://127.0.0.1:41234"}'), '{"aud":"http://127.0.0.1:$port"}')
        self.assertTrue(self.fake.closed_base().startswith("http://127.0.0.1:"))


class WebpushFixtureTests(unittest.TestCase):
    """webpush の道具を小さな例の文書で回す（別のプロセスで 2 回）。"""

    @classmethod
    def setUpClass(cls) -> None:
        """リポジトリの例の文書から鍵と RFC の例を借り、小さな文書を 2 回回す。"""
        shipped = json.loads((WEBPUSH / "cases.json").read_text(encoding="utf-8"))
        cls.document = {
            "note": "テスト用の小さな文書（鍵はテスト用）",
            "now": shipped["now"],
            "subject": shipped["subject"],
            "test_keys": shipped["test_keys"],
            "rfc8291": shipped["rfc8291"],
            "default_payload": '{"title": "テスト", "url": "/"}',
            "ece": [
                {"name": "rfc8291_example", "text": shipped["rfc8291"]["plaintext"], "rs": 4096},
                {"name": "too_small", "text": "abc", "rs": 17},
            ],
            "sends": [
                {"name": "sent_201"},
                {"name": "gone_410", "reply": 410},
                {"name": "not_configured", "private_key": None},
            ],
            "audiences": [
                {"name": "fcm", "endpoint": "https://fcm.googleapis.com/fcm/send/x"},
                {"name": "broken_ipv6", "endpoint": "https://[abc/x"},
            ],
        }
        cls.first, cls.first_text = _generate(cls.document)
        cls.second, cls.second_text = _generate(cls.document)

    def setUp(self) -> None:
        """道具が通ったこと（通らなければ標準エラーを見せる）。"""
        self.assertEqual(self.first.returncode, 0, self.first.stderr)
        self.assertIsNotNone(self.first_text)
        self.data = json.loads(self.first_text or "{}")

    def test_the_output_is_the_same_twice(self):
        """乱数と時計を決めた値にし、口の番号を $port にするので、2 回作っても同じ文字になる。"""
        self.assertEqual(self.second.returncode, 0, self.second.stderr)
        self.assertEqual(self.first_text, self.second_text)

    def test_the_rfc_example_and_errors_are_recorded(self):
        """RFC 8291 の例は RFC の暗号文そのまま、rs 17 は http_ece の文（ECEException.message）。"""
        rfc = self.data["ece"][0]
        body = base64.b64decode(rfc["body"])
        self.assertEqual(base64.urlsafe_b64encode(body).decode("ascii").rstrip("="), self.document["rfc8291"]["body"])
        self.assertEqual(self.data["ece"][1]["error"]["message"], "Record size too small")

    def test_sends_are_recorded_with_their_requests(self):
        """成功・410・鍵なしの答えの種類、届いた要求の見出しと Authorization と平文。"""
        sent, gone, missing = self.data["sends"]
        self.assertEqual(
            sent["result"], {"ok": True, "remove": False, "kind": "sent", "status": None, "exception": None}
        )
        (request,) = sent["requests"]
        self.assertEqual((request["method"], request["target"]), ("POST", "/push/sent_201"))
        self.assertIn(["ttl", "0"], request["headers"])
        self.assertIn(["content-encoding", "aes128gcm"], request["headers"])
        self.assertIn(["host", "127.0.0.1:$port"], request["headers"])
        self.assertEqual(request["plaintext"], self.document["default_payload"])
        authorization = request["authorization"]
        self.assertTrue(authorization["verified"])
        self.assertEqual(authorization["header"], '{"typ":"JWT","alg":"ES256"}')
        self.assertEqual(authorization["signature_bytes"], 64)
        exp = int(datetime.fromisoformat(self.document["now"]).timestamp()) + 12 * 60 * 60
        self.assertEqual(
            authorization["claims"],
            f'{{"aud":"http://127.0.0.1:$port","exp":{exp},"sub":"{self.document["subject"]}"}}',
        )
        self.assertEqual(gone["result"]["kind"], "push_error")
        self.assertEqual((gone["result"]["remove"], gone["result"]["status"]), (True, 410))
        self.assertEqual(len(gone["requests"]), 1)
        self.assertEqual(missing["result"]["kind"], "not_configured")
        self.assertEqual(missing["requests"], [])

    def test_audiences_are_recorded(self):
        """aud は scheme://netloc、読めない URL は ValueError の型だけ。"""
        fcm, broken = self.data["audiences"]
        exp = int(datetime.fromisoformat(self.document["now"]).timestamp()) + 12 * 60 * 60
        self.assertEqual(
            fcm["claims"], f'{{"aud":"https://fcm.googleapis.com","exp":{exp},"sub":"mailto:push-test@example.com"}}'
        )
        self.assertTrue(fcm["verified"])
        self.assertEqual(broken["error"], "ValueError")


class DispatchFixtureTests(unittest.TestCase):
    """push_dispatch_pg の道具の、Postgres の要らない部品と、リポジトリの例の文書の形。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具を読み込む（webapp は読まない。関数の中で読む）。"""
        cls.tool = _load("web_push_dispatch_pg_generate", DISPATCH / "generate.py")
        cls.document = json.loads((DISPATCH / "cases.json").read_text(encoding="utf-8"))

    def test_refs_are_opened(self):
        """setup と sql の $ref は library の文に開き、ほかはそのまま。"""
        library = {"a": "SELECT 1"}
        steps = [{"sql": {"$ref": "a"}}, {"dispatch": {}}]
        case = {"name": "x", "setup": [{"$ref": "a"}, "SELECT 2"], "steps": steps}
        opened = self.tool.expand_case(case, library)
        self.assertEqual(opened["setup"], ["SELECT 1", "SELECT 2"])
        self.assertEqual(opened["steps"], [{"sql": "SELECT 1"}, {"dispatch": {}}])

    def test_documents_are_checked(self):
        """env の名前・vapid・step の形を確かめて止める。"""
        good = {"cases": [{"name": "a", "steps": [{"dispatch": {}}]}]}
        self.tool.check_document(good)
        for broken in (
            {"cases": [{"name": "a", "steps": [{"dispatch": {}}]}, {"name": "a", "steps": [{"dispatch": {}}]}]},
            {"cases": [{"name": "a", "env": {"API_X": "1"}, "steps": [{"dispatch": {}}]}]},
            {"cases": [{"name": "a", "vapid": "maybe", "steps": [{"dispatch": {}}]}]},
            {"cases": [{"name": "a", "steps": [{"dispatch": {}, "sql": "SELECT 1"}]}]},
            {"cases": [{"name": "a", "steps": []}]},
        ):
            with self.assertRaises(SystemExit):
                self.tool.check_document(broken)

    def test_the_shipped_cases_are_well_formed(self):
        """リポジトリの例の文書が確かめを通り、$ref がどれも library にあり、鍵の組が合っていること。"""
        self.tool.check_document(self.document)
        library = self.document["library"]
        for case in self.document["cases"]:
            opened = self.tool.expand_case(case, library)
            for sql in opened["setup"] + [step["sql"] for step in opened["steps"] if "sql" in step]:
                self.assertIsInstance(sql, str)
        keys = self.tool.load_keys(self.document["test_keys"])
        self.assertEqual(keys.receiver_public, self.document["test_keys"]["receiver_public"])

    def test_marks_are_replaced(self):
        """$server・$p256dh・$auth を置き換える。"""
        service = self.tool.fake.FakePushService()
        service.base = "http://127.0.0.1:5"
        keys = self.tool.SimpleNamespace(receiver_public="P", auth="A")
        self.assertEqual(
            self.tool.with_marks("('$server/push/a', '$p256dh', '$auth')", service, keys),
            "('http://127.0.0.1:5/push/a', 'P', 'A')",
        )


if __name__ == "__main__":
    unittest.main()
