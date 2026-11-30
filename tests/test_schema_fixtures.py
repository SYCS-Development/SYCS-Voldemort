"""表を作る役を Rust へ移した塊（R2-schema）の、基準を作る道具のテスト。

- rust/apps/web/tests/fixtures/schema/generate.py（相場の DB の表の形。本物の Alembic で作る）
- rust/crates/sycs-core/tests/fixtures/settings_schema/generate.py（設定の 2 つの表の形と、空から始めた行と
  読み書き。本物の settings_pg で作る）

道具は空の Postgres が要るので、CI の「基準」でしか最後まで回らない。ここでは Postgres の要らない部品（例の文書の
形の確かめ・外す表の行の落とし方・表の名前の並べ方・取り込み元の記録の置き換え・null の見分け・手元の写し方）と、
例の文書そのもの（Rust のテストが同じ文を流すので、ドライバが読み替える印を入れない）を確かめる。

道具のモジュールは読み込んで呼ぶ（webapp と services は関数の中でしか読み込まないので、ほかのテストを壊さない）。
"""

import importlib.util
import json
import os
import sys
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent.parent
WEB_FIXTURE = ROOT / "rust" / "apps" / "web" / "tests" / "fixtures" / "schema"
CORE_FIXTURE = ROOT / "rust" / "crates" / "sycs-core" / "tests" / "fixtures" / "settings_schema"


def _load(name: str, path: Path):
    """道具をモジュールとして読み込む（main は動かさない。足された sys.path は戻す）。"""
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    saved = list(sys.path)
    sys.modules[spec.name] = module
    try:
        spec.loader.exec_module(module)
    finally:
        sys.path[:] = saved
    return module


def _sql_texts(document: dict) -> list[str]:
    """例の文書に書いた文の全部。"""
    texts = list(document["queries"].values())
    texts.extend(document.get("rows", {}).values())
    if "version_query" in document:
        texts.append(document["version_query"])
    return texts


class WebSchemaFixtureTests(unittest.TestCase):
    """相場の DB の表の形の基準の道具の、Postgres の要らない部品を確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具のモジュールと例の文書を読む。"""
        cls.generator = _load("web_schema_generate", WEB_FIXTURE / "generate.py")
        cls.document = json.loads((WEB_FIXTURE / "cases.json").read_text(encoding="utf-8"))

    def test_the_document_is_well_formed(self):
        """例の文書は 5 つの文と、外す 2 つの表（理由つき）と、版を読む文を持つこと。"""
        self.generator.check_document(self.document)
        self.assertEqual(sorted(self.document["queries"]), sorted(self.generator.QUERY_KINDS))
        self.assertEqual(sorted(self.document["excluded"]), ["user_state_current", "user_state_event"])
        for name, reason in self.document["excluded"].items():
            self.assertTrue(reason.strip(), name)
        for sql in _sql_texts(self.document):
            self.assertNotIn("%", sql)
            self.assertNotIn("?", sql)
            self.assertIn("::text", sql)
        self.assertIn("alembic_version", self.document["version_query"])

    def test_bad_documents_are_refused(self):
        """文が足りない・SELECT でない・外す理由が空・版を読む文が無い例の文書は止めること。"""
        good = self.document
        missing = {**good, "queries": {k: v for k, v in good["queries"].items() if k != "sequences"}}
        not_select = {**good, "queries": {**good["queries"], "tables": "DROP TABLE x"}}
        no_reason = {**good, "excluded": {"user_state_current": ""}}
        no_version = {k: v for k, v in good.items() if k != "version_query"}
        for document in (missing, not_select, no_reason, no_version):
            with self.assertRaises(SystemExit):
                self.generator.check_document(document)

    def test_excluded_rows_are_dropped_by_the_first_column(self):
        """外す表の行だけを、1 列目（表の名前）で落とし、残す行の並びは変えないこと。表の名前は並べ替えること。"""
        rows = [
            ["weekly_forecast_meta", "r"],
            ["user_state_current", "r"],
            ["alembic_version", "r"],
            [None, "x"],
        ]
        kept = self.generator.drop_excluded(rows, {"user_state_current": "使わない"})
        self.assertEqual(kept, [["weekly_forecast_meta", "r"], ["alembic_version", "r"], [None, "x"]])
        names = self.generator.table_names(rows[:3])
        self.assertEqual(names, ["alembic_version", "user_state_current", "weekly_forecast_meta"])

    def test_build_needs_a_database(self):
        """空の Postgres の接続先が無ければ、表を作る前に止まること（本物の DB を触らない）。"""
        with patch.dict(os.environ, {"USER_STATE_POSTGRES_DSN": ""}):
            with self.assertRaises(SystemExit):
                self.generator.build(self.document)


