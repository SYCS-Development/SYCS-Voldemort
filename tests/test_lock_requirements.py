"""間接の依存を固定する道具（tools/lock_requirements.py）の決めごとのテスト。

道具は CI でしか回らない（PyPI へ接続する。手元では回さない）。ここでは pip を偽物に差し替えて、壊れると
「固定したつもりで、していない」になる決めごとだけを確かめる。

- いまの固定を保つ（pip には、いまの固定を守らせて解かせる。足りない行だけが足される）
- 合わなくなった固定は、pip が名指ししたものだけを外す（全部を上げ直さない）
- たまたまの失敗（PyPI がその瞬間だけ答えなかった）で、固定を動かさない
- == で書いてあるものと、版を書いていないものは、constraints.txt に入れない
- イメージに入った版が固定と違う・固定の無いものが入っている・書いたものが入っていない、を見つける
- requirements*.txt が constraints.txt を読み、Dockerfile がそれを写している（消えても、ほかの検査は落ちない）
"""

import importlib.util
import json
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent.parent


def load(relative: str, name: str):
    """tools/ の下の道具を、ファイルの場所から読み込む（tools/ はパッケージではない）。

    実行の前に sys.modules に登録する。道具は `from __future__ import annotations` と dataclass を使っていて、
    dataclass は注釈（文字のまま）を読むのに、自分のモジュールを sys.modules から引く。登録しないと、
    読み込みの途中で AttributeError になる（最初の CI で実際に落ちた）。
    """
    spec = importlib.util.spec_from_file_location(name, ROOT / relative)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


tool = load("tools/lock_requirements.py", "ci_lock_requirements")

REQUIREMENTS = """\
# 説明の行（日本語）
-c constraints.txt
fastapi==0.165.0
SQLAlchemy[asyncio]==2.1.9  # extra つき
orjson>=3.13.0,<4

yt-dlp
"""
DEV = """\
-c constraints.txt
pip-audit==2.10.1
"""
TEXTS = {"requirements.txt": REQUIREMENTS, "requirements-dev.txt": DEV}

# pip の報告の environment（条件 `; python_version < "3.11"` などを確かめる材料）。本番と同じ 3.13 の Linux。
ENVIRONMENT = {
    "implementation_name": "cpython",
    "implementation_version": "3.13.0",
    "os_name": "posix",
    "platform_machine": "x86_64",
    "platform_python_implementation": "CPython",
    "platform_release": "6.0",
    "platform_system": "Linux",
    "platform_version": "#1",
    "python_full_version": "3.13.0",
    "python_version": "3.13",
    "sys_platform": "linux",
}

# pip が選んだもの。(名前, 版, Requires-Dist, requirements*.txt が付けた extra)。名前の書き方は、パッケージが
# 名乗るとおり（大文字・`_` が混じる）。
RESOLVED = [
    ("fastapi", "0.165.0", ["starlette<2,>=1", "pydantic>=2.7"], []),
    ("SQLAlchemy", "2.1.9", ['greenlet>=1; extra == "asyncio"', 'mypy>=1.7; extra == "mypy"'], ["asyncio"]),
    ("orjson", "3.13.2", [], []),
    ("yt-dlp", "2026.11.20", [], []),
    ("pip_audit", "2.10.1", ["CacheControl[filecache]>=0.13.0", "packaging>=23.0.0"], []),
    ("starlette", "1.10.0", ["anyio<5,>=3.6.2"], []),
    ("pydantic", "2.12.5", ["pydantic-core==2.41.5", "typing-extensions>=4.14.1"], []),
    ("pydantic_core", "2.41.5", ["typing-extensions>=4.14.1"], []),
    ("typing_extensions", "4.15.0", [], []),
    ("anyio", "4.11.0", ["idna>=2.8", 'typing_extensions>=4.5; python_version < "3.13"'], []),
    ("idna", "3.11", [], []),
    ("greenlet", "3.2.4", [], []),
    ("CacheControl", "0.14.3", ['filelock>=3.8.0; extra == "filecache"', "msgpack<2.0.0,>=0.5.2"], []),
    ("filelock", "3.20.0", [], []),
    ("msgpack", "1.1.2", [], []),
    ("packaging", "25.0", [], []),
]

