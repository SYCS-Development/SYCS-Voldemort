"""CI の道具（tools/ci/rust_tests.py・tools/mutate/run.py・tools/mutate/plan.py）の決めごとのテスト。

道具は CI でしか回らない（手元では cargo も変異も回さない）。道具が壊れると「テストを回していないのに緑」に
なりうるので、壊れると困る決めごとだけをここで確かめる。

- Rust のテストの組を、cargo の出力から 1 つ残らず拾う（拾えなかったものがあれば分かる）
- Postgres を使う組を、ソースから見分ける（`mod` で読む先も見る）
- 組の起動が cargo と同じ（作業ディレクトリ・環境変数・前に付ける QEMU）
- Postgres を使う組は同時に動かさず、ほかの組は並べる
- 変異の分担は、全部の変異をちょうど 1 回ずつ回し、どの分担も「変えないもの」から始める
"""

import importlib.util
import json
import os
import tempfile
import threading
import tomllib
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent.parent


def load(relative: str, name: str):
    """tools/ の下の道具を、ファイルの場所から読み込む（tools/ はパッケージではない）。"""
    spec = importlib.util.spec_from_file_location(name, ROOT / relative)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


rust_tests = load("tools/ci/rust_tests.py", "ci_rust_tests")
mutate_run = load("tools/mutate/run.py", "ci_mutate_run")
mutate_plan = load("tools/mutate/plan.py", "ci_mutate_plan")

ADMIN = "/w/rust/apps/admin/Cargo.toml"
CORE = "/w/rust/crates/sycs-core/Cargo.toml"


def target(kind: str, src: str, test: bool) -> dict:
    """`cargo metadata` の的 1 つ。"""
    return {"kind": [kind], "src_path": src, "test": test}


METADATA = {
    "packages": [
        {
            "name": "sycs-admin",
            "version": "0.1.0",
            "manifest_path": ADMIN,
            "targets": [
                target("lib", "/w/rust/apps/admin/src/lib.rs", True),
                target("bin", "/w/rust/apps/admin/src/main.rs", True),
                target("test", "/w/rust/apps/admin/tests/views_golden.rs", True),
                target("example", "/w/rust/apps/admin/examples/demo.rs", False),
            ],
        },
        {
            "name": "sycs-core",
            "version": "1.2.3-rc.1",
            "manifest_path": CORE,
            "targets": [
                target("lib", "/w/rust/crates/sycs-core/src/lib.rs", True),
                target("custom-build", "/w/rust/crates/sycs-core/build.rs", False),
            ],
        },
    ]
}


def artifact(kind: str, src: str, test: bool, executable: str | None) -> str:
    """cargo の `--message-format=json` の、成果物の行 1 つ。"""
    message = {
        "reason": "compiler-artifact",
        "target": {"kind": [kind], "src_path": src},
        "profile": {"test": test},
        "executable": executable,
    }
    return json.dumps(message)


# cargo test --no-run が出す行の例。テストとして作った実行ファイルは 4 つ（lib 2 つ・bin・tests/）。
MESSAGES = [
    "   Compiling sycs-admin v0.1.0",
    json.dumps({"reason": "build-script-executed", "package_id": "x"}),
    artifact("lib", "/w/rust/crates/sycs-core/src/lib.rs", False, None),
    artifact("lib", "/w/rust/crates/sycs-core/src/lib.rs", True, "/w/rust/target/debug/deps/sycs_core-1"),
    artifact("lib", "/w/rust/apps/admin/src/lib.rs", True, "/w/rust/target/debug/deps/sycs_admin-2"),
    artifact("bin", "/w/rust/apps/admin/src/main.rs", False, "/w/rust/target/debug/sycs-admin"),
    artifact("bin", "/w/rust/apps/admin/src/main.rs", True, "/w/rust/target/debug/deps/sycs_admin-3"),
    artifact("test", "/w/rust/apps/admin/tests/views_golden.rs", True, "/w/rust/target/debug/deps/views_golden-4"),
    artifact("example", "/w/rust/apps/admin/examples/demo.rs", False, "/w/rust/target/debug/examples/demo"),
    json.dumps({"reason": "build-finished", "success": True}),
]


