#!/usr/bin/env python3
"""画面の CSS を作る（Tailwind CSS と daisyUI）。

    python tools/tailwind/build.py                 # 作って、リポジトリの CSS を書き換える
    python tools/tailwind/build.py --root <木>     # 別の木（main を取り出したものなど）について作る
    python tools/tailwind/build.py --check         # 作り直しても同じになるかだけを見る（違えば 1）
    python tools/tailwind/build.py --only admin    # 入力の道すじにこの文字を含むものだけ（webapp_admin/…）

■ 何から何を作るか（SITES）

    webapp/tailwind.css        → webapp/static/styles.css        貴金属サイト（と、無い URL の案内のページ）
    webapp_admin/tailwind.css  → webapp_admin/static/css/app.css 管理画面（と、配信の案内のページ）

入力の CSS は、Tailwind への設定だけを書いたもの（どのファイルから class を拾うか・テーマ）。画面の HTML と JS に
書いてある class を Tailwind が拾って、使われているものだけの CSS を作る。入力のファイルが無い木では、その分は
何もしない（移す前の木も、同じ道具で扱えるように）。

できた CSS はリポジトリに入れる（nginx のイメージが、リポジトリの静的ファイルをそのまま焼き込むため）。
CI の Format が作り直して、ずれていれば Autofix がブランチに積む。

■ 道具

Tailwind は、Node を入れずに済む 1 つの実行ファイル（standalone CLI）を使う。版と sha256 は tools/tailwind/pin.json。
GitHub の Releases から取ってきて、sha256 を確かめてから動かす（一度取れば、置き場に残して使い回す）。
daisyUI は、Tailwind が読み込む 2 つの JS（tools/tailwind/vendor/。これも pin.json の sha256 と比べる）。

版を上げるとき: pin.json の版と sha256 を書き換え、vendor/ の 2 つを置き換える（sha256 は、各 Releases のページの
値と、取ってきたファイルから計算した値の両方で確かめる）。上げると見た目が変わりうるので、UI の検査の絵を見る。
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import subprocess
import sys
import tempfile
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
# 入力（Tailwind への設定）→ 出力（画面が読み込む CSS）。リポジトリの直下からの道すじ。
SITES = (
    ("webapp/tailwind.css", "webapp/static/styles.css"),
    ("webapp_admin/tailwind.css", "webapp_admin/static/css/app.css"),
)


def load_pin() -> dict:
    """版と sha256 の表。"""
    return json.loads((HERE / "pin.json").read_text(encoding="utf-8"))


def sha256_of(path: Path) -> str:
    """ファイルの sha256。"""
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def platform_key() -> str:
    """この機械に合う実行ファイルの鍵（pin.json の assets の名前）。"""
    machine = platform.machine().lower()
    if machine not in ("x86_64", "amd64"):
        raise SystemExit(f"この CPU（{machine}）用の Tailwind は、pin.json に入れていない")
    if sys.platform.startswith("linux"):
        return "linux-x64"
    if sys.platform == "win32":
        return "windows-x64"
    raise SystemExit(f"この OS（{sys.platform}）用の Tailwind は、pin.json に入れていない")


def cache_dir() -> Path:
    """取ってきた実行ファイルの置き場（CI は runner の一時の置き場、手元は一時フォルダの下）。"""
    base = os.environ.get("SYCS_TAILWIND_CACHE") or os.environ.get("RUNNER_TEMP") or tempfile.gettempdir()
    return Path(base) / "sycs-tailwind"


def tailwind_binary(pin: dict) -> Path:
    """Tailwind の実行ファイル（無ければ取ってくる。sha256 が違えば使わない）。"""
    spec = pin["tailwindcss"]
    asset = spec["assets"][platform_key()]
    target = cache_dir() / spec["version"] / asset["name"]
    if not target.is_file() or sha256_of(target) != asset["sha256"]:
        target.parent.mkdir(parents=True, exist_ok=True)
        url = spec["url"].format(version=spec["version"], asset=asset["name"])
        print(f"tailwindcss {spec['version']} を取ってくる: {url}", flush=True)
        partial = target.with_name(target.name + ".part")
        with urllib.request.urlopen(url, timeout=300) as response, partial.open("wb") as handle:
            while chunk := response.read(1 << 20):
                handle.write(chunk)
        got = sha256_of(partial)
        if got != asset["sha256"]:
            partial.unlink()
            raise SystemExit(f"取ってきた {asset['name']} の sha256 が違う（{got}）。pin.json は {asset['sha256']}")
        partial.replace(target)
        target.chmod(0o755)
    return target


def check_vendor(pin: dict) -> None:
    """daisyUI の 2 ファイルが、pin.json の sha256 と同じかを確かめる。"""
    for name, wanted in pin["daisyui"]["files"].items():
        got = sha256_of(HERE / "vendor" / name)
        if got != wanted:
            raise SystemExit(f"tools/tailwind/vendor/{name} の sha256 が違う（{got}）。pin.json は {wanted}")


def build_one(binary: Path, root: Path, source: str, output: Path) -> None:
    """入力 1 つから CSS を作る（最小化して、最後に改行を 1 つ付ける）。"""
    output.parent.mkdir(parents=True, exist_ok=True)
    command = [str(binary), "--input", str(root / source), "--output", str(output), "--minify"]
    done = subprocess.run(command, cwd=root, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if done.returncode != 0:
        raise SystemExit(f"{source} を作れなかった:\n{done.stdout}\n{done.stderr}")
    text = output.read_text(encoding="utf-8")
    output.write_text(text.rstrip("\n") + "\n", encoding="utf-8", newline="\n")


def build(root: Path, check: bool, only: str = "") -> list[str]:
    """全部のサイトの CSS を作る。check なら、作ったものが今のファイルと違う出力の一覧を返す（書き換えない）。"""
    pin = load_pin()
    check_vendor(pin)
    binary = tailwind_binary(pin)
    stale: list[str] = []
    for source, destination in SITES:
        if only not in source:
            continue
        if not (root / source).is_file():
            print(f"{source}: 無いので飛ばす")
            continue
        target = root / destination
        if not check:
            build_one(binary, root, source, target)
            print(f"{source} → {destination}: {target.stat().st_size:,} バイト")
            continue
        with tempfile.TemporaryDirectory() as folder:
            fresh = Path(folder) / "out.css"
            build_one(binary, root, source, fresh)
            same = target.is_file() and target.read_bytes() == fresh.read_bytes()
        print(f"{source} → {destination}: " + ("同じ" if same else "作り直すと違う"))
        if not same:
            stale.append(destination)
    return stale


def main(argv: list[str]) -> int:
    """作る（--check なら比べるだけ）。"""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=ROOT, help="作る木（既定は、この道具のあるリポジトリ）")
    parser.add_argument("--check", action="store_true", help="書き換えずに、作り直しても同じかだけを見る")
    parser.add_argument("--only", default="", help="入力の道すじにこの文字を含むものだけ作る")
    args = parser.parse_args(argv)
    stale = build(args.root.resolve(), args.check, args.only)
    return 1 if stale else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
