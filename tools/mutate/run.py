"""変異テスト: コードを 1 か所ずつわざと壊して、テストが落ちることを確かめる。

CI の「Mutation」（.github/workflows/mutate.yml）が回す。**手元の PC では回さない**
（Rust のビルドとテストを変異の数だけ繰り返すので重い。本人の指示 2026-11-28）。

プルリクエストが一覧（tools/mutate/lists/ の下）を足すか変えると、CI がその一覧を自動で回す。
手で回すときは:

    gh workflow run mutate.yml --ref <ブランチ> -f list=tools/mutate/lists/<名前>.py

一覧は tools/mutate/lists/ の下の .py に書く:

    KIND = "rust"   # か "python"
    MUTS = [
        ("変異なし（通るはず）", "tools/x.py", "a = 1", "a = 1"),   # 最初は必ず変えないもの
        ("境を含める", "tools/x.py", "if n < 3:", "if n <= 3:"),
    ]

パスはリポジトリの直下から。置き換える前の文は、そのファイルにちょうど 1 か所だけあること。
**最初の 1 つは何も変えないもの**で、これが通らないと（テストが元から落ちる・道具が足りない）
ほかの結果は全部「落ちた」に見えて何も確かめていないことになるので、そこで止める
（そのときだけ、テストの出力をログに出す）。

変異は数が多いと時間がかかるので、CI は一覧をいくつかの分担（--shard）に割って並べて回す
（割り方は tools/mutate/plan.py）。どの分担も、最初に「変えないもの」を回してから自分の分を回す。

変異はチェックアウトしたファイルを書き換えて当て、テストのあとで元に戻す（CI の使い捨ての木なので）。
1 つでも捕まらなかった変異（SURVIVED）があれば、終了コード 1 で終わる（一覧は CI の Summary にも出す）。

ログに出す文は英語にしてある（日本語は、Windows の端末で `gh run view` すると文字化けする）。
変異の名前（一覧に書いた日本語）は、そのまま出す。
"""

import argparse
import importlib.util
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
TIMEOUT_SECONDS = 1800
# 結果の言葉。KILLED で始まるものだけが「テストが捕まえた」。
SURVIVED = "SURVIVED"
KILLED = "killed"
# Rust のテストを回すとき、glibc に「FMA・AVX2 を使わない版」の数学関数（log・exp・pow など）を選ばせる。
#
# 変異の検査は、テストを本番の CPU（Sandy Bridge）のふり（QEMU）ではなく、runner の CPU でそのまま回す（QEMU は遅い）。
# runner の CPU には FMA があり、glibc は起動のときに FMA を使う版を選ぶ。その版は、本番の CPU で選ばれる版と、答えの
# 最後のビットが違うことがある。Web の予測の計算（rust/apps/web/src/forecast/）は Python とビットまで比べているので、
# そのまま回すと「変えないもの」が落ちた（2026-11-30。2063 個のうち 1 個）。基準を作った道具
# （rust/apps/web/tests/fixtures/forecast_pure/generate.py。Python のアプリと一緒に消した）と同じ指定で、本番の CPU と
# 同じ版を選ばせる。
GLIBC_TUNABLE = "glibc.cpu.hwcaps=-AVX2,-FMA"