class PickingSuitesTests(unittest.TestCase):
    """cargo の出力から、回す組を 1 つ残らず拾う。"""

    def test_every_tested_target_becomes_a_suite(self):
        """テストとして作られた実行ファイルだけを拾い、パッケージの名前と版と場所を付ける。"""
        tested = rust_tests.tested_sources(METADATA)
        suites = rust_tests.suites_from_messages(MESSAGES, tested)
        self.assertEqual(
            [(suite.package, suite.kind, suite.executable.name) for suite in suites],
            [
                ("sycs-core", "lib", "sycs_core-1"),
                ("sycs-admin", "lib", "sycs_admin-2"),
                ("sycs-admin", "bin", "sycs_admin-3"),
                ("sycs-admin", "test", "views_golden-4"),
            ],
        )
        self.assertEqual(suites[0].version, "1.2.3-rc.1")
        self.assertEqual(suites[3].manifest, Path(ADMIN))
        self.assertEqual(suites[3].label, "sycs-admin tests/views_golden.rs")
        self.assertEqual(rust_tests.missing_sources(suites, tested), [])

    def test_examples_and_build_scripts_are_not_expected(self):
        """cargo test が回さない的（例・build.rs）は、「拾えなかった」に数えない。"""
        tested = rust_tests.tested_sources(METADATA)
        self.assertNotIn("/w/rust/apps/admin/examples/demo.rs", tested)
        self.assertNotIn("/w/rust/crates/sycs-core/build.rs", tested)
        self.assertEqual(len(tested), 4)

    def test_a_target_without_an_executable_is_reported(self):
        """cargo がテストすると言っている的の実行ファイルが出力に無ければ、その的が分かる。

        拾い方が壊れて組が減っても緑のまま通る、を防ぐ歯止め。
        """
        tested = rust_tests.tested_sources(METADATA)
        lines = [line for line in MESSAGES if "views_golden" not in line]
        suites = rust_tests.suites_from_messages(lines, tested)
        self.assertEqual(rust_tests.missing_sources(suites, tested), ["/w/rust/apps/admin/tests/views_golden.rs"])

    def test_an_unlisted_test_executable_stops_the_run(self):
        """`cargo metadata` に無い的のテストの実行ファイルが出てきたら、黙って飛ばさずに止める。"""
        tested = rust_tests.tested_sources(METADATA)
        lines = [*MESSAGES, artifact("test", "/w/elsewhere/tests/x.rs", True, "/w/rust/target/debug/deps/x-9")]
        with self.assertRaises(SystemExit):
            rust_tests.suites_from_messages(lines, tested)


def suite_at(manifest: Path, source: Path, kind: str = "test") -> "rust_tests.Suite":
    """場所だけを決めた組（実行ファイルは使わない）。"""
    return rust_tests.Suite(
        package="pkg",
        version="0.4.5",
        manifest=manifest,
        source=source,
        executable=manifest.parent / "target" / "debug" / "deps" / f"{source.stem}-0",
        kind=kind,
    )


