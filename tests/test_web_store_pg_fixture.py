"""Web の値段の置き場の読み書きの基準を作る道具（rust/apps/web/tests/fixtures/store_pg/。W3-3・W3-5）のテスト。

道具は空の Postgres が要るので、CI の「基準」でしか最後まで回らない。ここでは Postgres の要らない部品（行の
そろえ方・入れる文・step の形と確かめ・関数の引数・答えの書き方・偽物）だけを確かめる。Rust のテスト
（tests/store_pg_golden.rs）は、同じ文で行を入れ、同じ書き方で答えを比べるので、ここが崩れると基準と食い違う。

道具のモジュールは読み込んで呼ぶ（webapp は関数の中でしか読み込まないので、ほかのテストの環境を壊さない）。
偽物は、差し替える patch の中身（patch の new）を直に呼ぶ（webapp を読み込まずに済む）。
"""

import asyncio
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
    sys.modules[spec.name] = module
    try:
        spec.loader.exec_module(module)
    finally:
        sys.path[:] = saved
    return module


class StorePgFixtureTests(unittest.TestCase):
    """読み書きの基準の道具の、Postgres の要らない部品を確かめる。"""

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
        self.assertIn("ORDER BY id", self.generator.TABLE_SQL)

    def test_steps_are_well_formed(self):
        """step は名前が重ならず、insert・sql・fn のどれか 1 つを持ち、関数ごとの引数が揃うこと。"""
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
            elif step["fn"] == "store_snapshot":
                self.assertEqual(args, [date.fromisoformat(step["snapshot_date"])])
                self.assertEqual(kwargs, {"skip_if_exists": step["skip_if_exists"]})
            elif step["fn"] == "repair_metalprice_integrity":
                self.assertEqual(args, [])
                self.assertEqual(set(kwargs), {"force_forecast_refresh"})
                self.assertIn("now", step)
            else:
                self.assertEqual((args, kwargs), ([], {}))
        self.assertEqual(functions, set(self.generator.FUNCTIONS))
        with self.assertRaises(SystemExit):
            self.generator.check_steps([{"name": "a", "fn": "load_latest_rows"}, {"name": "a", "sql": "SELECT 1"}])
        with self.assertRaises(SystemExit):
            self.generator.check_steps([{"name": "a", "fn": "not_a_function"}])
        with self.assertRaises(SystemExit):
            self.generator.check_steps([{"name": "a", "fn": "load_latest_rows", "sql": "SELECT 1"}])
        with self.assertRaises(SystemExit):
            self.generator.check_steps([{"name": "a", "fn": "repair_metalprice_integrity"}])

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

    def test_written_rows_and_errors_are_encoded_in_order(self):
        """書いた行は返した順（値段は str(Decimal)）、例外は型の名前と文、数はそのまま書くこと。"""
        records = [
            SimpleNamespace(
                metal_key="silver",
                snapshot_date=date(2027, 1, 6),
                price_per_gram=Decimal("151.0001"),
                delta_from_previous=Decimal("1.0001"),
            ),
            SimpleNamespace(
                metal_key="gold",
                snapshot_date=date(2027, 1, 6),
                price_per_gram=Decimal("1.0000"),
                delta_from_previous=None,
            ),
        ]
        encoded = self.generator.encode_result("store_snapshot", records)
        self.assertEqual([row["metal_key"] for row in encoded], ["silver", "gold"])
        self.assertEqual(encoded[0]["price_per_gram"], "151.0001")
        self.assertIsNone(encoded[1]["delta_from_previous"])
        stats = {"rows_scanned": 3}
        self.assertIs(self.generator.encode_result("repair_metalprice_integrity", stats), stats)
        self.assertEqual(
            self.generator.encode_error(RuntimeError("すべての金属価格の取得に失敗した。")),
            {"error": {"type": "RuntimeError", "message": "すべての金属価格の取得に失敗した。"}},
        )

    def test_the_fakes_answer_from_the_step_and_record_calls(self):
        """偽物は step の値段と予測を返し、決めた例外を投げ、呼ばれた形（Rust と同じ）を控えること。"""
        calls: list = []
        step = {"prices": {"XAU": 10300, "XAG": 153.5}, "stored_forecast": {"as_of_date": "2027-01-11"}}
        patchers = self.generator.fakes(step, calls)
        self.assertEqual(len(patchers), 3, "now の無い step は時計を止めない")
        fetch, load_stored, refresh = (patcher.new for patcher in patchers)
        self.assertEqual(asyncio.run(fetch(["XAU", "XAG", "XPT"])), {"XAU": 10300.0, "XAG": 153.5})
        self.assertEqual(asyncio.run(load_stored(None, days=7)), {"as_of_date": "2027-01-11"})
        self.assertIsNone(asyncio.run(refresh(None, horizon_days=7)))
        self.assertEqual(
            calls,
            [
                {"fn": "fetch_metal_prices_per_gram", "codes": ["XAU", "XAG", "XPT"]},
                {"fn": "load_stored_weekly_forecast", "days": 7},
                {"fn": "refresh_weekly_forecast_cache", "horizon_days": 7},
            ],
        )
        failing = {
            "now": "2027-01-11T00:30:00+09:00",
            "prices_raise": {"$raise": "ConnectionError", "message": "届かない"},
            "refresh_raise": {"$raise": "RuntimeError", "message": "作り直せない"},
        }
        patchers = self.generator.fakes(failing, [])
        self.assertEqual(len(patchers), 4, "now のある step は時計も止める")
        with self.assertRaises(ConnectionError):
            asyncio.run(patchers[0].new(["XAU"]))
        with self.assertRaises(RuntimeError):
            asyncio.run(patchers[2].new(None, horizon_days=7))
        with self.assertRaises(SystemExit):
            self.generator.raise_for({"$raise": "SystemExit"})

    def test_build_needs_a_database(self):
        """空の Postgres の接続先が無ければ、表を作る前に止まること（本物の DB を触らない）。"""
        with patch.dict(os.environ, {"USER_STATE_POSTGRES_DSN": ""}):
            with self.assertRaises(SystemExit):
                self.generator.build(self.document)


if __name__ == "__main__":
    unittest.main()
