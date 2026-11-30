"""Web のプッシュ通知の基準を作る道具（rust/apps/web/tests/fixtures/ の push_api・vapid_keys・push_store_pg と
vapid_test_keys.py。W3-7）のテスト。

道具は CI の「基準」でしか回らない。ここでは小さな例の文書を道具に通して、Rust のテストが頼りにする決めごと
（偽物の表と名前の引き方の呼び出しが Rust の口と同じ名前で並ぶ・JSON の本文と content-type が記録される・例ごとに
設定を読み直す・作る鍵はテスト用の鍵に差し替わる・Rust の書く形の PEM を Python が読める・何度作っても同じ）を確かめる。
リポジトリに置いた例の文書の形（回数の制限・鍵の置き場を一時ディレクトリの中にすること）も確かめる。

push_api と vapid_keys の道具は別のプロセスで回す（環境変数を消して入れ直し、webapp を読み込むので、同じプロセスで
回すとほかのテストの環境を壊す。tests/test_web_fixture_harness.py と同じ理由）。push_store_pg は Postgres が要るので、
Postgres の要らない部品だけを読み込んで確かめる。
"""

import base64
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent.parent
FIXTURES = ROOT / "rust" / "apps" / "web" / "tests" / "fixtures"
# テスト用の決め打ちの鍵（RFC 6979 の A.2.5 の P-256 の例の鍵。本番では使わない）。
KEY_A = "c9afa9d845ba75166b5c215767b1d6934e50c3db36e89b127b8a622b120f6721"
SUB = {"endpoint": "https://fcm.googleapis.com/fcm/send/abc", "keys": {"p256dh": "p", "auth": "a"}}
DEFAULT_SUBJECT = "mailto:admin@example.com"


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


def _generate(generator: Path, document: dict) -> tuple[subprocess.CompletedProcess, str | None]:
    """例の文書を道具に通す（別のプロセスで）。書き出した基準の文字列も返す（失敗なら None）。"""
    with tempfile.TemporaryDirectory(prefix="web-push-fixture-test-") as tmp:
        cases = Path(tmp) / "cases.json"
        output = Path(tmp) / "expected.json"
        cases.write_text(json.dumps(document, ensure_ascii=False), encoding="utf-8")
        done = subprocess.run(
            [sys.executable, str(generator), str(cases), str(output)],
            cwd=ROOT,
            env={**os.environ, "PYTHONIOENCODING": "utf-8"},
            capture_output=True,
            encoding="utf-8",
            timeout=300,
        )
        text = output.read_text(encoding="utf-8") if output.exists() else None
    return done, text


class VapidTestKeysTests(unittest.TestCase):
    """テスト用の鍵の書き方（vapid_test_keys.py）。Rust の書く形の PEM を Python が読めること。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具のモジュールを読み込む。"""
        cls.keys = _load("web_vapid_test_keys", FIXTURES / "vapid_test_keys.py")
        cls.key = cls.keys.private_key(KEY_A)

    def test_the_rustcrypto_layout_is_read_by_python(self):
        """Rust の書く形（138 バイト・内側に曲線のパラメータなし・公開鍵あり）を、Python が同じ鍵として読むこと。"""
        der = self.keys.rustcrypto_pkcs8_der(self.key)
        self.assertEqual(len(der), 138)
        self.assertTrue(der.startswith(bytes.fromhex("308187020100301306072a8648ce3d020106082a8648ce3d030107046d")))
        self.keys.check_rustcrypto_readable(self.key)
        pem = self.keys.rustcrypto_pkcs8_pem(self.key)
        lines = pem.splitlines()
        self.assertEqual(lines[0], "-----BEGIN PRIVATE KEY-----")
        self.assertEqual(lines[-1], "-----END PRIVATE KEY-----")
        self.assertEqual([len(line) for line in lines[1:-1]], [64, 64, 56])
        self.assertTrue(pem.endswith("\n"))

    def test_raw_values_have_the_web_push_shapes(self):
        """秘密の値は 32 バイト、公開鍵は 0x04 で始まる 65 バイトで、base64url に = が付かないこと。"""
        self.assertEqual(self.keys.raw_scalar(self.key).hex(), KEY_A)
        point = self.keys.public_point(self.key)
        self.assertEqual((len(point), point[0]), (65, 4))
        encoded = self.keys.b64url(point)
        self.assertEqual(len(encoded), 87)
        self.assertNotIn("=", encoded)
        self.assertEqual(base64.urlsafe_b64decode(encoded + "="), point)

    def test_the_ed25519_key_is_not_ec(self):
        """EC でない鍵の PEM（vapid_service が断る鍵）が、EC でない鍵として読めること。"""
        from cryptography.hazmat.primitives import serialization
        from cryptography.hazmat.primitives.asymmetric import ec

        key = serialization.load_pem_private_key(self.keys.ed25519_pem().encode("ascii"), password=None)
        self.assertNotIsInstance(key, ec.EllipticCurvePrivateKey)


