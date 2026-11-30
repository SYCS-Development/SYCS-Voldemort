"""変異テストの分担を決める（.github/workflows/mutate.yml の plan が使う）。

    python tools/mutate/plan.py changed                      main から見て、足したか変えた一覧
    python tools/mutate/plan.py tools/mutate/lists/<名前>.py   その一覧（いくつでも）

出力は 2 行（`rust=[…]` と `python=[…]`）。GitHub Actions の出力（$GITHUB_OUTPUT）にそのまま足して、
matrix に渡す。1 つの要素が runner 1 台ぶんの仕事（どの一覧の、何番目の分担か）。

■ なぜ割るか

変異は 1 つにつき、ビルドし直してテストを回す（Rust で 1 つ 45 秒ほど。2026-11-29 の実測では
31 通りで 24 分）。順に回すと変異の数だけ待つので、分担に割って runner を並べる（公開リポジトリは
runner の時間に上限が無い）。分担ごとに最初のビルド（3 分ほど）が要るので、細かく割りすぎても
速くならない。1 つの分担に入れる数の目安を下の PER_SHARD に置いた。

■ 一覧を自動で選ぶ

`changed` は、main から見てこのブランチが足したか変えた一覧だけを選ぶ（プルリクエストの検査で使う）。
変えていない一覧は回さない（そのコードを変えていないなら、前に回した結果のままのはず）。
"""

import json
import math
import runpy
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
LISTS = "tools/mutate/lists"
# 1 つの分担に入れる変異の数の目安。Python は 1 つごとに unittest を全部回す（1 分半）ので少なくする。
PER_SHARD = {"rust": 5, "python": 3}
MAX_SHARDS = 8


def changed_lists() -> list[str]:
    """main から見て、このブランチが足したか変えた一覧（main そのものなら空）。"""
    done = subprocess.run(
        ["git", "diff", "--name-only", "--diff-filter=AM", "origin/main...HEAD", "--", LISTS],
        cwd=ROOT,
        stdout=subprocess.PIPE,
        check=True,
        text=True,
    )
    return sorted(line for line in done.stdout.splitlines() if line.endswith(".py"))


def shards_for(kind: str, mutants: int) -> int:
    """その一覧を割る数（変異が少なければ 1、多くても MAX_SHARDS まで）。"""
    return max(1, min(MAX_SHARDS, math.ceil(mutants / PER_SHARD[kind])))


def plan(paths: list[str]) -> dict[str, list[dict[str, str]]]:
    """一覧ごとの分担を、種類（rust・python）ごとに並べる。"""
    matrix: dict[str, list[dict[str, str]]] = {"rust": [], "python": []}
    for path in paths:
        data = runpy.run_path(str(ROOT / path))
        kind = data.get("KIND")
        if kind not in matrix:
            raise SystemExit(f"KIND must be rust or python (got {kind!r} in {path})")
        count = shards_for(kind, len(data["MUTS"]) - 1)
        for index in range(count):
            name = f"{Path(path).stem} {index + 1}/{count}"
            matrix[kind].append({"list": path, "shard": f"{index}/{count}", "name": name})
    return matrix


def main(argv: list[str]) -> int:
    """分担を決めて、種類ごとに 1 行ずつ JSON で出す。"""
    if not argv:
        print("usage: python tools/mutate/plan.py changed | <list>...", file=sys.stderr)
        return 2
    paths = changed_lists() if argv == ["changed"] else argv
    for kind, entries in plan(paths).items():
        print(f"{kind}={json.dumps(entries, ensure_ascii=False)}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