# RESOLVED から作られるはずの固定（名前の順。== のもの〔fastapi・sqlalchemy・pip-audit〕と yt-dlp は入らない）。
PINS = {
    "anyio": "4.11.0",
    "cachecontrol": "0.14.3",
    "filelock": "3.20.0",
    "greenlet": "3.2.4",
    "idna": "3.11",
    "msgpack": "1.1.2",
    "orjson": "3.13.2",
    "packaging": "25.0",
    "pydantic": "2.12.5",
    "pydantic-core": "2.41.5",
    "starlette": "1.10.0",
    "typing-extensions": "4.15.0",
}
LINES = """\
anyio==4.11.0  # via starlette
cachecontrol==0.14.3  # via pip-audit
filelock==3.20.0  # via cachecontrol
greenlet==3.2.4  # via sqlalchemy
idna==3.11  # via anyio
msgpack==1.1.2  # via cachecontrol
orjson==3.13.2  # via -r requirements.txt
packaging==25.0  # via pip-audit
pydantic==2.12.5  # via fastapi
pydantic-core==2.41.5  # via pydantic
starlette==1.10.0  # via fastapi
typing-extensions==4.15.0  # via pydantic, pydantic-core
"""

# pip が「解けない」と言うときの出力（pip の get_installation_error が組み立てる形）。
CONFLICT_ON_PYDANTIC = """\
ERROR: Cannot install -r /tmp/x/requirements.txt (line 3) because these package versions have conflicting dependencies.

The conflict is caused by:
    fastapi 0.166.0 depends on pydantic>=2.13
    The user requested (constraint) pydantic==2.12.5

To fix this you could try to:
1. loosen the range of package versions you've specified
2. remove package versions to allow pip to attempt to solve the dependency conflict

ERROR: ResolutionImpossible: for help visit https://pip.pypa.io/en/latest/topics/dependency-resolution/
"""
CONFLICT_ON_PYDANTIC_CORE = """\
The conflict is caused by:
    pydantic 2.13.0 depends on pydantic-core==2.42.0
    The user requested (constraint) pydantic-core==2.41.5
"""


def report(packages) -> str:
    """pip の報告（`--report`）の JSON。"""
    install = []
    for name, version, requires, extras in packages:
        item = {"metadata": {"name": name, "version": version, "requires_dist": list(requires)}}
        if extras:
            item["requested_extras"] = list(extras)
        install.append(item)
    return json.dumps({"version": "1", "install": install, "environment": ENVIRONMENT})


def bumped(**versions) -> list:
    """RESOLVED の一部の版を替えたもの（名前は正規化した形で渡す）。"""
    return [
        (name, versions.get(tool.canonical(name).replace("-", "_"), version), requires, extras)
        for name, version, requires, extras in RESOLVED
    ]


class FakePip:
    """pip の代わり。渡された固定を覚えて、台本の答えを順に返す。"""

    def __init__(self, *answers):
        self.answers = list(answers)
        self.calls = []

    def __call__(self, requirement_texts, pins):
        """(解けたか, 報告か出力) を返す。"""
        self.calls.append(dict(pins))
        return self.answers.pop(0)