PUSH_DOCUMENT = {
    "now": "2026-11-30T10:00:00+09:00",
    "test_keys": {"a": KEY_A},
    "env": {"VAPID_PUBLIC_KEY": "pub", "VAPID_PRIVATE_KEY": "priv"},
    "dns": {"fcm.googleapis.com": ["142.250.196.106"]},
    "library": {"sub": SUB},
    "cases": [
        {
            "name": "subscribe",
            "requests": [
                {"method": "POST", "target": "/api/push/subscribe", "json": {"$ref": "sub"}, "expect_status": 200},
                {"method": "POST", "target": "/api/push/subscribe", "json": {"$ref": "sub"}, "expect_status": 200},
            ],
        },
        {
            "name": "generated",
            "env": {
                "VAPID_PUBLIC_KEY": "",
                "VAPID_PRIVATE_KEY": "",
                "VAPID_AUTO_GENERATE": "true",
                "PUSH_NOTIFY_HOUR_JST": "7",
            },
            "generate_with": "a",
            "requests": [{"method": "GET", "target": "/api/push/public-key", "expect_status": 200}],
        },
        {"name": "settings_return", "requests": [{"method": "GET", "target": "/api/push/public-key"}]},
    ],
}


class PushApiFixtureTests(unittest.TestCase):
    """小さな例の文書を push_api の道具に 2 回通し、書き出したものを確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具は重い（webapp/app.py を読み込む）ので、2 回だけ回す。"""
        generator = FIXTURES / "push_api" / "generate.py"
        cls.first, cls.first_text = _generate(generator, PUSH_DOCUMENT)
        cls.second, cls.second_text = _generate(generator, PUSH_DOCUMENT)
        cls.output = json.loads(cls.first_text) if cls.first_text else {}
        cls.cases = {case["name"]: case for case in cls.output.get("cases", [])}
        cls.keys = _load("web_vapid_test_keys_for_push", FIXTURES / "vapid_test_keys.py")

    def test_the_generator_succeeds(self):
        """道具が最後まで回ること（回らなければ、Rust のテストは比べる相手を持てない）。"""
        self.assertEqual(self.first.returncode, 0, self.first.stderr)
        self.assertEqual(sorted(self.cases), ["generated", "settings_return", "subscribe"])

    def test_calls_use_the_rust_store_names(self):
        """名前を引く・探す・数える・足すが、Rust の口と同じ名前と引数で並ぶこと。2 回目は同じなので書き換えない。"""
        first, second = self.cases["subscribe"]["steps"]
        endpoint = SUB["endpoint"]
        self.assertEqual(
            first["calls"],
            [
                {"fn": "getaddrinfo", "args": ["fcm.googleapis.com"]},
                {"fn": "find_subscription", "args": [endpoint]},
                {"fn": "count_subscriptions", "args": []},
                {"fn": "insert_subscription", "args": [endpoint, "p", "a", "sycs-fixture"]},
            ],
        )
        self.assertEqual(
            second["calls"],
            [{"fn": "getaddrinfo", "args": ["fcm.googleapis.com"]}, {"fn": "find_subscription", "args": [endpoint]}],
        )
        self.assertEqual(self.cases["subscribe"]["table_after"][0]["id"], 1)

    def test_the_json_body_and_its_type_are_recorded(self):
        """httpx が送った JSON の本文と content-type が、要求の記録に入ること（Rust はそれをそのまま送る）。"""
        request = self.cases["subscribe"]["steps"][0]["request"]
        self.assertEqual(json.loads(request["body"]), SUB)
        self.assertIn(["content-type", "application/json"], request["headers"])
        self.assertEqual(request["json"], SUB)

    def test_generated_keys_are_the_test_key(self):
        """作る鍵はテスト用の鍵に差し替わり、ファイルは 0600 と 0644。例の環境変数（通知の時刻）も効くこと。"""
        case = self.cases["generated"]
        payload = case["steps"][0]["response"]["json"]
        public = self.keys.b64url(self.keys.public_point(self.keys.private_key(KEY_A)))
        self.assertEqual(payload["public_key"], public)
        self.assertEqual(payload["notify_time_jst"], "07:00")
        files = case["vapid_files_after"]
        self.assertEqual(files["private_key.pem"]["mode"], "0o600")
        self.assertEqual(files["public_key.txt"], {"text": public + "\n", "mode": "0o644"})

    def test_each_case_reads_its_own_settings(self):
        """例ごとに環境変数を入れ直して読み込み直すこと（前の例の通知の時刻・鍵が残らない）。"""
        payload = self.cases["settings_return"]["steps"][0]["response"]["json"]
        self.assertEqual(payload["notify_time_jst"], "11:00")
        self.assertEqual(payload["public_key"], "pub")
        self.assertEqual(self.output["test_keys"], {"a": KEY_A})

    def test_two_runs_write_the_same_bytes(self):
        """同じ文書から、2 回とも同じ基準ができること（揺れると CI の「基準」が毎回差分を出す）。"""
        self.assertEqual(self.second.returncode, 0, self.second.stderr)
        self.assertEqual(self.first_text, self.second_text)

    def test_an_unexpected_key_generation_stops_the_generator(self):
        """generate_with を書かずに鍵を作らせたら止まること（乱数の鍵を黙って基準にしない）。"""
        case = {**PUSH_DOCUMENT["cases"][1], "name": "forgot"}
        del case["generate_with"]
        done, _ = _generate(FIXTURES / "push_api" / "generate.py", {**PUSH_DOCUMENT, "cases": [case]})
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("例に書いていない generate_private_key が呼ばれた", done.stderr)


