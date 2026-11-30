"""Bot のステータス欄（B12）の基準（expected.json）を、本物の Python で作る。

Rust の Bot（rust/apps/bot）の tests/status_golden.rs が読む。例は cases.json に 2 つの節で書く:

- texts: 本物の events.background_tasks._format_status_text(cpu, mem, latency) の答え（OverflowError なら
  その型の名前）と、その文字を discord.py 2.7.1 の Client.change_presence(activity=discord.Game(name=文字)) に
  渡したときに、ゲートウェイへ送る文字（op 3）。送る口（DiscordWebSocket.send）だけを、文字を覚える偽物に替える
  （組み立てと JSON の書き方〔utils._to_json。本番は orjson〕は本物）
- cpu_sequences: 偽物の /proc（stat・meminfo）を本物の psutil 7.2.2 の PROCFS_PATH に向け、手順ごとにファイルを
  書き換えて、引数なしの psutil.cpu_percent() と psutil.virtual_memory().percent を、その順に呼んだ答え。
  差の起点（psutil._last_cpu_times）は、import したときと同じく baseline の stat で作る（null なら空）

数の例は {"float": repr の文字}・{"int": 整数}・null（None）で書く。答えの小数は repr の文字。
2 回作るとバイトまで同じになる（時刻・乱数・置き場の名前は答えに出ない）。

作り直すとき（本番と同じ依存 requirements.txt で。CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/bot/tests/fixtures/status_text/generate.py [cases.json] [expected.json]
"""

import asyncio
import functools
import json
import os
import sys
import tempfile
import threading
import warnings
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Callable

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]
CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/bot/tests/fixtures/status_text/generate.py"


def prepare_environment() -> None:
    """リポジトリの Python を読めるようにし、読み込みで書き出す置き場を一時ディレクトリに向ける。

    events.background_tasks を読み込むと config.py も読み込まれ、ffmpeg を探しに行く。基準には関係ないので、
    取りに行かせない（DJAUDIO_AUTO_INSTALL_FFMPEG=0）。
    """
    sys.path.insert(0, str(ROOT))
    os.environ.setdefault("SETTINGS_DIR", tempfile.mkdtemp(prefix="bot-status-fixture-"))
    os.environ.setdefault("DJAUDIO_CACHE_DIR", tempfile.mkdtemp(prefix="bot-status-fixture-cache-"))
    os.environ.setdefault("TTS_BASE_URL", "http://127.0.0.1:9")
    os.environ.setdefault("DJAUDIO_AUTO_INSTALL_FFMPEG", "0")


def check_cases(document: dict[str, Any]) -> None:
    """例の文書の形を確かめる（名前が重ならない・数の書き方・手順がある）。崩れていれば止める。"""
    for section in ("texts", "cpu_sequences"):
        names = [case["name"] for case in document[section]]
        if len(names) != len(set(names)):
            raise SystemExit(f"{section} の名前が重なっている")
    for case in document["texts"]:
        for key in ("cpu", "mem"):
            if case[key] is None:
                raise SystemExit(f"{case['name']}: {key} は数で書く")
        for key in ("cpu", "mem", "latency"):
            value_of(case[key])
    for sequence in document["cpu_sequences"]:
        if not sequence["steps"]:
            raise SystemExit(f"{sequence['name']}: 手順が無い")


def value_of(spec: Any) -> Any:
    """例の数の書き方（{"float": 文字}・{"int": 整数}・null）を Python の値にする。"""
    if spec is None:
        return None
    if set(spec) == {"float"}:
        return float(spec["float"])
    if set(spec) == {"int"} and isinstance(spec["int"], int):
        return int(spec["int"])
    raise SystemExit(f"数の書き方が分からない: {spec!r}")


def attempt(action: Callable[[], Any]) -> dict[str, Any]:
    """1 つを呼び、{"value": 答え} か {"error": 例外の型の名前} にする。"""
    try:
        return {"value": action()}
    except Exception as exc:  # noqa: BLE001 - 失敗することも基準に書く
        return {"error": type(exc).__name__}


