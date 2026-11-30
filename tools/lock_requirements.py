"""間接の依存（requirements*.txt に書いたものが連れてくるパッケージ）の版を、constraints.txt に固定する。

    python tools/lock_requirements.py                    # constraints.txt を作り直す
    python tools/lock_requirements.py --check-installed  # いま入っている版が、固定どおりかを確かめる

どちらも CI が回す（前者は Format が本番と同じイメージの中で、後者は Python の image が、作ったイメージの中で）。
**手元の PC では回さない**（PyPI へ接続する。手元の Python と本番の Python では、選ばれる版が違いうる）。

なぜ要るか:
    requirements.txt は、直接の依存だけを == で固定している。それらが連れてくるパッケージ（pydantic・anyio・h11
    など）は範囲しか決まらないので、イメージを作った日の最新が入っていた。同じ commit でも、作った日で中身が違う。
    starlette がそうだった。CI に入るのは 1.10.0、手元は 1.6.0 で、Host の見出しの読み方が違い、Rust へ写した
    部分が基準と食い違った（2026-11-30）。starlette は requirements.txt に書き足して固定したが、同じことは
    どの間接の依存でも起きうる。全部の版を constraints.txt に書き、requirements*.txt の `-c constraints.txt` で
    pip に守らせる。

やること:
    1. requirements*.txt を、いまの constraints.txt の版を守らせたまま pip に解かせる
       （`pip install --dry-run --report`。何も入れない）
    2. 解けたら、選ばれた版を書き出す。いまの固定はそのまま残り、足りない行だけが足され、要らなくなった行は消える
    3. 解けなかったら（直接の依存を上げて、いまの固定と合わなくなった）、合わない行だけを外して解き直す。
       どの行が合わないかは、pip の誤りの文から読む

入れないもの:
    - requirements*.txt に == で書いてあるもの（版はそちらが正。2 か所に書くと、上げるときに片方を忘れる）
    - 版の指定が 1 つも無いもの（yt-dlp。わざと固定していない。理由は requirements.txt）
    - pip そのもの（入れる道具。理由は SHIPPED_WITH_PYTHON の注）

なぜ pip-tools（pip-compile）を使わないか:
    やっていることは pip-compile とほぼ同じだが、pip-tools は pip の内側の API を使うので、pip の版が上がると
    動かなくなることがある。イメージの pip は固定していない（ベースのイメージと一緒に上がる）ので、コードを 1 行も
    触っていないのに CI が落ちる口を増やすことになる。ここが使うのは pip の公開のコマンドだけ。誤りの文の形に
    頼るところ（3.）は、読めなければ「直せない」として落とす（見当で全部を上げ直すことはしない）。

ログに出す文は英語にしてある（日本語は、Windows の端末で `gh run view` すると文字化けする）。
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from importlib.metadata import distributions
from pathlib import Path
from typing import Callable

ROOT = Path(__file__).resolve().parent.parent
# 直接の依存を書くファイル。最初のものが、本番のイメージに入る（Dockerfile）。
REQUIREMENT_FILES = ("requirements.txt", "requirements-dev.txt")
CONSTRAINTS = "constraints.txt"
# 入れる道具そのもの。Python のイメージに最初から入っていて、requirements*.txt が入れたのではない。固定しない。
#
# pip-audit が pip-api を通して pip を頼むので、解いた結果には pip も出てくる。それを固定すると、開発用の依存を
# 入れている pip が、途中で自分自身を別の版に入れ直すことになる（本番のイメージには効かず、CI の環境だけが
# 変わる）。pip-compile も同じ理由で pip を書き出さない。使うのは、イメージに入っている版。
SHIPPED_WITH_PYTHON = frozenset({"pip"})

HEADER = """\
# 間接の依存の版。requirements.txt と requirements-dev.txt に書いたものが連れてくるパッケージを、全部ここで固定する。
#
# **CI が作るファイル（tools/lock_requirements.py）。版を手で書き足さない。**
# 読むのは pip（requirements*.txt の中の `-c constraints.txt`）。ここに名前があるだけでは何も入らない
# （入れるものを決めるのは requirements*.txt。ここは「入れるなら、この版」を決めるだけ）。
#
# ■ なぜ要るか
# requirements.txt は、直接の依存だけを == で固定している。連れてくるパッケージは範囲しか決まらないので、
# 以前は、イメージを作った日の最新が入っていた（同じ commit でも、作った日で中身が違った）。
#
# ■ 上げ方（どれも push するだけ。作り直すのは CI の Format で、直しは Autofix がブランチに積む）
#   - 直接の依存を上げる: requirements.txt を書き換える。ここの版と合わなくなった行だけ、CI が解き直す
#   - ここの 1 つを上げる: その行を消す（そのとき入る最新で、CI が入れ直す）
#   - ここの全部を上げ直す: 版の行を全部消す（この説明は残す。ファイルごと消すと pip install が止まる）
#   積まれた差分は読むこと（版が上がると、Python の答えが変わることがある）。
#
# ■ 読み方
#   名前==版  # via 頼んだ側（`-r ファイル` は、そのファイルに範囲だけで書いてあるもの）
#   - 解いたのは、本番と同じイメージ（Dockerfile の FROM）の中の pip。Windows などでだけ入るものは無い
#   - requirements*.txt に == で書いてあるものは無い（版はそちらが正）
#   - 版を書いていないもの（yt-dlp。わざと固定していない）も無い
#   - pip そのものも無い（入れる道具。イメージに最初から入っている版を使う）