class ParseTests(unittest.TestCase):
    """requirements の形のファイルの読み方。"""

    def test_reads_exact_ranged_and_unpinned_lines(self):
        """== の行・範囲の行・版の無い行を見分ける。見分けを誤ると、入れるべき行が抜けるか、要らない行が入る。"""
        directs = tool.parse_directs(REQUIREMENTS, "requirements.txt")
        self.assertEqual(
            [(direct.name, direct.exact, direct.floating) for direct in directs],
            [
                ("fastapi", "0.165.0", False),
                ("sqlalchemy", "2.1.9", False),
                ("orjson", None, False),
                ("yt-dlp", None, True),
            ],
        )
        self.assertEqual({direct.source for direct in directs}, {"requirements.txt"})

    def test_names_are_compared_in_their_canonical_form(self):
        """`Foo_Bar.baz` と `foo-bar-baz` は同じパッケージ。違うものとして扱うと、同じものを 2 か所で固定する。"""
        self.assertEqual(tool.canonical("Foo_Bar.baz"), "foo-bar-baz")
        self.assertEqual(tool.canonical("typing_extensions"), tool.canonical("Typing-Extensions"))

    def test_a_wildcard_or_a_condition_is_not_an_exact_pin(self):
        """`==1.*` は範囲なので、固定として扱わない（constraints.txt が版を決める）。条件は版の指定に含めない。"""
        directs = tool.parse_directs('a==1.*\nb == 2.0 ; python_version < "3.14"\n', "x.txt")
        self.assertEqual([(direct.name, direct.exact) for direct in directs], [("a", None), ("b", "2.0")])

    def test_a_line_that_is_not_a_requirement_is_an_error(self):
        """読めない行を黙って飛ばすと、そのパッケージが固定から抜ける。止めて、行を見せる。"""
        with self.assertRaises(ValueError) as caught:
            tool.parse_directs("==1.0\n", "requirements.txt")
        self.assertIn("requirements.txt", str(caught.exception))

    def test_pins_are_read_back_from_the_constraints_file(self):
        """作った constraints.txt を、次の回が読み戻せる（読み戻せないと、毎回すべてを解き直して版が動く）。"""
        self.assertEqual(tool.read_pins(tool.HEADER + LINES), PINS)
        self.assertEqual(tool.read_pins("a>=1\nb==2  # via a\n"), {"b": "2"})


class EffectiveLinesTests(unittest.TestCase):
    """pip に渡す写し。"""

    def test_drops_the_constraint_line_and_keeps_the_line_numbers(self):
        """`-c` を残すと、外したはずの固定を pip がまた読む。行の数を保つのは、誤りの文の行番号を合わせるため。"""
        copy = tool.effective_lines(REQUIREMENTS, "requirements.txt")
        self.assertEqual(
            copy.split("\n"),
            ["", "", "fastapi==0.165.0", "SQLAlchemy[asyncio]==2.1.9", "orjson>=3.13.0,<4", "", "yt-dlp", ""],
        )

    def test_a_nested_requirement_file_is_refused(self):
        """写しは別の置き場に作るので、`-r 別のファイル` は辿れない。黙って落とすと、その中身が固定から抜ける。"""
        with self.assertRaises(ValueError):
            tool.effective_lines("-r other.txt\n", "requirements.txt")


class PipCommandTests(unittest.TestCase):
    """pip の呼び方（本物の pip は呼ばない）。"""

    def run_with(self, returncode: int, stdout: str = "", stderr: str = ""):
        """`subprocess.run` を差し替えて回し、pip に渡したコマンドと、渡したファイルの中身を返す。"""
        seen = {}

        def fake_run(command, **_kwargs):
            seen["command"] = list(command)
            files = [Path(command[index + 1]) for index, word in enumerate(command) if word in ("-r", "-c")]
            seen["files"] = {path.name: path.read_text(encoding="utf-8") for path in files}
            Path(command[command.index("--report") + 1]).write_text('{"install": []}', encoding="utf-8")
            return SimpleNamespace(returncode=returncode, stdout=stdout, stderr=stderr)

        with patch.object(tool.subprocess, "run", fake_run):
            seen["result"] = tool.pip_resolve(TEXTS, {"starlette": "1.10.0", "anyio": "4.11.0"})
        return seen

    def test_asks_pip_to_resolve_without_installing(self):
        """何も入れずに解かせ、いまの固定を守らせる。固定を渡し忘れると、毎回すべてが最新に動く。"""
        seen = self.run_with(0)
        self.assertEqual(seen["result"], (True, '{"install": []}'))
        for flag in ("install", "--dry-run", "--ignore-installed", "--report"):
            self.assertIn(flag, seen["command"])
        self.assertEqual(seen["files"]["constraints.txt"], "anyio==4.11.0\nstarlette==1.10.0\n")
        self.assertNotIn("-c", seen["files"]["requirements.txt"])
        self.assertIn("fastapi==0.165.0", seen["files"]["requirements.txt"])
        self.assertIn("pip-audit==2.10.1", seen["files"]["requirements-dev.txt"])

    def test_a_failure_returns_both_streams(self):
        """pip は「何がぶつかったか」を標準出力に、「ERROR:」を標準エラーに書く。片方だけ読むと名指しを見落とす。"""
        seen = self.run_with(1, stdout="The conflict is caused by:\n", stderr="ERROR: ResolutionImpossible\n")
        self.assertEqual(seen["result"], (False, "The conflict is caused by:\nERROR: ResolutionImpossible\n"))


