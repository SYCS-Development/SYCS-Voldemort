"""SQL エディタの基準を作る道具（rust/apps/admin/tests/fixtures/sql_split・sql_api・sql_cells。A10）のテスト。

道具は CI の「基準」でしか回らず、そこで壊れても、何が壊れたかは基準の差分からしか読めない。ここでは、リポジトリの
cases.json のまま道具を 2 回ずつ通し、次を確かめる（sql_cells は本物の Postgres が要るので、中身の形だけ）:

- 最後まで回り、2 回作ってバイトまで同じこと（経過のミリ秒の時計を止めているか。時刻・乱数を例で決めているか）
- 全部の例が同じ並びで書かれること（Rust のテストは並びと名前で突き合わせる）
- いちばん大事な、読み取り専用の宣言・成功しても必ず巻き戻すこと・書き込みだけ確定すること・止めるための印を文の前に
  覚えて終わったら消すこと・トランザクションの外の VACUUM が、偽物に届いた操作の並びに出ていること
- Python の `re` の見方の表（空白・語の文字・大文字小文字の無視）が、基準に書かれていること

道具は別のプロセスで回す（import の前に環境変数を消して入れ直し、webapp_admin/app.py を読み込むので、同じプロセスで
回すと、ほかのテストが入れた環境を壊す）。
"""

import json
import os
import py_compile
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIXTURES = ROOT / "rust" / "apps" / "admin" / "tests" / "fixtures"
SPLIT = FIXTURES / "sql_split"
API = FIXTURES / "sql_api"
CELLS = FIXTURES / "sql_cells"
KNOWN_STEP_KEYS = {"method", "target", "json", "loose", "pick_table", "within_seconds"}


def _generate(fixture: Path) -> tuple[subprocess.CompletedProcess, str | None]:
    """リポジトリの cases.json を道具に通す（別のプロセスで）。書き出した基準の文字列も返す。"""
    with tempfile.TemporaryDirectory(prefix="admin-sql-fixture-test-") as tmp:
        output = Path(tmp) / "expected.json"
        done = subprocess.run(
            [sys.executable, str(fixture / "generate.py"), str(fixture / "cases.json"), str(output)],
            cwd=ROOT,
            env={**os.environ, "PYTHONIOENCODING": "utf-8"},
            capture_output=True,
            encoding="utf-8",
            timeout=900,
        )
        text = output.read_text(encoding="utf-8") if output.exists() else None
    return done, text