def sent_payloads(text: str) -> list[str]:
    """discord.py の Client.change_presence に Game(name=text) を渡し、ゲートウェイへ送った文字を集める。"""
    import discord
    from discord.gateway import DiscordWebSocket

    sent: list[str] = []

    async def send(data: str) -> None:
        """DiscordWebSocket.send の代わり（送らずに覚える）。"""
        sent.append(data)

    ws = SimpleNamespace(PRESENCE=DiscordWebSocket.PRESENCE, send=send)
    ws.change_presence = functools.partial(DiscordWebSocket.change_presence, ws)
    client = SimpleNamespace(ws=ws, _connection=SimpleNamespace(guilds=[]))
    asyncio.run(discord.Client.change_presence(client, activity=discord.Game(name=text)))
    return sent


def run_texts(cases: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """_format_status_text の答えと、その文字で送る op 3。"""
    from events.background_tasks import _format_status_text

    out = []
    for case in cases:
        cpu, mem, latency = (value_of(case[key]) for key in ("cpu", "mem", "latency"))
        try:
            text = _format_status_text(cpu, mem, latency)
        except Exception as exc:  # noqa: BLE001 - 例外になることも基準に書く
            out.append({"name": case["name"], "error": type(exc).__name__})
            continue
        payloads = sent_payloads(text)
        if len(payloads) != 1:
            raise SystemExit(f"{case['name']}: 送った文字が 1 つでない（{len(payloads)} 個）")
        out.append({"name": case["name"], "text": text, "payload": payloads[0]})
    return out


def put(path: Path, text: str | None) -> None:
    """ファイルを書く（None なら消す）。"""
    if text is None:
        path.unlink(missing_ok=True)
    else:
        path.write_bytes(text.encode("utf-8"))


def cpu_now(psutil: Any) -> str:
    """引数なしの cpu_percent()（前に呼んでからの差）の repr。"""
    return repr(psutil.cpu_percent())


def memory_now(psutil: Any) -> str:
    """virtual_memory().percent の repr（足りない項目の警告は黙らせる）。"""
    with warnings.catch_warnings():
        warnings.simplefilter("ignore")
        return repr(psutil.virtual_memory().percent)


def run_sequence(psutil: Any, proc: Path, sequence: dict[str, Any]) -> list[dict[str, Any]]:
    """1 つの並びを回す（差の起点を作り直してから、手順ごとにファイルを書き換えて測る）。"""
    psutil._last_cpu_times.clear()
    baseline = sequence["baseline"]
    if baseline is not None:
        # psutil を import したときと同じ（_last_cpu_times = {tid: cpu_times()}）。
        put(proc / "stat", baseline)
        psutil._last_cpu_times[threading.current_thread().ident] = psutil.cpu_times()
    steps = []
    for step in sequence["steps"]:
        put(proc / "stat", step["stat"])
        put(proc / "meminfo", step["meminfo"])
        cpu = attempt(functools.partial(cpu_now, psutil))
        memory = attempt(functools.partial(memory_now, psutil))
        steps.append({"cpu_percent": cpu, "memory_percent": memory})
    return steps


def run_cpu_sequences(sequences: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """偽物の /proc を本物の psutil に読ませた並び（終わったら PROCFS_PATH と差の起点を元に戻す）。"""
    import psutil

    saved_path = psutil.PROCFS_PATH
    saved_last = dict(psutil._last_cpu_times)
    out = []
    try:
        for sequence in sequences:
            with tempfile.TemporaryDirectory(prefix="bot-status-proc-") as tmp:
                psutil.PROCFS_PATH = tmp
                steps = run_sequence(psutil, Path(tmp), sequence)
            out.append({"name": sequence["name"], "steps": steps})
    finally:
        psutil.PROCFS_PATH = saved_path
        psutil._last_cpu_times.clear()
        psutil._last_cpu_times.update(saved_last)
    return out


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る。"""
    check_cases(document)
    return {
        "generated_by": GENERATED_BY,
        "texts": run_texts(document["texts"]),
        "cpu_sequences": run_cpu_sequences(document["cpu_sequences"]),
    }


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    prepare_environment()
    document = json.loads(source.read_text(encoding="utf-8"))
    text = json.dumps(build(document), ensure_ascii=False, indent=1) + "\n"
    target.write_bytes(text.encode("utf-8"))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