class LockTests(unittest.TestCase):
    """constraints.txt の作り直し。"""

    def setUp(self):
        self.log = []

    def lock(self, pip, old_pins, texts=None):
        """偽物の pip で作り直す。"""
        return tool.lock(texts or TEXTS, old_pins, pip, self.log.append)

    def test_writes_every_indirect_pin_in_name_order(self):
        """== のものと yt-dlp は入れず、ほかは全部、名前の順で、頼んだ側を添えて書く（中身をまるごと比べる）。"""
        pip = FakePip((True, report(RESOLVED)))
        self.assertEqual(self.lock(pip, {}), tool.HEADER + LINES)
        self.assertEqual(pip.calls, [{}])

    def test_keeps_the_pins_it_already_has(self):
        """いまの固定を pip に守らせる。守らせないと、作り直すたびに、関係のないパッケージが最新へ動く。"""
        pip = FakePip((True, report(RESOLVED)))
        self.assertEqual(self.lock(pip, dict(PINS)), tool.HEADER + LINES)
        self.assertEqual(pip.calls, [PINS])

    def test_does_not_hold_pip_to_a_stale_pin_of_a_direct_or_unpinned_package(self):
        """== で書いたもの・版を書いていないものの古い固定が残っていても、守らせない（版は requirements が正）。"""
        stale = {**PINS, "fastapi": "0.1.0", "yt-dlp": "2020.1.1", "pip-audit": "1.0.0"}
        pip = FakePip((True, report(RESOLVED)))
        self.assertEqual(self.lock(pip, stale), tool.HEADER + LINES)
        self.assertEqual(pip.calls, [PINS])

    def test_re_resolves_only_the_pins_pip_blames(self):
        """直接の依存を上げて合わなくなった行だけを外す。全部を外すと、関係のないパッケージまで最新へ動く。"""
        without_pydantic = {name: version for name, version in PINS.items() if name != "pydantic"}
        without_both = {name: version for name, version in without_pydantic.items() if name != "pydantic-core"}
        healed = bumped(pydantic="2.13.0", pydantic_core="2.42.0")
        pip = FakePip(
            (False, CONFLICT_ON_PYDANTIC),
            (False, CONFLICT_ON_PYDANTIC_CORE),
            (True, report(healed)),
            (False, CONFLICT_ON_PYDANTIC),
        )
        expected = LINES.replace("pydantic==2.12.5", "pydantic==2.13.0").replace(
            "pydantic-core==2.41.5", "pydantic-core==2.42.0"
        )
        self.assertEqual(self.lock(pip, dict(PINS)), tool.HEADER + expected)
        # 最後の 1 回は、元の固定のままでは本当に解けないことの確かめ。
        self.assertEqual(pip.calls, [PINS, without_pydantic, without_both, PINS])
        self.assertEqual(sum("re-resolving" in line for line in self.log), 2)

    def test_a_failure_that_does_not_repeat_moves_nothing(self):
        """たまたまの失敗（PyPI がその瞬間だけ答えない）で、固定を最新へ動かさない。元の固定で解ければ、元のまま。"""
        pip = FakePip(
            (False, CONFLICT_ON_PYDANTIC),
            (True, report(bumped(pydantic="2.13.0"))),
            (True, report(RESOLVED)),
        )
        self.assertEqual(self.lock(pip, dict(PINS)), tool.HEADER + LINES)
        self.assertEqual(len(pip.calls), 3)
        self.assertEqual(pip.calls[2], PINS)

    def test_blames_the_pinned_package_that_makes_the_request(self):
        """ぶつかったパッケージそのものは固定していなくても、合わない要求を出している側を固定していれば、それを外す。"""
        output = (
            "The conflict is caused by:\n"
            "    The user requested starlette==2.0.0\n"
            "    fastapi 0.165.0 depends on starlette<2 and >=1\n"
            "    cachecontrol[filecache] 0.14.3 depends on filelock>=3.8.0\n"
        )
        self.assertEqual(tool.blamed_pins(output, {"cachecontrol": "0.14.3", "starlette": "1.10.0"}), ["cachecontrol"])
        # 守らせた固定として名指しされたものがあれば、そちらだけ（要求を出している側まで外すと、動かしすぎる）。
        named = output + "    The user requested (constraint) Filelock==3.20.0\n"
        self.assertEqual(tool.blamed_pins(named, {"cachecontrol": "0.14.3", "filelock": "3.20.0"}), ["filelock"])

    def test_gives_up_when_pip_names_no_pin(self):
        """固定のせいでない失敗（直接の依存どうしがぶつかる・PyPI に繋がらない）で、見当で固定を外さない。"""
        pip = FakePip((False, "ERROR: No matching distribution found for fastapi==9.9\n"))
        self.assertIsNone(self.lock(pip, dict(PINS)))
        self.assertEqual(pip.calls, [PINS])
        self.assertTrue(any(line.startswith("::error::") for line in self.log))
        # 名指しされたのが、ここで固定していないものでも同じ。
        other = FakePip((False, "    The user requested (constraint) somethingelse==1.0\n"))
        self.assertIsNone(self.lock(other, dict(PINS)))
        self.assertEqual(len(other.calls), 1)

    def test_a_condition_that_does_not_hold_is_not_a_reason(self):
        """`; python_version < "3.13"` のような、いまの環境で成り立たない条件の要求は、頼んだ側に数えない。"""
        packages = [
            ("fastapi", "0.165.0", ["anyio>=3", "exceptiongroup>=1"], []),
            ("anyio", "4.11.0", ['exceptiongroup>=1.0.2; python_version < "3.11"'], []),
            ("exceptiongroup", "1.3.0", [], []),
        ]
        text = self.lock(FakePip((True, report(packages))), {}, {"requirements.txt": "fastapi==0.165.0\n"})
        self.assertEqual(text, tool.HEADER + "anyio==4.11.0  # via fastapi\nexceptiongroup==1.3.0  # via fastapi\n")

    def test_pip_itself_is_not_pinned(self):
        """pip-audit が pip-api 経由で pip を頼むので、解いた結果には pip も出る。固定すると pip が自分を入れ直す。"""
        packages = [
            ("pip-audit", "2.10.1", ["pip-api>=0.0.28"], []),
            ("pip-api", "0.0.35", ["pip"], []),
            ("pip", "26.3", [], []),
        ]
        pip = FakePip((True, report(packages)))
        text = self.lock(pip, {"pip": "25.0", "pip-api": "0.0.35"}, {"requirements-dev.txt": "pip-audit==2.10.1\n"})
        self.assertEqual(text, tool.HEADER + "pip-api==0.0.35  # via pip-audit\n")
        # 古い固定に pip が残っていても、守らせない。
        self.assertEqual(pip.calls, [{"pip-api": "0.0.35"}])

    def test_warns_about_a_yanked_version(self):
        """取り下げられた版でも、固定してあれば pip は入れる。気づけるように、警告を出す。"""
        yanked = json.loads(report(RESOLVED))
        yanked["install"][5]["is_yanked"] = True
        self.lock(FakePip((True, json.dumps(yanked))), {})
        self.assertEqual(sum(line.startswith("::warning::starlette==1.10.0") for line in self.log), 1)