class DatabaseSuitesTests(unittest.TestCase):
    """Postgres を使う組を、ソースから見分ける。"""

    def setUp(self):
        """tests/ と src/ のある、小さなパッケージを作る。"""
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.manifest = self.root / "Cargo.toml"
        files = {
            "tests/direct.rs": 'fn url() { std::env::var("SYCS_TEST_DATABASE_URL"); }\n',
            "tests/through_folder.rs": "mod support;\n#[test]\nfn t() {}\n",
            "tests/through_file.rs": "pub mod helper;\n",
            "tests/plain.rs": "mod other;\n#[test]\nfn t() {}\n",
            "tests/support/mod.rs": "pub mod db;\n",
            "tests/support/db.rs": 'pub const KEY: &str = "SYCS_TEST_DATABASE_URL";\n',
            "tests/helper.rs": "// SYCS_TEST_DATABASE_URL を読む\n",
            "tests/other/mod.rs": "pub fn nothing() {}\n",
            "src/lib.rs": "pub mod store;\n",
            "src/store/mod.rs": '#[cfg(test)]\nconst KEY: &str = "SYCS_TEST_DATABASE_URL";\n',
        }
        for name, text in files.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")

    def uses(self, name: str, kind: str = "test") -> bool:
        """その組が Postgres を使うと見分けられるか。"""
        return rust_tests.uses_database(suite_at(self.manifest, self.root / name, kind))

    def test_the_mark_in_the_test_file(self):
        """テストのファイルに接続先の環境変数の名前があれば、使う。"""
        self.assertTrue(self.uses("tests/direct.rs"))

    def test_the_mark_behind_a_mod_declaration(self):
        """`mod x;` で読む先（x/ の下の全部か、x.rs）にあっても、使う。

        Bot のテストは接続を tests/support/ の中で作るので、テストのファイルだけを見ると見逃す。
        """
        self.assertTrue(self.uses("tests/through_folder.rs"))
        self.assertTrue(self.uses("tests/through_file.rs"))

    def test_a_suite_without_the_mark_runs_in_parallel(self):
        """どこにも名前が無ければ、使わない（隣のテストが使っていても、巻き込まれない）。"""
        self.assertFalse(self.uses("tests/plain.rs"))

    def test_unit_tests_look_at_the_whole_source_tree(self):
        """src/ の下のユニットテストは、同じ場所の下の全部を見る。"""
        self.assertTrue(self.uses("src/lib.rs", kind="lib"))


class LaunchTests(unittest.TestCase):
    """組の起動が cargo と同じ。"""

    def setUp(self):
        """パッケージの場所だけを決めた組。"""
        self.manifest = Path("/w/rust/apps/admin/Cargo.toml")
        self.suite = suite_at(self.manifest, Path("/w/rust/apps/admin/tests/views_golden.rs"))

    def test_environment_matches_cargo(self):
        """cargo test が足す環境変数（パッケージの場所と版）と、実行ファイルの隣のライブラリの場所。"""
        with patch.dict(os.environ, {"LD_LIBRARY_PATH": "/opt/lib", "KEEP": "1"}):
            env = rust_tests.environment(self.suite)
        self.assertEqual(env["CARGO_MANIFEST_DIR"], str(self.manifest.parent))
        self.assertEqual(env["CARGO_MANIFEST_PATH"], str(self.manifest))
        self.assertEqual(env["CARGO_PKG_NAME"], "pkg")
        self.assertEqual(env["CARGO_PKG_VERSION"], "0.4.5")
        self.assertEqual(
            (env["CARGO_PKG_VERSION_MAJOR"], env["CARGO_PKG_VERSION_MINOR"], env["CARGO_PKG_VERSION_PATCH"]),
            ("0", "4", "5"),
        )
        self.assertEqual(env["LD_LIBRARY_PATH"], os.pathsep.join([str(self.suite.executable.parent), "/opt/lib"]))
        self.assertEqual(env["KEEP"], "1")

    def test_the_runner_goes_in_front(self):
        """cargo が読むのと同じ環境変数の道具（QEMU）を前に付け、無視の印のテストも回す。"""
        with patch.dict(os.environ, {rust_tests.RUNNER_ENV: "qemu-x86_64 -cpu SandyBridge"}):
            self.assertEqual(
                rust_tests.command(self.suite),
                ["qemu-x86_64", "-cpu", "SandyBridge", str(self.suite.executable), "--include-ignored"],
            )
        with patch.dict(os.environ, clear=False):
            os.environ.pop(rust_tests.RUNNER_ENV, None)
            self.assertEqual(rust_tests.command(self.suite), [str(self.suite.executable), "--include-ignored"])

    def test_failed_test_names_are_read_from_the_output(self):
        """落ちたテストの名前（GitHub の注釈に出す）。通ったテストと、まとめの行は拾わない。"""
        output = (
            "running 3 tests\n"
            "test a::ok ... ok\n"
            "test b::broken ... FAILED\n"
            "test c::also_broken ... FAILED\n"
            "\nfailures:\n    b::broken\n\ntest result: FAILED. 1 passed; 2 failed\n"
        )
        self.assertEqual(rust_tests.failed_tests(output), ["b::broken", "c::also_broken"])


