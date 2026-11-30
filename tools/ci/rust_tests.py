"""Rust のテストを、組（テストの実行ファイル）ごとに、runner を何台かに分けて回す。

CI の「Rust」（.github/workflows/rust.yml の test）が使う。**手元の PC では回さない**（ビルドが重い）。
ログに出す文は英語にしてある（日本語は、Windows の端末で `gh run view` すると文字化けする）。

■ なぜ要るか

CI は本番の CPU（Sandy Bridge）のふりをさせるために、テストを QEMU の上で動かしていて、テストの
組を全部動かすのに 7 分かかっていた（2026-11-29 の実測。ビルドは別に 3 分）。`cargo test` は
「どの組を動かすか」を runner ごとに分けられないので、この道具が組を分担（--shard）に割り、
runner を並べて動かす。

**1 台の中で組を並べても、ほとんど速くならない**（2026-11-30 に測った。62 組を 4 つずつ並べて
372 秒、組ごとの時間は 2〜7 倍に伸びた）。重い組は、中のテストがもう 4 コアを使い切っている。
速くするには台数を増やすしかないので、分担して runner を並べる。1 台の中では 2 つずつ動かす
（待ち時間の多い軽い組のぶんだけ、少し速い）。

■ cargo test と変えないこと

組ごとの起動は cargo と同じにする。

- 実行ファイルは `cargo test --no-run` が作ったもの
- 作業ディレクトリと CARGO_MANIFEST_DIR は、その組のパッケージの場所
  （テストは基準のファイルを、そこからの場所で読む）
- 前に付ける道具（QEMU）は、cargo が読むのと同じ環境変数から取る
- 引数は `--include-ignored`（Postgres が要るテストも必ず回す）

回す組は、`cargo metadata` が「テストする」と言っているものと同じでなければ止める
（拾い方が壊れて組が減っても、緑のまま通ってしまわないように）。

■ 並べないもの

Postgres を使う組は、1 本の列で順に動かす。同じ Postgres を同時に使うと、行ロックや
打ち切りを時間で確かめているテストが、互いの負荷で落ちうる。使うかどうかは、組のソース
（と、そこから `mod` で読むファイル）に SYCS_TEST_DATABASE_URL と書いてあるかで決める
（一覧を手で持つと、組を足したときに書き忘れる）。

■ 落ちた組

ほかの組が全部終わってから、1 つだけで回し直す。それで通ったら「並べたときだけ落ちた」と
警告に出して通す（時間を見ているテストが、並んだ負荷で遅れた）。もう一度落ちたら、
その組の出力を全部出して落とす。落ちたテストの名前は GitHub の注釈にも出す
（`gh run view <run>` で、ログを全部読まなくても分かる）。

■ 分担の割り方

重い組から順に、そのとき合計がいちばん小さい分担へ入れる（どの分担も同じくらいの時間で終わるように）。
組の重さは下の WEIGHTS（1 つだけで動かしたときの秒）。**数字が古くても、回す組は変わらない**（分担の
時間が偏るだけ）。偏ってきたら、run の Summary の「slowest suites」を見て直す。どの組も、ちょうど
1 つの分担に入る（割り方は、組の名前の一覧だけで決まるので、どの runner でも同じ答えになる）。

ドキュメントのテストは組にならないので、最初の分担が最後に `cargo test --doc` で回す。
"""