class SqlSplitFixtureTests(unittest.TestCase):
    """sql_split/generate.py（純粋な関数と Python の re の見方の表）を 2 回通して確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具は重い（webapp_admin を読み込む）ので、2 回だけ回して使い回す。"""
        cls.first, cls.first_text = _generate(SPLIT)
        cls.second, cls.second_text = _generate(SPLIT)
        cls.output = json.loads(cls.first_text) if cls.first_text else {}
        cls.document = json.loads((SPLIT / "cases.json").read_text(encoding="utf-8"))

    def test_the_generator_succeeds_and_is_stable(self):
        """道具が最後まで回り、2 回作ってバイトまで同じであること（同じでなければ、CI の「基準」が落ち続ける）。"""
        self.assertEqual(self.first.returncode, 0, self.first.stderr)
        self.assertEqual(self.second.returncode, 0, self.second.stderr)
        self.assertEqual(self.first_text, self.second_text)

    def test_every_case_is_written_in_order(self):
        """cases.json の節ごとに、全部の例が同じ並びで書かれること。"""
        for section in ("statements", "comments", "non_transactional", "affected", "clamp", "cells", "decimals"):
            want = self.document[section]
            got = [entry[0] for entry in self.output[section]]
            self.assertEqual(got, want, section)

    def test_the_read_only_escape_hatch_is_recognised_narrowly(self):
        """トランザクションの外へ逃がす文は、書き込みで 1 文のときだけ（守りの外に出る文を増やさない）。"""
        found = {entry[0]: entry[1] for entry in self.output["non_transactional"]}
        self.assertTrue(found["VACUUM"])
        self.assertTrue(found["CREATE INDEX CONCURRENTLY idx ON t(a)"])
        self.assertFalse(found["VACUUMX"])
        self.assertFalse(found["SELECT 1"])
        self.assertFalse(found["DROP TABLE t"])
        by_input = {(json.dumps(entry[0]), entry[1]): entry[2] for entry in self.output["is_non_transactional"]}
        self.assertTrue(by_input[(json.dumps(["VACUUM"]), True)])
        self.assertFalse(by_input[(json.dumps(["VACUUM"]), False)])
        self.assertFalse(by_input[(json.dumps(["VACUUM", "VACUUM"]), True)])

    def test_statements_are_not_split_inside_quotes_and_comments(self):
        """文字列・引用した識別子・ドル引用・コメントの中の ; では切らないこと。"""
        found = {entry[0]: entry[1] for entry in self.output["statements"]}
        self.assertEqual(found["SELECT ';'; SELECT 2;"], ["SELECT ';'", "SELECT 2"])
        self.assertEqual(found["SELECT $$a;b$$; SELECT 2"], ["SELECT $$a;b$$", "SELECT 2"])
        self.assertEqual(found["-- just a comment\n;"], [])

    def test_the_character_tables_are_written(self):
        """Python の re の見方の表（全部の文字について）が書かれ、例外の文字が入っていること。"""
        table = self.output["ignorecase"]
        self.assertIn(0x130, table["i"])
        self.assertIn(0x17F, table["s"])
        self.assertIn(0x212A, table["k"])
        self.assertTrue(self.output["space"])
        self.assertTrue(self.output["word"])

    def test_sources_and_servers_are_written(self):
        """接続先の組み立て（環境変数 → DSN → 接続先）が、例ごとに書かれていること。"""
        self.assertEqual(len(self.output["sources"]), len(self.document["sources"]))
        first = self.output["sources"][0]
        self.assertEqual([label for label, _ in first["sources"]], ["貴金属価格", "ユーザー状態監査"])
        raised = [entry for entry in self.output["servers"] if isinstance(entry[1], dict)]
        self.assertTrue(raised, "読めない DSN の例が、例外の型で書かれていること")


