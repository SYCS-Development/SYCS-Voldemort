"""定期の仕事の時刻の基準（expected.json）を、本物の APScheduler と webapp/app.py から作る（W3-5）。

Rust の rust/apps/web/src/scheduler.rs と jobs.rs を、tests/scheduler_golden.rs が同じ入力で突き合わせる。
APScheduler は requirements.txt の版（3.11.3）。JST は ZoneInfo("Asia/Tokyo")（snapshot_service と同じ）。

- cron: CronTrigger(hour=…, minute=…, timezone=JST) の get_next_fire_time(previous, now)。
  作れない式は ValueError の文
- interval: IntervalTrigger(minutes=…, timezone=JST)（作った時刻 created に時計を止めて作る）の
  start_date と get_next_fire_time(previous, now)
- runs: Job._get_run_times(now) → まとめる（BaseScheduler._process_jobs の 1 行。関数の中にあって
  単独では呼べないので、ここだけ写した）→ run_coroutine_job（走らせ始めた時刻 started に時計を止め、
  misfire_grace_time を過ぎたかを決める）→ 次の時刻
- jobs: webapp/app.py の _build_scheduler() が登録する仕事（id・関数・kwargs・猶予・coalesce・
  max_instances と、本物のトリガの次の時刻を 3 つずつ）。設定は app.py の定数を差し替える
  （例の consts）。Rust のテストは、同じ設定を環境変数（基準の env）として読む

時刻は isoformat で書く。作り直すとき（CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/web/tests/fixtures/scheduler/generate.py
"""

import asyncio
import json
import sys
from datetime import datetime
from pathlib import Path
from typing import Any
from unittest.mock import patch
from zoneinfo import ZoneInfo

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import web_harness as harness  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/web/tests/fixtures/scheduler/generate.py"
JST = ZoneInfo("Asia/Tokyo")
# jobs の例の consts が差し替えてよい webapp/app.py の定数（ほかの名前は書き間違いとして止める）。
CONSTS = (
    "FORECAST_REFRESH_EXTRA_HOURS_JST",
    "FORECAST_REFRESH_MINUTE_JST",
    "PUSH_NOTIFY_HOUR_JST",
    "PUSH_NOTIFY_MINUTE_JST",
    "METAL_AUTO_REPAIR_ENABLED",
    "METAL_AUTO_REPAIR_INTERVAL_MINUTES",
    "METAL_AUTO_REPAIR_FORCE_FORECAST_REFRESH",
)
# 道具が既定で消す環境変数のうち、本番の既定に戻すもの（harness の FIXTURE_ENV は修復を止めている）。
PRODUCTION_ENV = {"METAL_AUTO_REPAIR_ENABLED": "true"}
# jobs の例で、次の時刻をいくつ続けて求めるか。
CHAIN = 3


def when(text: str | None) -> datetime | None:
    """isoformat の文字を時刻に（null は None）。"""
    return None if text is None else datetime.fromisoformat(text)


def iso(value: datetime | None) -> str | None:
    """時刻を isoformat に（None は null）。"""
    return None if value is None else value.isoformat()


def cron_trigger(spec: dict[str, Any]) -> Any:
    """CronTrigger(hour=…, minute=…, timezone=JST)。"""
    from apscheduler.triggers.cron import CronTrigger

    return CronTrigger(hour=spec["hour"], minute=spec["minute"], timezone=JST)


def interval_trigger(spec: dict[str, Any]) -> Any:
    """IntervalTrigger(minutes=…, timezone=JST)。作った時刻（start_date の元）は created に止める。"""
    from apscheduler.triggers.interval import IntervalTrigger

    with harness.frozen_clock(datetime.fromisoformat(spec["created"]), ("apscheduler.triggers.interval",)):
        return IntervalTrigger(minutes=spec["minutes"], timezone=JST)


def trigger_of(spec: dict[str, Any]) -> Any:
    """例のトリガ（kind が cron か interval）。"""
    return cron_trigger(spec) if spec["kind"] == "cron" else interval_trigger(spec)


def cron_case(case: dict[str, Any]) -> dict[str, Any]:
    """cron の例 1 つ（次の時刻か、作れない式の文）。"""
    try:
        trigger = cron_trigger(case)
    except ValueError as error:
        return {"name": case["name"], "error": str(error)}
    following = trigger.get_next_fire_time(when(case["previous"]), when(case["now"]))
    return {"name": case["name"], "next": iso(following)}


def interval_case(case: dict[str, Any]) -> dict[str, Any]:
    """interval の例 1 つ（最初の時刻と次の時刻）。"""
    trigger = interval_trigger(case)
    following = trigger.get_next_fire_time(when(case["previous"]), when(case["now"]))
    return {"name": case["name"], "start_date": iso(trigger.start_date), "next": iso(following)}


async def _noop() -> None:
    """登録だけする仕事（走っても何もしない）。"""