class SchedulingTests(unittest.TestCase):
    """Postgres を使う組は同時に動かさず、ほかの組は並べる。"""

    def test_database_suites_never_overlap_and_the_rest_run_together(self):
        """Postgres を使う組が同時に 2 つ動かないこと、ほかの 2 つの組が同時に動くこと。"""
        manifest = Path("/w/Cargo.toml")
        database = [suite_at(manifest, Path(f"/w/tests/db{n}.rs")) for n in range(4)]
        others = [suite_at(manifest, Path(f"/w/tests/free{n}.rs")) for n in range(2)]
        lock = threading.Lock()
        running_database = 0
        overlapped = False
        together = threading.Barrier(2)

        def fake_run(suite):
            """組を動かす代わりに、同時に動いている数を数える。"""
            nonlocal running_database, overlapped
            if suite in database:
                with lock:
                    running_database += 1
                    overlapped = overlapped or running_database > 1
                threading.Event().wait(0.01)
                with lock:
                    running_database -= 1
            else:
                # 2 つが同時に動いていないと、ここで止まる（5 秒で落とす）。
                together.wait(timeout=5)
            return rust_tests.Outcome(suite, True, 0.0, "")

        with (
            patch.object(rust_tests, "run_suite", fake_run),
            patch.object(rust_tests, "uses_database", lambda suite: suite in database),
            patch("builtins.print"),
        ):
            outcomes = rust_tests.run_all(database + others, jobs=3)
        self.assertFalse(overlapped)
        self.assertEqual({outcome.suite for outcome in outcomes}, set(database + others))

    def test_a_suite_that_passes_alone_is_flagged_not_failed(self):
        """落ちた組を 1 つだけで回し直し、通ったら「並べたときだけ落ちた」、また落ちたら「落ちた」。"""
        manifest = Path("/w/Cargo.toml")
        flaky = suite_at(manifest, Path("/w/tests/flaky.rs"))
        broken = suite_at(manifest, Path("/w/tests/broken.rs"))
        first = [rust_tests.Outcome(flaky, False, 1.0, "first try"), rust_tests.Outcome(broken, False, 1.0, "first")]

        def fake_run(suite):
            """回し直し: flaky は通り、broken はまた落ちる。"""
            return rust_tests.Outcome(suite, suite == flaky, 1.0, "second try")

        with patch.object(rust_tests, "run_suite", fake_run):
            only_under_load, failed = rust_tests.retry_alone(first)
        self.assertEqual([(o.suite, o.output) for o in only_under_load], [(flaky, "first try")])
        self.assertEqual([(o.suite, o.output) for o in failed], [(broken, "second try")])


class RustShardTests(unittest.TestCase):
    """Rust のテストの分担は、どの組もちょうど 1 つの分担に入れ、重い組を散らす。"""

    def setUp(self):
        """重さの分かっている組（WEIGHTS にあるもの）と、軽い組を混ぜた一覧。"""
        manifest = Path("/w/rust/apps/bot/Cargo.toml")
        heavy = [label.split(" ", 1) for label in rust_tests.WEIGHTS]
        self.suites = [
            rust_tests.Suite(
                package=package,
                version="0.1.0",
                manifest=manifest,
                source=manifest.parent / where,
                executable=manifest.parent / "target" / where.replace("/", "_"),
                kind="test",
            )
            for package, where in heavy + [["sycs-bot", f"tests/light_{n:02}.rs"] for n in range(40)]
        ]

    def test_every_suite_runs_in_exactly_one_shard(self):
        """分担を全部合わせると、どの組もちょうど 1 回ずつ出てくる（抜けると、回していないのに緑になる）。"""
        for count in (1, 2, 3, 4, 7):
            seen = []
            for index in range(count):
                seen.extend(rust_tests.shard_of(self.suites, (index, count)))
            self.assertEqual(len(seen), len(self.suites), f"{count} 台に分けたとき")
            self.assertEqual(set(seen), set(self.suites), f"{count} 台に分けたとき")

    def test_the_split_does_not_depend_on_the_input_order(self):
        """cargo が組を出す順が runner ごとに違っても、同じ割り方になる（違うと、抜けや重なりが出る）。"""
        forward = [rust_tests.shard_of(self.suites, (index, 3)) for index in range(3)]
        backward = [rust_tests.shard_of(list(reversed(self.suites)), (index, 3)) for index in range(3)]
        self.assertEqual(forward, backward)

    def test_heavy_suites_are_spread_out(self):
        """重い組が 1 つの分担に固まらない（分担ごとの重さの合計が、いちばん重い組 1 つぶんより離れない）。"""
        totals = [
            sum(rust_tests.weight(suite) for suite in rust_tests.shard_of(self.suites, (index, 3)))
            for index in range(3)
        ]
        self.assertLessEqual(max(totals) - min(totals), max(rust_tests.WEIGHTS.values()))

    def test_shard_argument(self):
        """`i/n` の読み方（変異の道具と同じ決まり）。"""
        self.assertEqual(rust_tests.parse_shard("2/3"), (2, 3))
        for bad in ("3/3", "1", "x/3", ""):
            with self.assertRaises(SystemExit, msg=bad):
                rust_tests.parse_shard(bad)