VAPID_DOCUMENT = {
    "test_keys": {"a": KEY_A},
    "subjects": [None, "ops@example.com", "http://example.com"],
    "configs": [
        {"name": "generated", "env": {"VAPID_KEYS_DIR": "$tmp/keys"}, "generate_with": "a"},
        {"name": "broken", "env": {"VAPID_KEYS_DIR": "$tmp/keys"}, "files": {"keys/private_key.pem": "not a key\n"}},
    ],
    "private_keys": [{"name": "raw", "value": {"$raw_b64url": "a"}}, {"name": "garbage", "value": "not-a-key"}],
}


class VapidKeysFixtureTests(unittest.TestCase):
    """小さな例の文書を vapid_keys の道具に通し、書き出したものを確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具を 2 回回す。"""
        generator = FIXTURES / "vapid_keys" / "generate.py"
        cls.first, cls.first_text = _generate(generator, VAPID_DOCUMENT)
        cls.second, cls.second_text = _generate(generator, VAPID_DOCUMENT)
        cls.output = json.loads(cls.first_text) if cls.first_text else {}

    def test_the_generator_succeeds_and_is_stable(self):
        """道具が最後まで回り、2 回とも同じ基準ができること（一時ディレクトリのパスは $tmp に戻っている）。"""
        self.assertEqual(self.first.returncode, 0, self.first.stderr)
        self.assertEqual(self.first_text, self.second_text)
        self.assertNotIn(tempfile.gettempdir(), self.first_text or "")

    def test_keys_and_subjects_are_written(self):
        """鍵の書き方と、subject の答え（警告したか）が書かれること。"""
        entry = self.output["keys"]["a"]
        self.assertTrue(entry["rustcrypto_pem"].startswith("-----BEGIN PRIVATE KEY-----\n"))
        self.assertEqual(len(entry["public_key"]), 87)
        self.assertEqual(
            self.output["subjects"],
            [
                {"input": None, "subject": DEFAULT_SUBJECT, "warned": False},
                {"input": "ops@example.com", "subject": "mailto:ops@example.com", "warned": False},
                {"input": "http://example.com", "subject": DEFAULT_SUBJECT, "warned": True},
            ],
        )

    def test_configs_record_files_and_errors(self):
        """作った鍵のファイル（$tmp からの相対パス・権限）と、読めない鍵の例外の型が書かれること。"""
        generated, broken = self.output["configs"]
        public = self.output["keys"]["a"]["public_key"]
        self.assertEqual(
            generated["result"],
            {"public_key": public, "private_key": "$tmp/keys/private_key.pem", "subject": DEFAULT_SUBJECT},
        )
        files = generated["files_after"]
        self.assertEqual(files["keys"], {"dir": True})
        self.assertEqual(files["keys/private_key.pem"]["mode"], "0o600")
        self.assertEqual(files["keys/public_key.txt"], {"text": public + "\n", "mode": "0o644"})
        self.assertEqual(broken["result"], {"error": "ValueError"})

    def test_private_keys_are_read_like_pywebpush(self):
        """生の秘密鍵は同じ公開鍵に、読めない文字は例外の型になること。"""
        raw, garbage = self.output["private_keys"]
        self.assertEqual(raw["result"], {"public_key": self.output["keys"]["a"]["public_key"]})
        self.assertIn("error", garbage["result"])


