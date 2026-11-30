"""貴金属の値段のまとめ取りの基準を作る道具（rust/crates/sycs-core/tests/fixtures/metalprice/。W3-5）のテスト。

道具は CI の「基準」でしか回らない。ここでは小さな例の文書を道具に通して、Rust のテストが頼りにする決めごと
（まとめた要求の問い合わせの並びと中身・覚えた値段を使ったときは要求しない・断られたら 1 つずつ取り直す・答えの
値段は repr・何度作っても同じ）を確かめる。リポジトリに置いた例の文書の形も確かめる。

道具は別のプロセスで回す（偽物の API を立て、services/metal_service の定数を差し替えるので、同じプロセスで回すと
ほかのテストの環境を壊す）。偽物の API は 127.0.0.1 の空いた口に立つ（外へは出ない）。
"""

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from urllib.parse import parse_qsl, urlsplit

ROOT = Path(__file__).resolve().parent.parent
FIXTURE = ROOT / "rust" / "crates" / "sycs-core" / "tests" / "fixtures" / "metalprice"
GENERATOR = FIXTURE / "generate.py"
SHIPPED_CASES = FIXTURE / "cases.json"
REFUSED = {"status": 401, "json": {"success": False, "error": {"statusCode": 101, "message": "Invalid API Key"}}}
DOCUMENT = {
    "default_rates": {"XAU": 622070.0, "XAG": 7465.0},
    "cases": [
        {"name": "batch", "calls": [["XAU", "XAG"], ["XAG"]]},
        {"name": "refused_batch", "api": {"XAU,XAG": REFUSED}, "calls": [["XAU", "XAG"]]},
    ],
}


def _generate(document: dict) -> tuple[subprocess.CompletedProcess, str | None]:
    """例の文書を道具に通す（別のプロセスで）。書き出した基準の文字列も返す（失敗なら None）。"""
    with tempfile.TemporaryDirectory(prefix="metalprice-fixture-test-") as tmp:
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


def _load_generator():
    """道具をモジュールとして読み込む（main は動かさない。services は関数の中でしか読み込まない）。"""
    spec = importlib.util.spec_from_file_location("core_metalprice_generate", GENERATOR)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _query(hit: str) -> list[tuple[str, str]]:
    """受けた要求の問い合わせ（戻したもの。並びのまま）。"""
    return parse_qsl(urlsplit(hit).query)


class MetalpriceFixtureTests(unittest.TestCase):
    """小さな例の文書を 2 回道具に通し、書き出したものを確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具を 2 回回す（2 回目は、同じものを作るかを見るため）。"""
        cls.first, cls.first_text = _generate(DOCUMENT)
        cls.second, cls.second_text = _generate(DOCUMENT)

    def test_the_generator_succeeds_and_is_reproducible(self):
        """道具が 0 で終わり、2 回作って同じ文字になること（口の番号は基準に出ない）。"""
        self.assertEqual(self.first.returncode, 0, self.first.stderr)
        self.assertIsNotNone(self.first_text)
        self.assertEqual(self.first_text, self.second_text)

    def test_a_batch_is_one_request_and_remembered(self):
        """まとめた要求は 1 回で、問い合わせは api_key・base・currencies の順。覚えた値段は頼まないこと。"""
        data = json.loads(self.first_text or "{}")
        batch, again = data["cases"][0]["calls"]
        self.assertEqual(len(batch["hits"]), 1)
        self.assertTrue(batch["hits"][0].startswith("/v1/latest?"))
        self.assertEqual(
            _query(batch["hits"][0]), [("api_key", "fixture-key"), ("base", "JPY"), ("currencies", "XAU,XAG")]
        )
        self.assertEqual(
            batch["result"]["prices"],
            [["XAU", repr(622070.0 / 31.1035)], ["XAG", repr(7465.0 / 31.1035)]],
        )
        self.assertEqual(again["hits"], [])
        self.assertEqual(again["result"]["prices"], [["XAG", repr(7465.0 / 31.1035)]])

    def test_a_refused_batch_is_asked_one_by_one(self):
        """まとめた要求を断られたら、1 つずつ頼み直して、取れたものを返すこと。"""
        data = json.loads(self.first_text or "{}")
        (call,) = data["cases"][1]["calls"]
        currencies = [dict(_query(hit))["currencies"] for hit in call["hits"]]
        self.assertEqual(currencies, ["XAU,XAG", "XAU", "XAG"])
        self.assertEqual([pair[0] for pair in call["result"]["prices"]], ["XAU", "XAG"])

    def test_the_shipped_cases_are_well_formed(self):
        """置いた例の文書は、名前が重ならず、どの例も calls を持ち、既定の値段が 3 つあること。"""
        document = json.loads(SHIPPED_CASES.read_text(encoding="utf-8"))
        generator = _load_generator()
        generator.check_cases(document)
        self.assertEqual(set(document["default_rates"]), {"XAU", "XAG", "XPT"})
        with self.assertRaises(SystemExit):
            generator.check_cases({"cases": [{"name": "a", "calls": [[]]}, {"name": "a", "calls": [[]]}]})
        with self.assertRaises(SystemExit):
            generator.check_cases({"cases": [{"name": "a", "calls": []}]})


if __name__ == "__main__":
    unittest.main()