class SqlApiFixtureTests(unittest.TestCase):
    """sql_api/generate.py（5 本の経路を偽物の asyncpg の接続で回す）を 2 回通して確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具は重い（webapp_admin/app.py を読み込む）ので、2 回だけ回して使い回す。"""
        cls.first, cls.first_text = _generate(API)
        cls.second, cls.second_text = _generate(API)
        cls.output = json.loads(cls.first_text) if cls.first_text else {}
        cls.document = json.loads((API / "cases.json").read_text(encoding="utf-8"))

    def _steps(self, name: str) -> list:
        """その名前の例の、要求ごとの答え。"""
        found = [case for case in self.output.get("cases", []) if case["name"] == name]
        self.assertEqual(len(found), 1, name)
        return found[0]["steps"]

    def _ops(self, name: str, index: int = 0) -> list[str]:
        """その例の、偽物の接続に届いた操作の名前の並び。"""
        return [call["fn"] for call in self._steps(name)[index]["calls"]]

    def test_the_generator_succeeds_and_is_stable(self):
        """道具が最後まで回り、2 回作ってバイトまで同じであること（elapsedMs の時計を止めていること）。"""
        self.assertEqual(self.first.returncode, 0, self.first.stderr)
        self.assertEqual(self.second.returncode, 0, self.second.stderr)
        self.assertEqual(self.first_text, self.second_text)

    def test_every_case_is_written_in_order(self):
        """全部の例が同じ並びで書かれ、要求の数も同じであること。"""
        want = [case["name"] for case in self.document["cases"]]
        got = [case["name"] for case in self.output["cases"]]
        self.assertEqual(got, want)
        for case, source in zip(self.output["cases"], self.document["cases"]):
            self.assertEqual(len(case["steps"]), len(source["steps"]), case["name"])

    def test_read_only_is_declared_and_always_rolled_back(self):
        """既定は読み取り専用で始め、成功しても必ず巻き戻し、確定しないこと。"""
        ops = self._ops("query_select_default")
        self.assertEqual(ops[0], "connect")
        self.assertIn("transaction", ops)
        calls = self._steps("query_select_default")[0]["calls"]
        transaction = [call for call in calls if call["fn"] == "transaction"]
        self.assertEqual(transaction, [{"fn": "transaction", "readonly": True}])
        self.assertIn("rollback", ops)
        self.assertNotIn("commit", ops)
        self.assertEqual(ops[-1], "close")
        self.assertFalse(self._steps("query_select_default")[0]["response"]["json"]["committed"])

    def test_a_read_only_update_is_not_committed(self):
        """読み取り専用のまま UPDATE を投げても、確定しないこと（write が偽・0・無いときは全部読み取り専用）。"""
        for name in ("query_readonly_update_is_rolled_back", "query_write_zero_is_read"):
            ops = self._ops(name)
            self.assertIn("rollback", ops, name)
            self.assertNotIn("commit", ops, name)
            self.assertFalse(self._steps(name)[0]["response"]["json"]["committed"], name)

    def test_write_mode_commits_only_when_asked(self):
        """write が真のときだけ、読み取り専用を宣言せず、確定すること。"""
        for name in ("query_write_commit", "query_write_string_is_truthy"):
            calls = self._steps(name)[0]["calls"]
            self.assertIn({"fn": "transaction", "readonly": False}, calls, name)
            self.assertIn("commit", [call["fn"] for call in calls], name)
            self.assertTrue(self._steps(name)[0]["response"]["json"]["committed"], name)

    def test_a_failed_statement_rolls_back_and_stops(self):
        """途中の文が失敗したら、巻き戻して、そこまでの結果とエラーの位置を返すこと。"""
        step = self._steps("query_error_mid_batch")[0]
        self.assertIn("rollback", [call["fn"] for call in step["calls"]])
        self.assertNotIn("commit", [call["fn"] for call in step["calls"]])
        body = step["response"]["json"]
        self.assertFalse(body["committed"])
        self.assertEqual(body["error"]["statementIndex"], 1)
        self.assertEqual(body["error"]["sqlstate"], "23505")
        self.assertEqual(len(body["results"]), 1)

    def test_a_timeout_is_reported_with_the_borrowed_sqlstate(self):
        """手元の時間切れは、巻き戻して「N 秒で打ち切りました。」（57014 を借りる）で返すこと。"""
        step = self._steps("query_timeout_second_statement")[0]
        body = step["response"]["json"]
        self.assertEqual(body["error"]["message"], "4 秒で打ち切りました。")
        self.assertEqual(body["error"]["sqlstate"], "57014")
        self.assertEqual(body["error"]["statementIndex"], 1)
        self.assertIn("rollback", [call["fn"] for call in step["calls"]])
        self.assertFalse(body["committed"])

    def test_the_token_is_remembered_before_the_statements_and_forgotten_after(self):
        """止めるための印を、文を流す前に覚え（cancel が効く）、終わったら消すこと（失敗・打ち切りでも）。"""
        step = self._steps("query_token_registered_before_running")[0]
        prepares = [call for call in step["calls"] if call["fn"] == "prepare"]
        self.assertTrue(prepares)
        for call in prepares:
            self.assertEqual(call["running"], [["tok-1", "db.internal:5432/appuser", "appdb", 777]])
        self.assertEqual(step["running"], [])
        for name in ("query_crash_in_statement", "query_start_error", "query_outside_crash"):
            self.assertEqual(self._steps(name)[0]["running"], [], name)
        self.assertEqual(self._ops("query_crash_in_statement")[-1], "close")

    def test_vacuum_runs_outside_the_transaction_only_in_write_mode(self):
        """書き込みで 1 文だけの VACUUM は、トランザクションを張らずに流し、後始末をすること。"""
        outside = self._steps("query_outside_vacuum")[0]
        ops = [call["fn"] for call in outside["calls"]]
        self.assertNotIn("transaction", ops)
        self.assertIn("execute", ops)
        self.assertEqual(ops[-1], "close")
        self.assertEqual(outside["running"], [])
        self.assertTrue(outside["response"]["json"]["outsideTransaction"])
        for name in ("query_vacuum_in_read_mode", "query_two_vacuums_write"):
            self.assertIn("transaction", self._ops(name), name)
            self.assertNotIn("outsideTransaction", self._steps(name)[0]["response"]["json"], name)

    def test_cancel_stops_the_registered_backend_from_another_connection(self):
        """止めるは、覚えた pid を、別の接続で pg_cancel_backend に渡すこと。"""
        step = self._steps("cancel_running_query")[0]
        fetchval = [call for call in step["calls"] if call["fn"] == "fetchval"]
        self.assertEqual(len(fetchval), 1)
        self.assertEqual(fetchval[0]["args"], [777])
        self.assertEqual(fetchval[0]["query"], "SELECT pg_cancel_backend($1)")
        self.assertTrue(step["response"]["json"]["cancelled"])
        self.assertEqual(self._ops("cancel_unknown_token")[:1], [])

    def test_every_run_is_logged_with_who_and_what(self):
        """誰が何を投げたかの記録が、文を流すたびに 1 件残ること。"""
        log = self._steps("query_select_default")[0]["log"]
        self.assertEqual(len(log), 1)
        self.assertIn("user=4242", log[0])
        self.assertIn("mode=read", log[0])
        self.assertIn("sql=SELECT 1", log[0])
        self.assertIn("mode=write", self._steps("query_write_commit")[0]["log"][0])
        self.assertEqual(self._steps("query_unknown_server")[0]["log"], [])

    def test_elapsed_time_is_stopped(self):
        """経過のミリ秒が、時計を止めて 0.0 になっていること。"""
        body = self._steps("query_select_default")[0]["response"]["body"]
        self.assertIn('"elapsedMs":0.0', body)


