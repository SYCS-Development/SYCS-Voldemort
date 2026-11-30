"""Web の値段の置き場の読み方の基準を作る道具（rust/apps/web/tests/fixtures/store_pg/。W3-3）のテスト。

道具は空の Postgres が要るので、CI の「基準」でしか最後まで回らない。ここでは Postgres の要らない部品（行の
そろえ方・入れる文・step の形と確かめ・関数の引数・答えの書き方）だけを確かめる。Rust のテスト
（tests/store_pg_golden.rs）は、同じ文で行を入れ、同じ書き方で答えを比べるので、ここが崩れると基準と食い違う。

道具のモジュールは読み込んで呼ぶ（webapp は関数の中でしか読み込まないので、ほかのテストの環境を壊さない）。
"""

import importlib.util
import json
import os
import sys
import unittest
from datetime import date
from decimal import Decimal
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent.parent
FIXTURE = ROOT / "rust" / "apps" / "web" / "tests" / "fixtures" / "store_pg"


def _load_generator():
    """store_pg/generate.py をモジュールとして読み込む（main は動かさない。足された sys.path は戻す）。"""
    spec = importlib.util.spec_from_file_location("web_store_pg_generate", FIXTURE / "generate.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    saved = list(sys.path)
    try:
        spec.loader.exec_module(module)
    finally:
        sys.path[:] = saved
    return module


class StorePgFixtureTests(unittest.TestCase):
    """読み方の基準の道具の、Postgres の要らない部品を確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具のモジュールと例の文書を読む。"""
        cls.generator = _load_generator()
        cls.document = json.loads((FIXTURE / "cases.json").read_text(encoding="utf-8"))

    def test_rows_fill_every_column(self):
        """insert の行が全部の列を持ち、金属・日付が重ならないこと（表の一意の制約。足りなければ道具が止まる）。"""
        seen = set()
        for step in self.document["steps"]:
            for row in step.get("insert", []):
                params = self.generator.row_parameters(row)
                self.assertEqual(list(params), list(self.generator.ROW_COLUMNS))
                key = (row["metal_key"], row["snapshot_date"])
                self.assertNotIn(key, seen)
                seen.add(key)
        self.assertGreater(len(seen), 10)
        with self.assertRaises(SystemExit):
            self.generator.row_parameters({"metal_key": "gold"})
        with self.assertRaises(SystemExit):
            self.generator.row_parameters({**dict.fromkeys(self.generator.ROW_COLUMNS), "id": 1})

    def test_dates_and_prices_are_read_by_postgres(self):
        """入れる文は、日付と値段を文字のまま Postgres に読ませること（Rust のテストも同じ文で、$n の書き方）。"""
        sql = self.generator.INSERT_SQL
        self.assertIn("(:snapshot_date)::text::date", sql)
        self.assertIn("(:price_per_gram)::text::numeric", sql)
        self.assertIn("(:delta_from_previous)::text::numeric", sql)
        self.assertIn("table_name = 'metal_price_daily'", self.generator.COLUMNS_SQL)

    def test_steps_are_well_formed(self):
        """step は名前が重ならず、insert・sql・fn のどれか 1 つを持ち、load_history は日数と終わりの日を持つこと。"""
        self.generator.check_steps(self.document["steps"])
        functions = set()
        for step in self.document["steps"]:
            if "fn" not in step:
                continue
            functions.add(step["fn"])
            args, kwargs = self.generator.call_arguments(step)
            if step["fn"] == "load_history":
                self.assertEqual(args, [int(step["days"])])
                self.assertIsInstance(kwargs["end_date"], date)
            else:
                self.assertEqual((args, kwargs), ([], {}))
        self.assertEqual(functions, set(self.generator.FUNCTIONS))
        with self.assertRaises(SystemExit):
            self.generator.check_steps([{"name": "a", "fn": "load_latest_rows"}, {"name": "a", "sql": "SELECT 1"}])
        with self.assertRaises(SystemExit):
            self.generator.check_steps([{"name": "a", "fn": "store_snapshot"}])
        with self.assertRaises(SystemExit):
            self.generator.check_steps([{"name": "a", "fn": "load_latest_rows", "sql": "SELECT 1"}])

    def test_results_are_written_like_the_rust_test(self):
        """最新の行は鍵の順・値段は str(Decimal)（末尾の 0 を残す）、最古の日は isoformat か null で書くこと。"""
        rows = {
            "silver": SimpleNamespace(
                snapshot_date=date(2026, 11, 27), price_per_gram=Decimal("265.4321"), delta_from_previous=None
            ),
            "gold": SimpleNamespace(
                snapshot_date=date(2026, 11, 28),
                price_per_gram=Decimal("7123.0000"),
                delta_from_previous=Decimal("-0.0001"),
            ),
        }
        latest = self.generator.encode_result("load_latest_rows", rows)
        self.assertEqual(list(latest), ["gold", "silver"])
        self.assertEqual(
            latest["gold"],
            {"snapshot_date": "2026-11-28", "price_per_gram": "7123.0000", "delta_from_previous": "-0.0001"},
        )
        self.assertIsNone(latest["silver"]["delta_from_previous"])
        earliest = self.generator.encode_result("load_earliest_snapshot_date", date(2016, 11, 30))
        self.assertEqual(earliest, "2016-11-30")
        self.assertIsNone(self.generator.encode_result("load_earliest_snapshot_date", None))
        history = {"gold": [{"date": "2026-11-27", "price_per_gram": 1.5, "delta_from_previous": None}]}
        self.assertIs(self.generator.encode_result("load_history", history), history)

    def test_build_needs_a_database(self):
        """空の Postgres の接続先が無ければ、表を作る前に止まること（本物の DB を触らない）。"""
        with patch.dict(os.environ, {"USER_STATE_POSTGRES_DSN": ""}):
            with self.assertRaises(SystemExit):
                self.generator.build(self.document)


if __name__ == "__main__":
    unittest.main()