class CheckInstalledTests(unittest.TestCase):
    """イメージに入った版と、固定の突き合わせ。"""

    def setUp(self):
        self.directs = [direct for name, text in TEXTS.items() for direct in tool.parse_directs(text, name)]
        # 本番のイメージに入るのは requirements.txt の分だけ（pip-audit と、それが連れてくるものは入らない）。
        self.installed = {
            "fastapi": "0.165.0",
            "sqlalchemy": "2.1.9",
            "orjson": "3.13.2",
            "yt-dlp": "2026.11.20",
            "starlette": "1.10.0",
            "pydantic": "2.12.5",
            "pydantic-core": "2.41.5",
            "typing-extensions": "4.15.0",
            "anyio": "4.11.0",
            "idna": "3.11",
            "greenlet": "3.2.4",
        }

    def check(self, **changes):
        """入っているものを少し変えて、突き合わせる。"""
        installed = {**self.installed, **{name.replace("_", "-"): version for name, version in changes.items()}}
        return tool.check_installed({k: v for k, v in installed.items() if v is not None}, self.directs, PINS)

    def test_an_image_at_the_pinned_versions_passes(self):
        """固定どおりなら何も言わない。yt-dlp は、どの版でもよい（わざと固定していない）。"""
        self.assertEqual(self.check(), [])
        self.assertEqual(self.check(yt_dlp="2027.1.1"), [])

    def test_a_version_other_than_the_pin_is_reported(self):
        """間接の依存も、== で書いたものも、固定と違う版が入っていたら見つける。"""
        self.assertEqual(self.check(anyio="4.12.0"), ["anyio: 4.12.0 is installed, but the pin says 4.11.0"])
        self.assertEqual(self.check(fastapi="0.166.0"), ["fastapi: 0.166.0 is installed, but the pin says 0.165.0"])

    def test_a_package_nothing_pins_is_reported(self):
        """constraints.txt に行の無いものが入っている＝その版は、作った日で変わる。"""
        problems = self.check(h11="0.16.0")
        self.assertEqual(len(problems), 1)
        self.assertIn("h11==0.16.0 is installed, but nothing pins it", problems[0])

    def test_a_listed_package_that_is_missing_is_reported(self):
        """requirements.txt に書いたものが入っていない（別のファイルから入れた・入れ損ねた）。開発用のものは見ない。"""
        self.assertEqual(self.check(orjson=None), ["orjson is listed in requirements.txt, but it is not installed"])
        self.assertEqual(self.check(yt_dlp=None), ["yt-dlp is listed in requirements.txt, but it is not installed"])

    def test_the_installer_is_left_out_of_what_is_installed(self):
        """pip はイメージに最初から入っていて、固定の相手ではない。数えると、正しいイメージで「固定が無い」と落ちる。"""
        fake = [
            SimpleNamespace(metadata={"Name": "pip"}, version="26.3"),
            SimpleNamespace(metadata={"Name": "Typing_Extensions"}, version="4.16.0"),
            SimpleNamespace(metadata={"Name": None}, version="0"),
        ]
        with patch.object(tool, "distributions", lambda: fake):
            self.assertEqual(tool.installed_versions(), {"typing-extensions": "4.16.0"})

    def test_trailing_zeros_do_not_make_a_different_version(self):
        """`==1.5` と書いて 1.5.0 が入るのは同じ版。違う版と言うと、正しいイメージで落ちる。"""
        self.assertTrue(tool.same_version("1.5", "1.5.0"))
        self.assertTrue(tool.same_version("13.0.0", "13"))
        self.assertFalse(tool.same_version("1.10", "1.1"))
        self.assertFalse(tool.same_version("2.0.0", "2.0.0rc1"))