class MutationShardTests(unittest.TestCase):
    """変異の分担は、全部の変異をちょうど 1 回ずつ回す。"""

    def test_every_mutant_runs_exactly_once_across_shards(self):
        """どの分担も「変えないもの」から始まり、残りは重なりも抜けも無い。"""
        muts = [("baseline", "f", "a", "a")] + [(f"m{n}", "f", "a", "b") for n in range(11)]
        for count in (1, 2, 3, 5, 11, 12):
            seen = []
            for index in range(count):
                shard = mutate_run.select(muts, (index, count))
                self.assertEqual(shard[0], muts[0])
                seen.extend(shard[1:])
            self.assertEqual(sorted(seen), sorted(muts[1:]), f"{count} 個に割ったとき")

    def test_shard_argument(self):
        """`i/n` の読み方（i は 0 から n-1。それ以外は止める）。"""
        self.assertEqual(mutate_run.parse_shard("0/1"), (0, 1))
        self.assertEqual(mutate_run.parse_shard("5/6"), (5, 6))
        for bad in ("6/6", "1", "a/b", "-1/3", "1/0", ""):
            with self.assertRaises(SystemExit, msg=bad):
                mutate_run.parse_shard(bad)

    def test_rust_tests_run_with_the_production_cpu_math(self):
        """Rust のテストには、glibc に FMA を使わない版の数学関数を選ばせる指定を渡す。

        変異の検査は runner の CPU でそのまま回す。指定が無いと、glibc が FMA を使う版の log・exp・pow を選び、
        Python とビットまで比べている Web の予測の計算で「変えないもの」が落ちる（実際に落ちた）。基準を作ったときと
        同じ指定であること、既にある指定を消さないこと、Python のテストには足さないことを確かめる。
        """
        # 基準を作った道具（rust/apps/web/tests/fixtures/forecast_pure/generate.py。Python のアプリと一緒に消した）が
        # 使っていた指定。基準はそのときのもので固定してあるので、この値も変えない。
        tunable = mutate_run.GLIBC_TUNABLE
        self.assertEqual(tunable, "glibc.cpu.hwcaps=-AVX2,-FMA")
        self.assertEqual(mutate_run.test_environment("rust", {"A": "1"}), {"A": "1", "GLIBC_TUNABLES": tunable})
        kept = mutate_run.test_environment("rust", {"GLIBC_TUNABLES": "glibc.malloc.arena_max=1"})
        self.assertEqual(kept["GLIBC_TUNABLES"], f"glibc.malloc.arena_max=1:{tunable}")
        already = mutate_run.test_environment("rust", {"GLIBC_TUNABLES": tunable})
        self.assertEqual(already["GLIBC_TUNABLES"], tunable)
        self.assertEqual(mutate_run.test_environment("python", {"A": "1"}), {"A": "1"})

    def test_number_of_shards(self):
        """分担の数（Rust は 5 通りで 1 つ、Python は 3 通りで 1 つ。少なくとも 1、多くても上限まで）。"""
        self.assertEqual(mutate_plan.shards_for("rust", 0), 1)
        self.assertEqual(mutate_plan.shards_for("rust", 5), 1)
        self.assertEqual(mutate_plan.shards_for("rust", 6), 2)
        self.assertEqual(mutate_plan.shards_for("rust", 30), 6)
        self.assertEqual(mutate_plan.shards_for("rust", 500), mutate_plan.MAX_SHARDS)
        self.assertEqual(mutate_plan.shards_for("python", 7), 3)

    def test_plan_lists_one_job_per_shard(self):
        """一覧ごとに、分担の数だけ仕事を並べる（種類ごとに分ける）。"""
        with tempfile.TemporaryDirectory() as tmp:
            rust_list = Path(tmp) / "a_rust.py"
            python_list = Path(tmp) / "b_python.py"
            entry = '("x", "f", "a", "b")'
            rust_list.write_text(f'KIND = "rust"\nMUTS = [{", ".join([entry] * 8)}]\n', encoding="utf-8")
            python_list.write_text(f'KIND = "python"\nMUTS = [{", ".join([entry] * 2)}]\n', encoding="utf-8")
            matrix = mutate_plan.plan([str(rust_list), str(python_list)])
        self.assertEqual(
            matrix["rust"],
            [
                {"list": str(rust_list), "shard": "0/2", "name": "a_rust 1/2"},
                {"list": str(rust_list), "shard": "1/2", "name": "a_rust 2/2"},
            ],
        )
        self.assertEqual(matrix["python"], [{"list": str(python_list), "shard": "0/1", "name": "b_python 1/1"}])

    def test_plan_rejects_an_unknown_kind(self):
        """種類が rust でも python でもない一覧は、止める。"""
        with tempfile.TemporaryDirectory() as tmp:
            odd = Path(tmp) / "odd.py"
            odd.write_text('KIND = "go"\nMUTS = [("x", "f", "a", "a")]\n', encoding="utf-8")
            with self.assertRaises(SystemExit):
                mutate_plan.plan([str(odd)])