def run_case(case: dict[str, Any]) -> dict[str, Any]:
    """runs の例 1 つ（来ている時刻・まとめたもの・走ったか取りこぼしたか・次の時刻）。"""
    from apscheduler.events import EVENT_JOB_EXECUTED, EVENT_JOB_MISSED
    from apscheduler.executors.base import run_coroutine_job
    from apscheduler.job import Job
    from apscheduler.schedulers.asyncio import AsyncIOScheduler

    trigger = trigger_of(case["trigger"])
    job = Job(
        AsyncIOScheduler(timezone=JST),
        id="fixture",
        func=_noop,
        trigger=trigger,
        executor="default",
        args=(),
        kwargs={},
        name="fixture",
        misfire_grace_time=case["misfire_grace_time"],
        coalesce=case["coalesce"],
        max_instances=1,
        next_run_time=when(case["next_run_time"]),
    )
    now = when(case["now"])
    run_times = job._get_run_times(now)
    # BaseScheduler._process_jobs の `run_times = run_times[-1:] if run_times and job.coalesce else run_times`。
    submitted = run_times[-1:] if run_times and job.coalesce else run_times
    events = []
    if submitted:
        started = when(case.get("started") or case["now"])
        with harness.frozen_clock(started, ("apscheduler.executors.base",)):
            events = asyncio.run(run_coroutine_job(job, "default", submitted, "fixture"))
    codes = {EVENT_JOB_MISSED: "missed", EVENT_JOB_EXECUTED: "executed"}
    following = trigger.get_next_fire_time(submitted[-1], now) if submitted else None
    return {
        "name": case["name"],
        "run_times": [iso(value) for value in run_times],
        "submitted": [iso(value) for value in submitted],
        "events": [[iso(event.scheduled_run_time), codes[event.code]] for event in events],
        "next_run_time": iso(following),
    }


class RecordingScheduler:
    """AsyncIOScheduler の代わり。add_job に渡されたもの（本物のトリガ）を控える。"""

    def __init__(self, *, timezone: Any = None) -> None:
        """控えを空で始める。"""
        self.timezone = timezone
        self.jobs: list[tuple[Any, Any, dict[str, Any]]] = []

    def add_job(self, func: Any, trigger: Any, **kwargs: Any) -> None:
        """登録された 1 件を控える。"""
        self.jobs.append((func, trigger, kwargs))


def chain(trigger: Any, probe: datetime) -> list[str | None]:
    """probe から始めて、次の時刻を CHAIN 個続けて求める（2 つ目からは前の時刻を previous と now に渡す）。"""
    fires: list[str | None] = []
    previous = None
    now = probe
    for _ in range(CHAIN):
        following = trigger.get_next_fire_time(previous, now)
        fires.append(iso(following))
        if following is None:
            break
        previous = following
        now = following
    return fires


def env_of(consts: dict[str, Any]) -> dict[str, str]:
    """差し替えた定数を、Rust が読む環境変数の文字にする（並びは , でつなぐ、真偽は true/false）。"""
    env = {}
    for name, value in consts.items():
        if isinstance(value, bool):
            env[name] = "true" if value else "false"
        elif isinstance(value, list):
            env[name] = ",".join(value)
        else:
            env[name] = str(value)
    return dict(sorted(env.items()))


def jobs_case(web: Any, case: dict[str, Any]) -> dict[str, Any]:
    """jobs の例 1 つ（定数を差し替えて _build_scheduler() を呼び、登録されたものを控える）。"""
    unknown = sorted(set(case["consts"]) - set(CONSTS))
    if unknown:
        raise SystemExit(f"{case['name']}: 差し替えられない定数 {', '.join(unknown)}")
    consts = {name: getattr(web, name) for name in CONSTS}
    consts.update(case["consts"])
    with (
        patch.object(web, "AsyncIOScheduler", RecordingScheduler),
        patch.multiple(web, **consts),
        harness.frozen_clock(datetime.fromisoformat(case["created"]), ("apscheduler.triggers.interval",)),
    ):
        scheduler = web._build_scheduler()
    jobs = []
    for func, trigger, kwargs in scheduler.jobs:
        jobs.append(
            {
                "id": kwargs["id"],
                "func": func.__name__,
                "kwargs": kwargs.get("kwargs"),
                "misfire_grace_time": kwargs["misfire_grace_time"],
                "coalesce": kwargs["coalesce"],
                "max_instances": kwargs["max_instances"],
                "trigger": type(trigger).__name__,
                "fires": [[probe, chain(trigger, datetime.fromisoformat(probe))] for probe in case["probes"]],
            }
        )
    return {"name": case["name"], "created": case["created"], "env": env_of(consts), "jobs": jobs}


def check_names(document: dict[str, Any]) -> None:
    """種類ごとに、例の名前が重ならないこと（Rust のテストは同じ順に回す）。"""
    for kind in ("cron", "interval", "runs", "jobs"):
        names = [case["name"] for case in document[kind]]
        duplicated = sorted({name for name in names if names.count(name) > 1})
        if duplicated:
            raise SystemExit(f"{kind} の例の名前が重なっている: {', '.join(duplicated)}")


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る。"""
    check_names(document)
    web, _env = harness.load_web(PRODUCTION_ENV)
    return {
        "generated_by": GENERATED_BY,
        "cron": [cron_case(case) for case in document["cron"]],
        "interval": [interval_case(case) for case in document["interval"]],
        "runs": [run_case(case) for case in document["runs"]],
        "jobs": [jobs_case(web, case) for case in document["jobs"]],
    }


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    document = json.loads(source.read_text(encoding="utf-8"))
    harness.write_json(target, build(document))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