import argparse
import concurrent.futures
import json
import os
import re
import shlex
import subprocess
import sys
import threading
import time
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
RUST = ROOT / "rust"
RUNNER_ENV = "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER"
DATABASE_MARK = "SYCS_TEST_DATABASE_URL"
# 1 つの組の上限。いちばん長い組は QEMU の上で 1 分半（2026-11-29）。
# 止まった組を、run の上限（6 時間）まで待たないためのもの。
SUITE_TIMEOUT_SECONDS = 1200
# 1 台の中で同時に動かす組の数（理由は冒頭の「なぜ要るか」）。
DEFAULT_JOBS = 2
# 重い組の重さ（QEMU の上で、2 つずつ動かしたときの秒。2026-11-30 の CI の実測）。分担を偏らせない
# ための目安で、ここに無い組は LIGHT として数える。
#
# earthquake_map_with_text だけは、測った時間（145 秒）の 2 倍にしてある。この組は中のテストが 4 コアを
# 使い切るので、隣で何かが動くとその分だけ伸びる（1 つだけなら 93 秒）。2 倍に数えると、ほかの分担が
# これより重くなるまで、この組の分担には何も足されない（1 台をまるごと使わせる）。
WEIGHTS = {
    "sycs-bot tests/earthquake_map_with_text.rs": 290,
    "sycs-admin tests/sql_api_golden.rs": 57,
    "sycs-bot tests/earthquake_map_golden.rs": 51,
    "sycs-admin tests/apps_write_golden.rs": 35,
    "sycs-bot tests/earthquake_map_fake.rs": 30,
    "sycs-admin tests/views_golden.rs": 27,
    "sycs-admin tests/prometheus_golden.rs": 27,
    "sycs-admin tests/users_state_golden.rs": 25,
    "sycs-admin tests/apps_read_golden.rs": 21,
    "sycs-admin tests/errors_golden.rs": 20,
    "sycs-admin tests/dev_local_golden.rs": 19,
    "sycs-text tests/golden.rs": 19,
    "sycs-bot tests/djaudio_meta_golden.rs": 15,
    "sycs-admin tests/sql_cells_golden.rs": 14,
    "sycs-bot tests/groq_fake.rs": 13,
}
LIGHT = 3
MOD_LINE = re.compile(r"^\s*(?:pub\s+)?mod\s+([A-Za-z0-9_]+)\s*;", re.MULTILINE)
FAILED_LINE = re.compile(r"^test (\S+) \.\.\. FAILED", re.MULTILINE)
RESULT_LINE = re.compile(r"^test result: .*$", re.MULTILINE)
PRINT_LOCK = threading.Lock()

# ソースの場所 → (Cargo.toml の場所, パッケージの名前, 版)。
Tested = dict[str, tuple[str, str, str]]


@dataclass(frozen=True)
class Suite:
    """テストの組 1 つ（実行ファイルと、cargo が起動のときに渡すもの）。"""

    package: str
    version: str
    manifest: Path
    source: Path
    executable: Path
    kind: str

    @property
    def label(self) -> str:
        """ログに出す名前（パッケージと、パッケージの場所から見たソースの場所）。"""
        try:
            where = self.source.relative_to(self.manifest.parent).as_posix()
        except ValueError:
            where = self.source.as_posix()
        return f"{self.package} {where}"


@dataclass
class Outcome:
    """組を 1 回動かした結果。"""

    suite: Suite
    passed: bool
    seconds: float
    output: str


def tested_sources(metadata: dict) -> Tested:
    """`cargo metadata` から、cargo test が回す的（`test` が真のもの）を引く表を作る。"""
    found = {}
    for package in metadata["packages"]:
        for target in package["targets"]:
            if target.get("test"):
                found[target["src_path"]] = (package["manifest_path"], package["name"], package["version"])
    return found


def suites_from_messages(lines: list[str], tested: Tested) -> list[Suite]:
    """cargo の JSON の出力から、テストの組を拾う（テストとして作られた、実行ファイルのあるものだけ）。"""
    suites = []
    for line in lines:
        if not line.startswith("{"):
            continue
        message = json.loads(line)
        if message.get("reason") != "compiler-artifact" or not message.get("executable"):
            continue
        if not message.get("profile", {}).get("test"):
            continue
        target = message["target"]
        if target["src_path"] not in tested:
            raise SystemExit(f"cargo built a test executable that cargo metadata does not list: {target['src_path']}")
        manifest, package, version = tested[target["src_path"]]
        suites.append(
            Suite(
                package=package,
                version=version,
                manifest=Path(manifest),
                source=Path(target["src_path"]),
                executable=Path(message["executable"]),
                kind=target["kind"][0],
            )
        )
    return suites


def missing_sources(suites: list[Suite], tested: Tested) -> list[str]:
    """cargo がテストすると言っているのに、組として拾えなかったソース（あれば止める）。"""
    built = {suite.source for suite in suites}
    return sorted(source for source in tested if Path(source) not in built)


def parse_shard(text: str) -> tuple[int, int]:
    """`i/n`（n 台に分けたうちの i 番目。i は 0 から）を読む。"""
    index, _, count = text.partition("/")
    if not index.isdigit() or not count.isdigit() or not int(index) < int(count):
        raise SystemExit(f"--shard must be i/n with 0 <= i < n (got {text!r})")
    return int(index), int(count)


def weight(suite: Suite) -> int:
    """組の重さ（分担を割るための目安の秒）。"""
    return WEIGHTS.get(suite.label, LIGHT)


def shard_of(suites: list[Suite], shard: tuple[int, int]) -> list[Suite]:
    """その分担が動かす組。重い組から順に、そのとき合計がいちばん小さい分担へ入れていく。

    並べる前に名前で順を決めるので、cargo が組を出す順が runner ごとに違っても、同じ割り方になる。
    """
    index, count = shard
    loads = [0] * count
    picked = []
    for suite in sorted(suites, key=lambda suite: (-weight(suite), suite.label)):
        lightest = min(range(count), key=lambda position: (loads[position], position))
        loads[lightest] += weight(suite)
        if lightest == index:
            picked.append(suite)
    return picked