class PushStorePgFixtureTests(unittest.TestCase):
    """購読の表の基準の道具の、Postgres の要らない部品を確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具のモジュールと例の文書を読む（webapp は関数の中でしか読み込まない）。"""
        cls.generator = _load("web_push_store_pg_generate", FIXTURES / "push_store_pg" / "generate.py")
        cls.document = json.loads((FIXTURES / "push_store_pg" / "cases.json").read_text(encoding="utf-8"))

    def test_steps_are_well_formed(self):
        """step は名前が重ならず、subscribe・unsubscribe・sql のどれか 1 つを持つこと（違えば止まる）。"""
        self.generator.check_steps(self.document["steps"])
        with self.assertRaises(SystemExit):
            self.generator.check_steps([{"name": "a", "sql": "SELECT 1"}, {"name": "a", "sql": "SELECT 1"}])
        with self.assertRaises(SystemExit):
            self.generator.check_steps([{"name": "a", "sql": "SELECT 1", "unsubscribe": {"endpoint": "x"}}])

    def test_repeat_is_expanded(self):
        """$repeat がつないだ文字になること（列の長さの境目の例）。"""
        value = self.generator.expand({"a": [{"$repeat": [["x", 3], ["y", 2]]}], "b": 1})
        self.assertEqual(value, {"a": ["xxxyy"], "b": 1})

    def test_the_sql_reads_the_push_table(self):
        """表の形・中身の文が push_subscription を読み、bulk の行を数だけにすること（Rust のテストも同じ文）。"""
        self.assertIn("table_name = 'push_subscription'", self.generator.COLUMNS_SQL)
        self.assertIn("NOT LIKE 'https://bulk.example/%'", self.generator.TABLE_SQL)
        self.assertIn("(updated_at <> created_at)", self.generator.TABLE_SQL)

    def test_build_needs_a_database(self):
        """空の Postgres の接続先が無ければ、表を作る前に止まること（本物の DB を触らない）。"""
        with patch.dict(os.environ, {"USER_STATE_POSTGRES_DSN": ""}):
            with self.assertRaises(SystemExit):
                self.generator.build(self.document)


class ShippedPushCasesTests(unittest.TestCase):
    """リポジトリに置いた例の文書（push_api・vapid_keys）の形のテスト。道具は回さない。"""

    @classmethod
    def setUpClass(cls) -> None:
        """例の文書を読む。"""
        cls.push = json.loads((FIXTURES / "push_api" / "cases.json").read_text(encoding="utf-8"))
        cls.vapid = json.loads((FIXTURES / "vapid_keys" / "cases.json").read_text(encoding="utf-8"))

    def test_push_cases_stay_under_the_rate_limit(self):
        """1 つの例の要求は、既定の枠（8 回）を超えないこと（超えると 429 になり、確かめたいものが見えない）。"""
        names = [case["name"] for case in self.push["cases"]]
        self.assertEqual(len(names), len(set(names)))
        for case in self.push["cases"]:
            count = sum(int(request.get("repeat", 1)) for request in case["requests"])
            self.assertLessEqual(count, 8, case["name"])

    def test_cases_that_touch_key_files_read_the_key_first(self):
        """鍵のファイルに触る例（VAPID_AUTO_GENERATE が真）は、最初の要求で公開鍵を読むこと。

        Rust は app を組む前に鍵を読むので、Python も最初の要求で読んでいないと、終わりのファイルが食い違う。
        """
        for case in self.push["cases"]:
            if (case.get("env") or {}).get("VAPID_AUTO_GENERATE") in {"true", "yes"}:
                first = case["requests"][0]
                self.assertEqual((first["method"], first["target"]), ("GET", "/api/push/public-key"), case["name"])

    def test_vapid_cases_keep_keys_in_the_temporary_directory(self):
        """どの例も、鍵の置き場を一時ディレクトリ（$tmp）の中にすること（既定の /shared/vapid に触らない）。"""
        for case in self.vapid["configs"]:
            self.assertTrue(case["env"]["VAPID_KEYS_DIR"].startswith("$tmp"), case["name"])


if __name__ == "__main__":
    unittest.main()