def load(list_path: str):
    """一覧のファイルを読み、(KIND, MUTS) を返す。"""
    path = (ROOT / list_path).resolve()
    spec = importlib.util.spec_from_file_location("mutation_list", path)
    if spec is None or spec.loader is None:
        raise SystemExit(f"cannot read the list: {list_path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    kind = getattr(module, "KIND", None)
    if kind not in ("rust", "python"):
        raise SystemExit(f"KIND must be rust or python (got {kind!r})")
    return kind, list(module.MUTS)


def parse_shard(text: str) -> tuple[int, int]:
    """`i/n`（n 個に割ったうちの i 番目。i は 0 から）を読む。"""
    index, _, count = text.partition("/")
    if not index.isdigit() or not count.isdigit() or not int(index) < int(count):
        raise SystemExit(f"--shard must be i/n with 0 <= i < n (got {text!r})")
    return int(index), int(count)


def select(muts: list, shard: tuple[int, int]) -> list:
    """その分担が回す変異。最初の「変えないもの」は、どの分担でも最初に回す。"""
    index, count = shard
    return [muts[0]] + [mut for position, mut in enumerate(muts[1:]) if position % count == index]


def test_command(kind: str, path: str) -> tuple[list[str], Path]:
    """変異を当てたファイルに合わせて、回すテストと作業ディレクトリを決める。"""
    if kind == "python":
        return [sys.executable, "-m", "unittest", "discover", "-s", "tests", "-t", ".", "-q"], ROOT
    packages = ["-p", "sycs-bot"]
    if path.startswith("rust/crates/sycs-core/"):
        packages = ["-p", "sycs-core", "-p", "sycs-bot"]
    elif path.startswith("rust/crates/sycs-text/"):
        packages = ["-p", "sycs-text", "-p", "sycs-bot"]
    elif path.startswith("rust/crates/sycs-web/"):
        # web の土台は、使う側（配信と公開サイト）のテストでも確かめる。
        packages = ["-p", "sycs-web", "-p", "sycs-cdn", "-p", "sycs-webapp"]
    elif path.startswith("rust/apps/cdn/"):
        packages = ["-p", "sycs-cdn"]
    elif path.startswith("rust/apps/web/"):
        packages = ["-p", "sycs-webapp"]
    elif path.startswith("rust/apps/admin/"):
        packages = ["-p", "sycs-admin"]
    return ["cargo", "test", "--locked", "-q", *packages, "--", "--include-ignored"], ROOT / "rust"


def test_environment(kind: str, base: dict[str, str]) -> dict[str, str]:
    """テストを回すときの環境変数。Rust のときだけ、glibc の数学関数の選び方を足す（GLIBC_TUNABLE の説明）。"""
    env = dict(base)
    if kind == "rust":
        current = env.get("GLIBC_TUNABLES", "")
        if GLIBC_TUNABLE not in current:
            env["GLIBC_TUNABLES"] = f"{current}:{GLIBC_TUNABLE}" if current else GLIBC_TUNABLE
    return env


def run_one(kind: str, path: str, before: str, after: str, show_output: bool = False) -> str:
    """1 つの変異を当ててテストを回し、結果の言葉を返す（ファイルは元に戻す）。

    `show_output` が真なら、テストの出力をログに出す（「変えないもの」が通らないときに、理由が分かるように）。
    """
    target = ROOT / path
    original = target.read_bytes()
    text = original.decode("utf-8")
    count = text.count(before)
    if count != 1:
        return f"NOT APPLIED (the text to replace must appear exactly once; found {count})"
    target.write_bytes(text.replace(before, after).encode("utf-8"))
    sink = None if show_output else subprocess.DEVNULL
    try:
        command, cwd = test_command(kind, path)
        env = test_environment(kind, dict(os.environ))
        try:
            done = subprocess.run(command, cwd=cwd, env=env, stdout=sink, stderr=sink, timeout=TIMEOUT_SECONDS)
        except subprocess.TimeoutExpired:
            return f"{KILLED} (timeout)"
        return SURVIVED if done.returncode == 0 else KILLED
    finally:
        target.write_bytes(original)


def summary(rows: list[tuple[str, str]]) -> None:
    """結果の表を CI の Summary に書く（CI の外なら何もしない）。"""
    out = os.environ.get("GITHUB_STEP_SUMMARY")
    if not out:
        return
    with open(out, "a", encoding="utf-8") as f:
        f.write("| mutant | result |\n|---|---|\n")
        for label, result in rows:
            f.write(f"| {label} | {result} |\n")


def main(argv: list[str]) -> int:
    """一覧の変異を順に当てる。最初の「変えないもの」が通らなければ、そこで止める。"""
    parser = argparse.ArgumentParser(description="Apply each mutant of a list and check that the tests fail.")
    parser.add_argument("list_path", help="tools/mutate/lists/<name>.py")
    parser.add_argument("--shard", default="0/1", help="i/n: run the i-th of n slices of the list (default 0/1)")
    args = parser.parse_args(argv)
    kind, muts = load(args.list_path)
    if not muts or muts[0][2] != muts[0][3]:
        print("the first entry of the list must change nothing (same text before and after)")
        return 2
    selected = select(muts, parse_shard(args.shard))
    rows: list[tuple[str, str]] = []
    survived = 0
    for index, (label, path, before, after) in enumerate(selected):
        result = run_one(kind, path, before, after, show_output=index == 0)
        if index == 0:
            result = "baseline passed" if result == SURVIVED else f"baseline FAILED ({result})"
        print(f"{result}: {label}", flush=True)
        rows.append((label, result))
        if index == 0 and result != "baseline passed":
            print("the unmutated baseline does not pass (see the test output above), so no other result")
            print("would mean anything. Stopping here.")
            summary(rows)
            return 1
        if index > 0 and not result.startswith(KILLED):
            survived += 1
    summary(rows)
    print(f"shard {args.shard}: {len(selected) - 1} mutants, {survived} survived")
    return 1 if survived else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