def sources_of(suite: Suite) -> list[Path]:
    """その組に入るソースのファイル（Postgres を使うかを見るため）。

    tests/ の下の組は、そのファイルと、そこから `mod x;` で読むもの（x.rs か、x/ の下の全部）。
    それ以外（src/ の下のユニットテスト）は、同じ場所の下の全部。
    """
    if suite.kind != "test":
        return sorted(suite.source.parent.rglob("*.rs"))
    files = [suite.source]
    for name in MOD_LINE.findall(suite.source.read_text(encoding="utf-8")):
        single = suite.source.parent / f"{name}.rs"
        if single.is_file():
            files.append(single)
        folder = suite.source.parent / name
        if folder.is_dir():
            files.extend(sorted(folder.rglob("*.rs")))
    return files


def uses_database(suite: Suite) -> bool:
    """その組が Postgres を使うか（ソースに、接続先の環境変数の名前があるか）。"""
    return any(DATABASE_MARK in path.read_text(encoding="utf-8") for path in sources_of(suite))


def environment(suite: Suite) -> dict[str, str]:
    """組を起動するときの環境変数（cargo test が足すものと同じ名前・同じ中身）。"""
    env = dict(os.environ)
    major, minor, patch = (suite.version.split("-")[0].split(".") + ["0", "0"])[:3]
    env.update(
        {
            "CARGO_MANIFEST_DIR": str(suite.manifest.parent),
            "CARGO_MANIFEST_PATH": str(suite.manifest),
            "CARGO_PKG_NAME": suite.package,
            "CARGO_PKG_VERSION": suite.version,
            "CARGO_PKG_VERSION_MAJOR": major,
            "CARGO_PKG_VERSION_MINOR": minor,
            "CARGO_PKG_VERSION_PATCH": patch,
        }
    )
    paths = [str(suite.executable.parent), env.get("LD_LIBRARY_PATH", "")]
    env["LD_LIBRARY_PATH"] = os.pathsep.join(path for path in paths if path)
    return env


def command(suite: Suite) -> list[str]:
    """組を起動する命令（cargo と同じく、環境変数に書いた道具〔QEMU〕を前に付ける）。"""
    runner = shlex.split(os.environ.get(RUNNER_ENV, ""))
    return [*runner, str(suite.executable), "--include-ignored"]


def failed_tests(output: str) -> list[str]:
    """組の出力から、落ちたテストの名前を拾う。"""
    return FAILED_LINE.findall(output)


def announce(outcome: Outcome) -> None:
    """組が終わるたびに 1 行出す（どこまで進んだかが、ログで分かるように）。"""
    results = RESULT_LINE.findall(outcome.output)
    tail = results[-1] if results else "(no result line)"
    mark = "ok    " if outcome.passed else "FAILED"
    with PRINT_LOCK:
        print(f"{mark} {outcome.seconds:6.1f}s  {outcome.suite.label}  {tail}", flush=True)


def run_suite(suite: Suite) -> Outcome:
    """組を 1 つ動かす（出力はまとめて受け取る。並べた組の出力が混ざらないように）。"""
    started = time.monotonic()
    try:
        done = subprocess.run(
            command(suite),
            cwd=suite.manifest.parent,
            env=environment(suite),
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=SUITE_TIMEOUT_SECONDS,
            check=False,
        )
        output = done.stdout.decode("utf-8", errors="replace")
        passed = done.returncode == 0
    except subprocess.TimeoutExpired as expired:
        output = (expired.stdout or b"").decode("utf-8", errors="replace")
        output += f"\n(killed after {SUITE_TIMEOUT_SECONDS} s)\n"
        passed = False
    outcome = Outcome(suite, passed, time.monotonic() - started, output)
    announce(outcome)
    return outcome


def run_all(suites: list[Suite], jobs: int) -> list[Outcome]:
    """組を全部動かす。Postgres を使う組は 1 本の列で順に、ほかは `jobs` 個まで並べる。"""
    serial = [suite for suite in suites if uses_database(suite)]
    parallel = [suite for suite in suites if suite not in serial]
    print(f"{len(serial)} suites use Postgres (run one at a time), {len(parallel)} run in parallel", flush=True)
    with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as pool:
        chain = pool.submit(lambda: [run_suite(suite) for suite in serial])
        rest = [pool.submit(run_suite, suite) for suite in parallel]
        return chain.result() + [future.result() for future in rest]