class DependabotTests(unittest.TestCase):
    """Dependabot が Rust の依存も見張ること（本番は全部 Rust。2026-12-21 から）。"""

    def test_the_rust_workspace_is_watched(self):
        """ワークスペースの根（/rust）を見張り、脆弱性の更新とパッチの版はまとめ、ほかは 1 つずつ。"""
        text = (ROOT / ".github" / "dependabot.yml").read_text(encoding="utf-8")
        block = text.split("  - package-ecosystem: cargo\n", 1)[1].split("\n  - package-ecosystem:", 1)[0]
        self.assertIn("    directory: /rust\n", block)
        self.assertIn("      rust-security:\n        applies-to: security-updates\n", block)
        self.assertIn(
            '      rust-patch:\n        applies-to: version-updates\n        patterns: ["*"]\n'
            "        update-types: [patch]\n",
            block,
        )

    def test_every_crate_is_in_the_watched_workspace(self):
        """Cargo.toml は、どれもワークスペース（/rust）のメンバー（外の crate は見張られない）。"""
        workspace = (ROOT / "rust" / "Cargo.toml").read_text(encoding="utf-8")
        members = workspace.split("members = [", 1)[1].split("]", 1)[0]
        for manifest in ROOT.rglob("Cargo.toml"):
            if "target" in manifest.parts or manifest == ROOT / "rust" / "Cargo.toml":
                continue
            relative = manifest.parent.relative_to(ROOT / "rust").as_posix()
            with self.subTest(relative):
                self.assertIn(f'"{relative}"', members)