class MainTests(unittest.TestCase):
    """入口（ファイルの読み書きと終了コード）。"""

    def run_main(self, files: dict, pip, argv=()):
        """一時ディレクトリをリポジトリの直下に見立てて回し、(終了コード, constraints.txt のバイト列) を返す。"""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name, text in files.items():
                (root / name).write_bytes(text.encode("utf-8"))
            with patch.object(tool, "ROOT", root), patch.object(tool, "pip_resolve", pip), patch("builtins.print"):
                code = tool.main(list(argv))
            path = root / "constraints.txt"
            return code, path.read_bytes() if path.exists() else None

    def test_writes_the_file_with_unix_newlines(self):
        """Windows で回しても改行は LF（CRLF で書くと、CI が作ったものと毎回ずれる）。"""
        code, written = self.run_main(TEXTS, FakePip((True, report(RESOLVED))))
        self.assertEqual(code, 0)
        self.assertEqual(written, (tool.HEADER + LINES).encode("utf-8"))

    def test_fails_without_touching_the_file_when_pip_cannot_resolve(self):
        """解けないときは落ちる（終了コード 0 で古いファイルを残すと、Format が「差分なし」で通ってしまう）。"""
        files = dict(TEXTS, **{"constraints.txt": "anyio==4.11.0\n"})
        code, written = self.run_main(files, FakePip((False, "ERROR: network is unreachable\n")))
        self.assertEqual(code, 1)
        self.assertEqual(written, b"anyio==4.11.0\n")

    def test_check_installed_compares_with_the_committed_pins(self):
        """`--check-installed` は、置いてある constraints.txt と比べる（pip は呼ばない）。"""
        files = dict(TEXTS, **{"constraints.txt": tool.HEADER + LINES})
        installed = {"fastapi": "0.165.0", "sqlalchemy": "2.1.9", "orjson": "3.13.2", "yt-dlp": "2026.11.20"}
        with patch.object(tool, "installed_versions", lambda: installed):
            self.assertEqual(self.run_main(files, FakePip(), ["--check-installed"])[0], 0)
        with patch.object(tool, "installed_versions", lambda: dict(installed, orjson="3.14.0")):
            self.assertEqual(self.run_main(files, FakePip(), ["--check-installed"])[0], 1)