class SqlCellsFixtureTests(unittest.TestCase):
    """sql_cells（本物の Postgres が要る）の例の書き方と、道具の構文。Postgres に当てた答えは CI の「基準」が作る。"""

    @classmethod
    def setUpClass(cls) -> None:
        """例の文書を読む。"""
        cls.document = json.loads((CELLS / "cases.json").read_text(encoding="utf-8"))

    def test_the_generator_compiles(self):
        """道具の構文が通ること（本物の Postgres が無い環境でも、書き間違いは見つかる）。"""
        with tempfile.TemporaryDirectory(prefix="admin-sql-cells-compile-") as tmp:
            py_compile.compile(str(CELLS / "generate.py"), cfile=str(Path(tmp) / "generate.pyc"), doraise=True)

    def test_case_names_are_unique(self):
        """例の名前が重ならないこと（Rust のテストは名前と並びで引く）。"""
        for section in ("cells", "live"):
            names = [case["name"] for case in self.document[section]]
            self.assertEqual(len(names), len(set(names)), section)

    def test_every_cell_case_is_one_select(self):
        """cells の例は、1 つの文で、読み取り専用のトランザクションの中で流せるもの（書き込みの文を入れない）。"""
        for case in self.document["cells"]:
            sql = case["sql"].lstrip().upper()
            self.assertTrue(sql.startswith("SELECT"), case["name"])
            self.assertNotIn(";", case["sql"], case["name"])

    def test_live_steps_use_only_known_keys(self):
        """live の要求は、Rust のテストが読める鍵だけを使うこと（知らない鍵は黙って無視されてしまう）。"""
        for case in self.document["live"]:
            self.assertIn("setup", case, case["name"])
            if "cancel_scenario" in case:
                scenario = case["cancel_scenario"]
                self.assertEqual(set(scenario), {"marker", "query", "cancel", "again"}, case["name"])
                self.assertIn(scenario["marker"], scenario["query"]["json"]["sql"].replace(" ", ""))
                steps = [scenario["query"], scenario["cancel"], scenario["again"]]
            else:
                steps = case["steps"]
            for step in steps:
                self.assertLessEqual(set(step), KNOWN_STEP_KEYS, case["name"])
                self.assertIn(step["method"], ("GET", "POST"), case["name"])

    def test_live_covers_the_safety_behaviours(self):
        """読み取り専用で書き込めないこと・書き込みで確定すること・打ち切り・止めるの例が、全部あること。"""
        names = {case["name"] for case in self.document["live"]}
        for want in (
            "live_readonly_blocks_writes",
            "live_write_commits_and_rolls_back",
            "live_outside_transaction",
            "live_timeout_is_cut",
            "live_client_timeout_cancels_the_backend",
            "live_cancel_stops_a_running_query",
        ):
            self.assertIn(want, names)


if __name__ == "__main__":
    unittest.main()