class SupplyChainTests(unittest.TestCase):
    """Rust の依存の検査（cargo deny）と、コードの静的解析（CodeQL）。本人の指示（2026-12-21）。"""

    def test_cargo_deny_is_pinned_and_gates_the_merge(self):
        """cargo deny は版と sha256 を決めて取り、Merge gate が待つ。"""
        workflow = (ROOT / ".github" / "workflows" / "supply-chain.yml").read_text(encoding="utf-8")
        self.assertRegex(workflow, r'CARGO_DENY_VERSION: "\d+\.\d+\.\d+"')
        self.assertRegex(workflow, r'CARGO_DENY_SHA256: "[0-9a-f]{64}"')
        self.assertIn('echo "${CARGO_DENY_SHA256}  cargo-deny.tar.gz" | sha256sum -c -', workflow)
        self.assertIn("cargo-deny --locked check", workflow)
        ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
        self.assertIn("  supply-chain:\n    name: Supply chain\n    uses: ./.github/workflows/supply-chain.yml\n", ci)
        gate = ci[ci.index("  gate:") :]
        self.assertIn("supply-chain", gate.split("\n    needs: ", 1)[1].split("\n", 1)[0])

    def test_the_rust_image_matches_the_toolchain(self):
        """cargo deny のコンテナの Rust の版は、rust/rust-toolchain.toml と同じ（rust.yml と同じ決まり）。"""
        toolchain = (ROOT / "rust" / "rust-toolchain.toml").read_text(encoding="utf-8")
        version = toolchain.split('channel = "', 1)[1].split('"', 1)[0]
        workflow = (ROOT / ".github" / "workflows" / "supply-chain.yml").read_text(encoding="utf-8")
        self.assertIn(f"    container: rust:{version}-slim-bookworm\n", workflow)

    def test_deny_allows_only_crates_io(self):
        """取ってくる場所は crates.io だけ（知らない置き場・git は落とす）。"""
        deny = (ROOT / "rust" / "deny.toml").read_text(encoding="utf-8")
        self.assertIn('unknown-registry = "deny"', deny)
        self.assertIn('unknown-git = "deny"', deny)
        self.assertIn('allow-registry = ["https://github.com/rust-lang/crates.io-index"]', deny)

    def test_every_ignored_advisory_has_a_reason_and_an_expiry(self):
        """無視する知らせには、理由と期限を付ける（期限が来たら、また落ちて見直す）。"""
        deny = tomllib.loads((ROOT / "rust" / "deny.toml").read_text(encoding="utf-8"))
        ignored = deny["advisories"]["ignore"]
        self.assertTrue(ignored)
        for entry in ignored:
            with self.subTest(entry.get("id")):
                self.assertIsInstance(entry, dict)
                self.assertRegex(entry["id"], r"^RUSTSEC-\d{4}-\d{4}$")
                self.assertTrue(entry["reason"].strip())
                self.assertRegex(entry["expiry"], r"^\d{4}-\d{2}-\d{2}$")

    def test_the_mutation_workflow_only_reads(self):
        """変異テストの workflow のトークンは読むだけ（CodeQL の actions/missing-workflow-permissions）。"""
        workflow = (ROOT / ".github" / "workflows" / "mutate.yml").read_text(encoding="utf-8")
        self.assertIn("\npermissions:\n  contents: read\n\njobs:\n", workflow)

    def test_no_strong_copyleft_license_is_allowed(self):
        """GPL・AGPL・LGPL・SSPL は許さない（足すなら本人に確かめてから、このテストも直す）。"""
        deny = (ROOT / "rust" / "deny.toml").read_text(encoding="utf-8")
        allow = deny.split("\n[licenses]\n", 1)[1].split("\nallow = [\n", 1)[1].split("\n]\n", 1)[0]
        names = [line.split('"')[1] for line in allow.splitlines() if line.strip().startswith('"')]
        self.assertIn("MIT", names)
        for name in names:
            with self.subTest(name):
                self.assertNotRegex(name, r"GPL|SSPL")

    def test_codeql_reads_every_language_here(self):
        """CodeQL は Rust・Python・JS・Actions を調べ、外から持ってきたライブラリは外す。"""
        workflow = (ROOT / ".github" / "workflows" / "codeql.yml").read_text(encoding="utf-8")
        self.assertIn("        language: [rust, python, javascript-typescript, actions]\n", workflow)
        self.assertIn("      security-events: write\n", workflow)
        config = (ROOT / ".github" / "codeql" / "codeql-config.yml").read_text(encoding="utf-8")
        for ignored in ("webapp/static/vendor/**", "tools/tailwind/vendor/**", "tests/**", "rust/**/tests/**"):
            with self.subTest(ignored):
                self.assertIn(f'  - "{ignored}"\n', config)


if __name__ == "__main__":
    unittest.main()