"""

# 説明（行の先頭か、空白のあとの # から行の終わりまで。pip と同じ決まり）。
_COMMENT = re.compile(r"(^|\s)#.*$")
# `名前[extra] 版の指定 ; 条件` の、名前と版の指定。
_REQUIREMENT = re.compile(r"^([A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?)\s*(?:\[[^\]]*\])?\s*([^;]*)")
# 1 つの版にちょうど固定する指定（`==1.*` のような範囲は、固定ではない）。
_EXACT = re.compile(r"^==\s*([A-Za-z0-9][A-Za-z0-9._+!-]*)$")
# pip が「解けない」と言うときの文（pip/_internal/resolution/resolvelib/factory.py の get_installation_error）:
#
#     The conflict is caused by:
#         fastapi 0.166.0 depends on pydantic>=2.13
#         The user requested (constraint) pydantic==2.12.5
#
# 守らせた固定が、ぶつかったパッケージそのものなら、最後の形の行で名指しされる。
_BLAMED_CONSTRAINT = re.compile(r"The user requested \(constraint\) ([A-Za-z0-9][A-Za-z0-9._-]*)")
# ぶつかった要求を出している側（`名前 版 depends on …` の名前）。
_BLAMED_PARENT = re.compile(r"^\s+([A-Za-z0-9][A-Za-z0-9._-]*)(?:\[[^\]]*\])? \S+ depends on ", re.M)

# pip に解かせる口。テストでは偽物に差し替える。(requirements の中身, 守らせる固定) → (解けたか, 報告か出力)。
Resolver = Callable[[dict[str, str], dict[str, str]], tuple[bool, str]]


def canonical(name: str) -> str:
    """パッケージの名前を、比べられる形にする（PEP 503。小文字にし、`-`・`_`・`.` の並びを `-` 1 つに）。"""
    return re.sub(r"[-_.]+", "-", name).lower()


@dataclass(frozen=True)
class Direct:
    """requirements の形のファイルに書いてある、パッケージの行 1 つ。"""

    name: str
    # `==` で固定してある版。固定していなければ None。
    exact: str | None
    # 版の指定が 1 つも無い（わざと固定していない）。
    floating: bool
    # 書いてあるファイルの名前。
    source: str


@dataclass(frozen=True)
class Resolved:
    """pip が選んだパッケージ 1 つ。"""

    name: str
    version: str
    # メタデータの Requires-Dist（このパッケージが頼むもの。条件つきの文字のまま）。
    requires: tuple[str, ...]
    # requirements*.txt が、このパッケージに付けた extra。
    extras: tuple[str, ...]
    yanked: bool


def parse_directs(text: str, source: str) -> list[Direct]:
    """requirements の形のファイルから、パッケージの行を読む（説明の行と、`-c` などの指定の行は読み飛ばす）。"""
    found = []
    for raw in text.splitlines():
        line = _COMMENT.sub("", raw).strip()
        if not line or line.startswith("-"):
            continue
        match = _REQUIREMENT.match(line)
        if match is None:
            raise ValueError(f"{source}: cannot read this line as a requirement: {raw!r}")
        spec = match.group(2).strip()
        exact = _EXACT.match(spec)
        found.append(Direct(canonical(match.group(1)), exact.group(1) if exact else None, spec == "", source))
    return found


def read_pins(text: str) -> dict[str, str]:
    """constraints.txt の `名前==版` の行を読む。その形でない行（範囲など）は、固定として扱わない。"""
    return {direct.name: direct.exact for direct in parse_directs(text, CONSTRAINTS) if direct.exact is not None}


def effective_lines(text: str, source: str) -> str:
    """pip に渡す写しを作る。説明と `-c` の行を、空行にする。

    `-c` を外すのは、守らせる固定をこの道具が自分で渡すため（合わない行を外して解き直すので、元のファイルが読む
    constraints.txt をそのまま読ませるわけにいかない）。行を消さずに空行にするのは、pip の誤りの文の
    「(line N)」が、元のファイルの行を指すようにするため。
    """
    lines = []
    for raw in text.splitlines():
        line = _COMMENT.sub("", raw).strip()
        if line.startswith(("-r", "--requirement")):
            raise ValueError(f"{source}: a nested requirement file is not supported here: {raw!r}")
        lines.append("" if line.startswith(("-c", "--constraint")) else line)
    return "\n".join(lines) + "\n"


def pip_resolve(requirement_texts: dict[str, str], pins: dict[str, str]) -> tuple[bool, str]:
    """pip に、何も入れずに解かせる。解けたら (True, 報告の JSON)、解けなければ (False, pip の出力)。

    `--ignore-installed` は、もう入っているものも報告に出させるため（付けないと、入っているものは「入れるもの」に
    数えられず、報告から抜ける）。
    """
    with tempfile.TemporaryDirectory() as tmp:
        report = os.path.join(tmp, "report.json")
        command = [sys.executable, "-m", "pip", "install", "--dry-run", "--ignore-installed", "--no-input"]
        command += ["--disable-pip-version-check", "--report", report]
        for name, text in requirement_texts.items():
            path = os.path.join(tmp, name)
            Path(path).write_text(effective_lines(text, name), encoding="utf-8")
            command += ["-r", path]
        constraints = os.path.join(tmp, CONSTRAINTS)
        pinned = "".join(f"{name}=={version}\n" for name, version in sorted(pins.items()))
        Path(constraints).write_text(pinned, encoding="utf-8")
        command += ["-c", constraints]
        done = subprocess.run(command, capture_output=True, text=True, encoding="utf-8", errors="replace", check=False)
        if done.returncode != 0:
            # 「The conflict is caused by」の段は標準出力に、「ERROR:」の行は標準エラーに出る。両方を読む。
            return False, done.stdout + done.stderr
        return True, Path(report).read_text(encoding="utf-8")


def blamed_pins(output: str, pins: dict[str, str]) -> list[str]:
    """pip の「解けない」の文から、外すべき固定の名前を読む。

    まず、pip が「守らせた固定（constraint）」として名指ししたもの。それが無ければ、ぶつかった要求を出している側
    （`X 1.0 depends on …` の X）のうち、ここで固定しているもの（X を別の版にすれば、解けるかもしれない）。
    どちらも無ければ空（固定のせいではない。直接の依存どうしがぶつかっているなど、この道具には直せない）。
    """
    named = {canonical(name) for name in _BLAMED_CONSTRAINT.findall(output)} & set(pins)
    if not named:
        named = {canonical(name) for name in _BLAMED_PARENT.findall(output)} & set(pins)
    return sorted(named)


def tail(output: str, lines: int = 60) -> str:
    """長い出力の終わりのほう（pip は、理由を最後に書く）。"""
    return "\n".join(output.splitlines()[-lines:])


def resolve_keeping_pins(
    requirement_texts: dict[str, str], pins: dict[str, str], resolve: Resolver, log: Callable[[str], None]
) -> str | None:
    """いまの固定を守らせて解く。合わない固定は、pip が名指ししたものだけを外して解き直す。報告の JSON を返す。

    1 回ごとに固定が 1 つ以上減るので、必ず終わる。直せなければ None（理由はログに出す）。
    """
    remaining = dict(pins)
    dropped = []
    while True:
        solved, output = resolve(requirement_texts, remaining)
        if solved:
            break
        blamed = blamed_pins(output, remaining)
        if not blamed:
            log(tail(output))
            log(
                "::error::pip cannot resolve the requirement files, and its message names no pin of constraints.txt "
                "that could be re-resolved. Fix the requirement files (or delete the lines to re-resolve by hand)."
            )
            return None
        for name in blamed:
            log(f"re-resolving {name}: the pin =={remaining.pop(name)} no longer fits the requirement files")
            dropped.append(name)
    if dropped:
        # 外して解けた。ただし最初の失敗が、たまたまのもの（PyPI がその瞬間だけ答えなかった）なら、外したのは
        # 間違いで、そのパッケージが理由なく最新へ動く。元の固定のまま、もう一度解かせて確かめる。
        solved, again = resolve(requirement_texts, pins)
        if solved:
            log("the conflict did not repeat with the pins as they were; keeping every pin")
            return again
    return output


def parse_report(text: str) -> tuple[list[Resolved], dict[str, str]]:
    """pip の報告（`--report`）から、選ばれたパッケージと、条件を確かめるための環境を読む。"""
    report = json.loads(text)
    items = []
    for item in report["install"]:
        metadata = item["metadata"]
        items.append(
            Resolved(
                name=canonical(metadata["name"]),
                version=metadata["version"],
                requires=tuple(metadata.get("requires_dist") or ()),
                extras=tuple(item.get("requested_extras") or ()),
                yanked=bool(item.get("is_yanked")),
            )
        )
    return items, dict(report.get("environment") or {})


def requirement_class():
    """Requires-Dist を読むクラス。本番のイメージには pip しか無いので、無ければ pip が抱えている写しを使う。"""
    try:
        from packaging.requirements import Requirement
    except ImportError:
        from pip._vendor.packaging.requirements import Requirement
    return Requirement


def applies(marker, extras: set[str], environment: dict[str, str]) -> bool:
    """Requires-Dist の条件（`; python_version < "3.11"`・`; extra == "asyncio"` など）が、いまの環境で成り立つか。"""
    if marker is None:
        return True
    for extra in [*sorted(extras), ""]:
        try:
            if marker.evaluate({**environment, "extra": extra}):
                return True
        except Exception:
            continue
    return False


def requirers(items: list[Resolved], environment: dict[str, str]) -> dict[str, set[str]]:
    """それぞれのパッケージが、どのパッケージに頼まれて入ったか（名前 → 頼んだ側の名前）。

    extra つきで頼まれると（`cachecontrol[filecache]`）、頼まれた側のその extra の依存も入る。頼まれ方が分かるたびに
    extra が増えるので、増えなくなるまで繰り返す。
    """
    parse = requirement_class()
    chosen = {item.name for item in items}
    extras = {item.name: set(item.extras) for item in items}
    via: dict[str, set[str]] = {item.name: set() for item in items}
    growing = True
    while growing:
        growing = False
        for item in items:
            for raw in item.requires:
                try:
                    wanted = parse(raw)
                except Exception:
                    continue
                child = canonical(wanted.name)
                if child not in chosen or not applies(wanted.marker, extras[item.name], environment):
                    continue
                # 自分の extra を自分に頼む書き方がある（`pkg[all]` → `pkg[a,b]`）。頼んだ側には数えない。
                if child != item.name:
                    via[child].add(item.name)
                if not set(wanted.extras) <= extras[child]:
                    extras[child] |= set(wanted.extras)
                    growing = True
    return via


def render(items: list[Resolved], directs: list[Direct], via: dict[str, set[str]]) -> str:
    """constraints.txt の中身を作る（名前の順。== で書いてあるもの・版を書いていないもの・pip は入れない）。"""
    exact = {direct.name for direct in directs if direct.exact is not None}
    floating = {direct.name for direct in directs if direct.floating}
    lines = []
    for item in sorted(items, key=lambda item: item.name):
        if item.name in exact or item.name in floating:
            continue
        if item.name in SHIPPED_WITH_PYTHON:
            continue
        files = sorted({f"-r {direct.source}" for direct in directs if direct.name == item.name})
        reasons = files + sorted(via.get(item.name, ()))
        note = f"  # via {', '.join(reasons)}" if reasons else ""
        lines.append(f"{item.name}=={item.version}{note}\n")
    return HEADER + "".join(lines)


def lock(
    requirement_texts: dict[str, str],
    old_pins: dict[str, str],
    resolve: Resolver = pip_resolve,
    log: Callable[[str], None] = print,
) -> str | None:
    """constraints.txt の新しい中身を返す（解けなければ None）。"""
    directs = [direct for name, text in requirement_texts.items() for direct in parse_directs(text, name)]
    # == で書いてあるものの版は requirements*.txt が正で、版を書いていないものは固定しない。どちらも、古い固定が
    # constraints.txt に残っていても守らせない（守らせると、書き出さない版に縛られたまま解くことになる）。
    elsewhere = {direct.name for direct in directs if direct.exact is not None or direct.floating}
    pins = {name: version for name, version in old_pins.items() if name not in elsewhere | SHIPPED_WITH_PYTHON}
    report = resolve_keeping_pins(requirement_texts, pins, resolve, log)
    if report is None:
        return None
    items, environment = parse_report(report)
    for item in items:
        if item.yanked:
            log(
                f"::warning::{item.name}=={item.version} has been yanked from PyPI (pip still installs a yanked "
                "version when it is pinned). Find out why it was yanked."
            )
    return render(items, directs, requirers(items, environment))


def same_version(left: str, right: str) -> bool:
    """版が同じか。`1.5` と `1.5.0` は同じ版（pip もそう扱う。入った側は、パッケージが名乗った書き方で出る）。"""

    def trimmed(version: str) -> str:
        return re.sub(r"(\.0)+$", "", version.strip().lower())

    return trimmed(left) == trimmed(right)


def check_installed(
    installed: dict[str, str], directs: list[Direct], pins: dict[str, str], production: str = REQUIREMENT_FILES[0]
) -> list[str]:
    """入っているパッケージを、固定と突き合わせる。食い違いの文を返す（無ければ空）。

    本番のイメージの中で回す。見るのは 3 つ: 入っている版が固定と同じ・固定の無いものが入っていない・
    本番のファイルに書いたものが全部入っている。
    """
    exact = {direct.name: direct.exact for direct in directs if direct.exact is not None}
    floating = {direct.name for direct in directs if direct.floating}
    problems = []
    for name, version in sorted(installed.items()):
        if name in floating:
            continue
        pinned = exact.get(name, pins.get(name))
        if pinned is None:
            problems.append(f"{name}=={version} is installed, but nothing pins it ({CONSTRAINTS} has no line for it)")
        elif not same_version(pinned, version):
            problems.append(f"{name}: {version} is installed, but the pin says {pinned}")
    for direct in directs:
        if direct.source == production and direct.name not in installed:
            problems.append(f"{direct.name} is listed in {production}, but it is not installed")
    return problems


def installed_versions() -> dict[str, str]:
    """この Python に入っているパッケージと版（Python のイメージに最初から入っているものは除く）。"""
    found = {}
    for distribution in distributions():
        name = distribution.metadata["Name"]
        if name and canonical(name) not in SHIPPED_WITH_PYTHON:
            found[canonical(name)] = distribution.version
    return found


def describe_changes(old: dict[str, str], new: dict[str, str]) -> list[str]:
    """固定の変わったところ（ログに出す）。"""
    lines = []
    for name in sorted(set(old) | set(new)):
        before, after = old.get(name), new.get(name)
        if before == after:
            continue
        if before is None:
            lines.append(f"  + {name}=={after}")
        elif after is None:
            lines.append(f"  - {name}=={before}")
        else:
            lines.append(f"  ~ {name} {before} -> {after}")
    return lines


def main(argv: list[str] | None = None) -> int:
    """constraints.txt を作り直す。`--check-installed` なら、入っている版を固定と突き合わせる。"""
    parser = argparse.ArgumentParser(description="Pin the indirect Python dependencies in constraints.txt.")
    parser.add_argument(
        "--check-installed",
        action="store_true",
        help="compare the packages installed in this Python with the pins instead of rewriting constraints.txt",
    )
    args = parser.parse_args(argv)
    texts = {name: (ROOT / name).read_text(encoding="utf-8") for name in REQUIREMENT_FILES}
    path = ROOT / CONSTRAINTS
    old_text = path.read_text(encoding="utf-8") if path.exists() else ""
    old_pins = read_pins(old_text)

    if args.check_installed:
        directs = [direct for name, text in texts.items() for direct in parse_directs(text, name)]
        installed = installed_versions()
        problems = check_installed(installed, directs, old_pins)
        for problem in problems:
            print(f"::error::{problem}")
        if problems:
            return 1
        print(f"all {len(installed)} installed packages are at their pinned versions")
        return 0

    # pip_resolve と print を、ここで名前から引いて渡す（テストが差し替えられるように。既定の引数は、定義した
    # ときの値に決まってしまう）。
    new_text = lock(texts, old_pins, pip_resolve, print)
    if new_text is None:
        return 1
    new_pins = read_pins(new_text)
    if new_text == old_text:
        print(f"{CONSTRAINTS} is up to date ({len(new_pins)} pins)")
        return 0
    path.write_text(new_text, encoding="utf-8", newline="\n")
    print(f"{CONSTRAINTS} was rewritten ({len(new_pins)} pins):")
    print("\n".join(describe_changes(old_pins, new_pins)) or "  (only the comments changed)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
