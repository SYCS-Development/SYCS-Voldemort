"""定期の仕事の時刻の基準を作る道具（rust/apps/web/tests/fixtures/scheduler/。W3-5）のテスト。

道具は CI の「基準」でしか回らない。ここでは小さな例の文書を道具に通して、Rust のテストが頼りにする
決めごとを確かめる: 0 時の仕事の次の時刻、作れない式の文、間隔の仕事の最初の時刻、猶予を過ぎた回は
取りこぼし、_build_scheduler の 4 本の id と順と猶予、設定を環境変数の文字で書くこと、何度作っても同じ。
置いた例の文書の形も確かめる。

道具は別のプロセスで回す（環境変数を消して入れ直し、webapp/app.py を読み込むので、同じプロセスで回すとほかの
テストの環境を壊す）。
"""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIXTURE = ROOT / "rust" / "apps" / "web" / "tests" / "fixtures" / "scheduler"
GENERATOR = FIXTURE / "generate.py"
SHIPPED_CASES = FIXTURE / "cases.json"
MIDNIGHT = {"kind": "cron", "hour": "0", "minute": "0"}
DOCUMENT = {
    "cron": [
        {"name": "midnight", "hour": "0", "minute": "0", "previous": None, "now": "2026-11-28T21:15:30+09:00"},
        {"name": "too_big", "hour": "24", "minute": "0", "previous": None, "now": "2026-11-28T21:15:30+09:00"},
    ],
    "interval": [
        {
            "name": "first",
            "minutes": 30,
            "created": "2026-11-28T00:10:00.123456+09:00",
            "previous": None,
            "now": "2026-11-28T00:10:00.123456+09:00",
        }
    ],
    "runs": [
        {
            "name": "on_time",
            "trigger": MIDNIGHT,
            "next_run_time": "2026-11-29T00:00:00+09:00",
            "now": "2026-11-29T00:00:01+09:00",
            "misfire_grace_time": 3600,
            "coalesce": True,
        },
        {
            "name": "too_late",
            "trigger": MIDNIGHT,
            "next_run_time": "2026-11-27T00:00:00+09:00",
            "now": "2026-11-29T01:00:01+09:00",
            "misfire_grace_time": 3600,
            "coalesce": True,
        },
    ],
    "jobs": [
        {
            "name": "defaults",
            "consts": {},
            "created": "2026-11-28T00:00:05+09:00",
            "probes": ["2026-11-28T00:00:05+09:00"],
        }
    ],
}
JOB_IDS = [
    "jst_daily_metal_snapshot_and_forecast",
    "jst_intraday_forecast_refresh",
    "jst_daily_top_delta_push_notify",
    "jst_metalprice_auto_repair",
]


def _generate(document: dict) -> tuple[subprocess.CompletedProcess, str | None]:
    """例の文書を道具に通す（別のプロセスで）。書き出した基準の文字列も返す（失敗なら None）。"""
    with tempfile.TemporaryDirectory(prefix="scheduler-fixture-test-") as tmp:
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


class SchedulerFixtureTests(unittest.TestCase):
    """小さな例の文書を 2 回道具に通し、書き出したものを確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        """道具は重い（webapp/app.py を読み込む）ので、2 回だけ回す。"""
        cls.first, cls.first_text = _generate(DOCUMENT)
        cls.second, cls.second_text = _generate(DOCUMENT)

    def test_the_generator_succeeds_and_is_reproducible(self):
        """道具が 0 で終わり、2 回作って同じ文字になること。"""
        self.assertEqual(self.first.returncode, 0, self.first.stderr)
        self.assertIsNotNone(self.first_text)
        self.assertEqual(self.first_text, self.second_text)

    def test_triggers_answer_like_apscheduler(self):
        """0 時の仕事は次の 0 時、24 時は作れない（ValueError の文）、間隔の最初は作った時刻 + 30 分。"""
        data = json.loads(self.first_text or "{}")
        midnight, too_big = data["cron"]
        self.assertEqual(midnight["next"], "2026-11-29T00:00:00+09:00")
        self.assertIn("the last value (24) is higher than the maximum value (23)", too_big["error"])
        (first,) = data["interval"]
        self.assertEqual(first["start_date"], "2026-11-28T00:40:00.123456+09:00")
        self.assertEqual(first["next"], first["start_date"])

    def test_late_runs_are_missed_and_coalesced(self):
        """溜まった回は最後の 1 つだけ。猶予の内なら走り、過ぎれば取りこぼし。次は翌日の 0 時。"""
        data = json.loads(self.first_text or "{}")
        on_time, too_late = data["runs"]
        self.assertEqual(on_time["events"], [["2026-11-29T00:00:00+09:00", "executed"]])
        self.assertEqual(len(too_late["run_times"]), 3)
        self.assertEqual(too_late["submitted"], ["2026-11-29T00:00:00+09:00"])
        self.assertEqual(too_late["events"], [["2026-11-29T00:00:00+09:00", "missed"]])
        self.assertEqual(too_late["next_run_time"], "2026-11-30T00:00:00+09:00")

    def test_the_jobs_are_those_of_build_scheduler(self):
        """既定の設定で 4 本（この順・この id）。猶予と kwargs が同じで、設定は環境変数の文字で書くこと。"""
        data = json.loads(self.first_text or "{}")
        (defaults,) = data["jobs"]
        self.assertEqual([job["id"] for job in defaults["jobs"]], JOB_IDS)
        self.assertEqual([job["misfire_grace_time"] for job in defaults["jobs"]], [3600, 1800, 7200, 1800])
        self.assertTrue(all(job["coalesce"] and job["max_instances"] == 1 for job in defaults["jobs"]))
        self.assertEqual(defaults["env"]["FORECAST_REFRESH_EXTRA_HOURS_JST"], "6,12,18")
        self.assertEqual(defaults["env"]["METAL_AUTO_REPAIR_ENABLED"], "true")
        self.assertEqual(defaults["jobs"][1]["kwargs"], {"force_refresh": True})
        midnight_fires = defaults["jobs"][0]["fires"][0][1]
        self.assertEqual(
            midnight_fires,
            ["2026-11-29T00:00:00+09:00", "2026-11-30T00:00:00+09:00", "2026-12-01T00:00:00+09:00"],
        )

    def test_the_shipped_cases_are_well_formed(self):
        """置いた例の文書は 4 つの種類を持ち、種類ごとに名前が重ならないこと。"""
        document = json.loads(SHIPPED_CASES.read_text(encoding="utf-8"))
        for kind in ("cron", "interval", "runs", "jobs"):
            names = [case["name"] for case in document[kind]]
            self.assertTrue(names, kind)
            self.assertEqual(len(names), len(set(names)), kind)


if __name__ == "__main__":
    unittest.main()