def retry_alone(failed: list[Outcome]) -> tuple[list[Outcome], list[Outcome]]:
    """落ちた組を、1 つだけで回し直す。（並べたときだけ落ちた組, もう一度落ちた組）を返す。

    並べたときだけ落ちた組は、落ちたときの出力を返す（何が落ちたかを見せるため）。
    """
    flaky, broken = [], []
    for first in failed:
        second = run_suite(first.suite)
        if second.passed:
            flaky.append(first)
        else:
            broken.append(second)
    return flaky, broken


def show(outcome: Outcome, level: str, title: str) -> None:
    """組の出力を全部出し（ログの中で畳める形で）、落ちたテストの名前を GitHub の注釈にする。"""
    names = failed_tests(outcome.output)
    detail = ", ".join(names[:8]) if names else "(no failed test name in the output)"
    print(f"::group::output of {outcome.suite.label}")
    print(outcome.output)
    print("::endgroup::")
    print(f"::{level} title={title}::{outcome.suite.label}: {detail}", flush=True)


def summarize(outcomes: list[Outcome], flaky: list[Outcome], broken: list[Outcome], wall: float) -> None:
    """時間のかかった組の表を、run の Summary に書く（CI の外なら何もしない）。"""
    out = os.environ.get("GITHUB_STEP_SUMMARY")
    if not out:
        return
    total = sum(outcome.seconds for outcome in outcomes)
    slowest = sorted(outcomes, key=lambda outcome: outcome.seconds, reverse=True)[:12]
    with open(out, "a", encoding="utf-8") as f:
        f.write(f"## Rust tests ({len(outcomes)} suites in this shard)\n\n")
        f.write(f"Wall time {wall:.0f} s (the suites' own times add up to {total:.0f} s). ")
        f.write(f"Failed: {len(broken)}. Failed only under parallel load: {len(flaky)}.\n\n")
        f.write("| slowest suites | seconds |\n|---|---|\n")
        for outcome in slowest:
            f.write(f"| {outcome.suite.label} | {outcome.seconds:.0f} |\n")


def cargo_output(arguments: list[str]) -> bytes:
    """cargo を rust/ で動かして、標準出力を受け取る（失敗したらそこで終わる。誤りは cargo が出している）。"""
    done = subprocess.run(["cargo", *arguments], cwd=RUST, stdout=subprocess.PIPE, check=False)
    if done.returncode != 0:
        raise SystemExit(f"cargo {arguments[0]} failed (see the output above)")
    return done.stdout


def doc_tests() -> bool:
    """ドキュメントのテストを回す（組にならないので cargo に任せる）。"""
    done = subprocess.run(["cargo", "test", "--locked", "--doc", "--no-fail-fast"], cwd=RUST, check=False)
    return done.returncode == 0


def main(argv: list[str]) -> int:
    """テストをビルドして、この分担の組を動かす。"""
    parser = argparse.ArgumentParser(description="Build the Rust tests and run this shard's test suites.")
    parser.add_argument("--shard", default="0/1", help="i/n: run the i-th of n slices of the suites (default 0/1)")
    parser.add_argument("--jobs", type=int, default=DEFAULT_JOBS, help="suites to run at the same time")
    args = parser.parse_args(argv)
    shard = parse_shard(args.shard)
    metadata = cargo_output(["metadata", "--locked", "--no-deps", "--format-version", "1"])
    tested = tested_sources(json.loads(metadata))
    built = cargo_output(["test", "--locked", "--no-run", "--message-format=json-render-diagnostics"])
    every = suites_from_messages(built.decode("utf-8").splitlines(), tested)
    missing = missing_sources(every, tested)
    if missing or not every:
        print(f"::error::cargo says these targets are tested, but no test executable was found: {missing}")
        return 2
    suites = shard_of(every, shard)
    print(f"shard {args.shard}: running {len(suites)} of {len(every)} test suites, {args.jobs} at a time", flush=True)
    started = time.monotonic()
    outcomes = run_all(suites, args.jobs)
    flaky, broken = retry_alone([outcome for outcome in outcomes if not outcome.passed])
    wall = time.monotonic() - started
    for outcome in flaky:
        show(outcome, "warning", "Rust test failed only under parallel load (passed when re-run alone)")
    for outcome in broken:
        show(outcome, "error", "Rust test failed")
    summarize(outcomes, flaky, broken, wall)
    print(f"{len(suites)} suites: {len(broken)} failed, {len(flaky)} failed only under load ({wall:.0f} s)", flush=True)
    # ドキュメントのテストは組にならないので、最初の分担だけが回す（どの分担でも同じものになる）。
    docs_passed = doc_tests() if shard[0] == 0 else True
    return 0 if not broken and docs_passed else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