class SettingsSchemaFixtureTests(unittest.TestCase):
    """設定の 2 つの表の基準の道具の、Postgres の要らない部品を確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具のモジュールと例の文書を読む（形を読む文は、相場の DB の道具と同じであること）。"""
        cls.generator = _load("core_settings_schema_generate", CORE_FIXTURE / "generate.py")
        cls.document = json.loads((CORE_FIXTURE / "cases.json").read_text(encoding="utf-8"))
        cls.web_document = json.loads((WEB_FIXTURE / "cases.json").read_text(encoding="utf-8"))

    def test_the_document_is_well_formed(self):
        """例の文書は形の 5 つの文・中身の 2 つの文・null の無い書く値を持ち、形の文は相場の DB と同じこと。"""
        self.generator.check_document(self.document)
        self.assertEqual(self.document["queries"], self.web_document["queries"])
        self.assertEqual(sorted(self.document["rows"]), sorted(self.generator.ROW_KINDS))
        for sql in _sql_texts(self.document):
            self.assertNotIn("%", sql)
            self.assertNotIn("?", sql)
            self.assertIn("::text", sql)
        self.assertFalse(self.generator.has_null(self.document["write"]["updates"]))

    def test_bad_documents_are_refused(self):
        """中身の文が足りない・ギルドが数字でない・書く値に null がある例の文書は止めること。"""
        good = self.document
        no_rows = {k: v for k, v in good.items() if k != "rows"}
        bad_guild = {**good, "write": {**good["write"], "guild_id": "guild"}}
        with_null = {**good, "write": {**good["write"], "updates": {"welcome": {"channel_id": None}}}}
        empty = {**good, "write": {**good["write"], "updates": {}}}
        for document in (no_rows, bad_guild, with_null, empty):
            with self.assertRaises(SystemExit):
                self.generator.check_document(document)

    def test_the_python_label_names_settings_json(self):
        """Python が空から始めたときの記録は settings.json のパスを含み、一時ディレクトリを印に置き換えること。"""
        source = (ROOT / "services" / "settings_store.py").read_text(encoding="utf-8")
        self.assertIn('f"{_SETTINGS_FILE}（無かったので空から始めた）"', source)
        label = "/tmp/settings-schema-abc/settings.json（無かったので空から始めた）"
        replaced = self.generator.normalize_label(label, "/tmp/settings-schema-abc")
        self.assertEqual(replaced, "<SETTINGS_DIR>/settings.json（無かったので空から始めた）")
        self.assertIsNone(self.generator.normalize_label(None, "/tmp/x"))

    def test_nulls_are_found_at_any_depth(self):
        """null は入れ子の辞書と配列の奥でも見つけること（null は保存されないので、書く値に入れると比べられない）。"""
        self.assertTrue(self.generator.has_null({"a": {"b": [1, None]}}))
        self.assertTrue(self.generator.has_null(None))
        self.assertFalse(self.generator.has_null({"a": {"b": [1, "x"]}, "c": 0, "d": False}))

    def test_the_snapshot_is_a_copy(self):
        """手元の設定は、版番号・guilds 以外の鍵・guilds に分けて写すこと（手元が変わっても写しは変わらない）。"""
        data = {"guilds": {"1": {"a": 1}}, "schema": "v1"}
        snapshot = self.generator.snapshot_of(data, 3)
        self.assertEqual(snapshot, {"version": 3, "root": {"schema": "v1"}, "guilds": {"1": {"a": 1}}})
        data["guilds"]["1"]["a"] = 2
        self.assertEqual(snapshot["guilds"], {"1": {"a": 1}})

    def test_build_needs_a_database(self):
        """空の Postgres の接続先が無ければ、置き場を立てる前に止まること（本物の DB を触らない）。"""
        with patch.dict(os.environ, {"USER_STATE_POSTGRES_DSN": ""}):
            with self.assertRaises(SystemExit):
                self.generator.build(self.document)


if __name__ == "__main__":
    unittest.main()