class WiringTests(unittest.TestCase):
    """リポジトリの本物のファイルが、固定を読む形になっているか。"""

    def test_both_requirement_files_read_the_constraints(self):
        """`-c constraints.txt` の行が消えても pip install は通り、固定の無い版が入る。消えたら、ここで落とす。"""
        for name in tool.REQUIREMENT_FILES:
            lines = [line.strip() for line in (ROOT / name).read_text(encoding="utf-8").splitlines()]
            self.assertEqual(lines.count("-c constraints.txt"), 1, name)

    def test_the_dockerfile_copies_the_constraints_before_installing(self):
        """本番のイメージは、requirements.txt と constraints.txt を写してから pip install する。"""
        lines = (ROOT / "Dockerfile").read_text(encoding="utf-8").splitlines()
        copies = [
            number
            for number, line in enumerate(lines)
            if line.startswith("COPY ") and {"requirements.txt", "constraints.txt"} <= set(line.split())
        ]
        installs = [number for number, line in enumerate(lines) if line.startswith("RUN pip install")]
        self.assertEqual(len(copies), 1)
        self.assertEqual([lines[number] for number in installs], ["RUN pip install --no-cache-dir -r requirements.txt"])
        self.assertLess(copies[0], installs[0])

    def test_the_committed_constraints_begin_with_the_explanation(self):
        """constraints.txt の先頭の説明（上げ方）は道具が書く。手で書き換えても、次の回に戻る。"""
        self.assertTrue((ROOT / "constraints.txt").read_text(encoding="utf-8").startswith(tool.HEADER))


if __name__ == "__main__":
    unittest.main()
