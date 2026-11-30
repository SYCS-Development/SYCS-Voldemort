"""画面のスクリーンショットの道具（tools/ui/）の決めごとのテスト。

道具が動くのは CI の UI のジョブだけ（ブラウザが要る。.github/workflows/ui.yml）。ここでは、ブラウザ無しで
確かめられる決めごとを見る。道具が黙って壊れると「撮れているつもりで、何も比べていない」になりうるので。

- 偽物の答え（fixtures.py）が、画面のスクリプトが読む形で、毎回同じ（乱数や今日の日付に頼らない）
- 画面のスクリプトが呼ぶ API に、答えが全部ある
- 撮る場面が、リポジトリにあるもの（テンプレート・基準の答え・案内のページ）を指している
- 道具が持っている写し（url_for の表・予約の先頭）が、本物（Rust・nginx）と同じ
- 道具の版とコンテナの版が同じで、CI が呼んでいる
- 比べる側（compare.py）の、絵を使わない部分（名前の分け方・まとめ）
"""

import importlib.util
import json
import re
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UI = ROOT / "tools" / "ui"


def load(name: str):
    """tools/ui/ の下の道具を、ファイルの場所から読み込む（tools/ はパッケージではない）。"""
    spec = importlib.util.spec_from_file_location(f"ui_{name}", UI / f"{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


fixtures = load("fixtures")
screens = load("screens")
compare = load("compare")


def read(relative: str) -> str:
    """リポジトリのファイルを読む。"""
    return (ROOT / relative).read_text(encoding="utf-8")


class WebAnswerTests(unittest.TestCase):
    """貴金属サイトの偽物の答え。"""

    def test_history_is_thirty_days_by_default(self):
        answer = fixtures.history({})
        self.assertEqual(answer["days"], 30)
        self.assertEqual(answer["range_end"], fixtures.LAST_SNAPSHOT.isoformat())
        self.assertFalse(answer["all_time"])
        self.assertFalse(answer["custom_range"])
        self.assertEqual(sorted(answer["metals"]), sorted(fixtures.METALS))
        for metal, rows in answer["metals"].items():
            self.assertEqual(len(rows), 30, metal)
            self.assertIsNone(rows[0]["delta_from_previous"])
            self.assertEqual(rows[-1]["date"], fixtures.LAST_SNAPSHOT.isoformat())
            self.assertEqual(answer["latest"][metal], rows[-1])
            for before, after in zip(rows, rows[1:]):
                wanted = round(after["price_per_gram"] - before["price_per_gram"], 4)
                self.assertEqual(after["delta_from_previous"], wanted)

    def test_history_reads_the_three_kinds_of_range(self):
        whole = fixtures.history({"all": ["true"]})
        self.assertTrue(whole["all_time"])
        self.assertEqual(whole["days"], fixtures.HISTORY_DAYS)
        picked = fixtures.history({"start": ["2026-11-01"], "end": ["2026-11-10"]})
        self.assertTrue(picked["custom_range"])
        self.assertEqual((picked["range_start"], picked["range_end"], picked["days"]), ("2026-11-01", "2026-11-10", 10))
        week = fixtures.history({"days": ["7"]})
        self.assertEqual(len(week["metals"]["gold"]), 7)

    def test_prices_stay_positive_for_the_whole_history(self):
        for metal, rows in fixtures.history({"all": ["true"]})["metals"].items():
            self.assertGreater(min(row["price_per_gram"] for row in rows), 0, metal)

    def test_every_answer_is_the_same_every_time(self):
        targets = (
            "/api/prices/history?days=30",
            "/api/prices/forecast-weekly?days=7",
            "/api/purity/options",
            "/api/prices/calculate?metal=gold&grams=12.5",
            "/api/push/public-key",
        )
        for target in targets:
            first, second = fixtures.web_api(target), fixtures.web_api(target)
            self.assertIsNotNone(first, target)
            self.assertEqual(first[0], 200, target)
            self.assertEqual(json.dumps(first, sort_keys=True), json.dumps(second, sort_keys=True), target)

    def test_forecast_has_seven_days_for_each_metal(self):
        answer = fixtures.forecast()
        self.assertEqual(answer["horizon_days"], 7)
        for metal in fixtures.METALS:
            daily = answer["forecast"][metal]["daily"]
            self.assertEqual(len(daily), 7, metal)
            self.assertEqual(daily[0]["date"], fixtures.TODAY.isoformat())
            for day in daily:
                self.assertLessEqual(day["lower_price_per_gram"], day["price_per_gram"])
                self.assertLessEqual(day["price_per_gram"], day["upper_price_per_gram"])

    def test_calculate_answers_and_refuses(self):
        status, body = fixtures.calculate({"metal": ["gold"], "grams": ["2"]})
        self.assertEqual(status, 200)
        self.assertEqual(sorted(body["by_purity"]), sorted(grade for grade, _ in fixtures.PURITY["gold"]))
        self.assertEqual(body["by_purity"]["24K"], body["pure_value"])
        refused = [
            {"metal": ["gold"], "grams": ["abc"]},
            {"metal": ["tin"], "grams": ["1"]},
            {"metal": ["gold"], "grams": ["0"]},
        ]
        for query in refused:
            self.assertEqual(fixtures.calculate(query)[0], 422, query)

    def test_unknown_api_paths_have_no_answer(self):
        self.assertIsNone(fixtures.web_api("/api/prices/unknown"))
        self.assertIsNone(fixtures.web_api("/api/push/subscribe"))

    def test_every_api_the_page_reads_has_an_answer(self):
        """画面のスクリプト（app.js）が GET で読む API の全部に、答えがある（足りないと、画面が誤りの文で撮れる）。"""
        script = read("webapp/static/app.js")
        asked = set(re.findall(r'appUrl\("(api/[^"?]+)', script))
        writes = {"api/push/subscribe", "api/push/unsubscribe"}
        self.assertTrue(writes <= asked, asked)
        reads = asked - writes
        self.assertGreaterEqual(len(reads), 5, reads)
        for path in sorted(reads):
            query = "?metal=gold&grams=1" if path.endswith("calculate") else ""
            self.assertIsNotNone(fixtures.web_api(f"/{path}{query}"), path)


class AdminAnswerTests(unittest.TestCase):
    """管理画面の偽物の答え（Rust のテストの基準から取る）と、テンプレートに渡すもの。"""

    def test_url_for_table_is_the_one_in_rust(self):
        source = read("rust/apps/admin/src/templates/globals.rs")
        block = source[source.index("pub const ROUTE_MAP") : source.index("];", source.index("pub const ROUTE_MAP"))]
        pairs = re.findall(r'\("([^"]+)", "([^"]+)"\)', block)
        self.assertEqual(list(fixtures.ROUTE_MAP.items()), pairs)

    def test_url_for_reads_names_the_way_rust_does(self):
        self.assertEqual(fixtures.url_for("landing"), "/")
        self.assertEqual(fixtures.url_for("auth.login"), "/admin/login")
        self.assertEqual(fixtures.url_for("static", path="css/app.css"), "/static/css/app.css")
        self.assertEqual(fixtures.url_for("no_such_route"), "/no_such_route")

    def test_every_template_is_drawn_by_some_page(self):
        templates = {path.name for path in (ROOT / "webapp_admin" / "templates").glob("*.html")}
        pages = {page["template"] for page in fixtures.ADMIN_PAGES.values()}
        self.assertTrue(pages <= templates, pages - templates)
        partials = {name for name in templates if name.startswith("_")}
        self.assertEqual(templates - partials - pages, set(), "撮っていないテンプレートがある")

    def test_api_answers_come_from_the_rust_goldens(self):
        index = fixtures.admin_api_index(ROOT)
        self.assertIn("/admin/api/apps", index)
        self.assertGreaterEqual(len(index), 20)
        for path, (status, kind, body) in index.items():
            self.assertEqual(status, 200, path)
            self.assertTrue(path.startswith("/admin/api/"), path)
            if kind.startswith("application/json"):
                json.loads(body)

    def test_every_app_in_the_start_menu_gets_a_scene(self):
        ids = fixtures.app_ids(fixtures.admin_api_index(ROOT))
        self.assertGreaterEqual(len(ids), 10)
        self.assertEqual(len(ids), len(set(ids)))
        names = {scene["name"] for scene in fixtures.scenes(ROOT)}
        for app_id in ids:
            self.assertIn(f"admin-app-{app_id}", names)

    def test_a_tree_without_goldens_has_no_admin_answers(self):
        with tempfile.TemporaryDirectory() as empty:
            self.assertEqual(fixtures.admin_api_index(Path(empty)), {})
            self.assertEqual(fixtures.cdn_pages(Path(empty)), {})


class SceneTests(unittest.TestCase):
    """撮る場面の一覧。"""

    def setUp(self):
        self.scenes = fixtures.scenes(ROOT)

    def test_names_are_unique_and_safe_as_file_names(self):
        names = [scene["name"] for scene in self.scenes]
        self.assertEqual(len(names), len(set(names)))
        for name in names:
            self.assertRegex(name, r"^[a-z0-9][a-z0-9_-]*$")

    def test_every_scene_opens_one_of_the_two_sites(self):
        for scene in self.scenes:
            self.assertTrue(scene["url"].startswith((fixtures.WEB_ORIGIN + "/", fixtures.ADMIN_ORIGIN + "/")), scene)
            self.assertIsInstance(scene["full_page"], bool)

    def test_every_action_is_known_to_the_camera(self):
        for scene in self.scenes:
            for action in scene.get("actions", []):
                self.assertIn(action, screens.ACTIONS, scene["name"])

    def test_the_pages_outside_the_two_apps_are_covered(self):
        names = {scene["name"] for scene in self.scenes}
        covered = [
            "web-home",
            "web-index-html",
            "web-not-found",
            "cdn-410",
            "cdn-404",
            "admin-landing",
            "admin-shell-start",
        ]
        for wanted in covered:
            self.assertIn(wanted, names)

    def test_cdn_pages_are_the_html_answers_in_the_golden(self):
        pages = fixtures.cdn_pages(ROOT)
        for status in fixtures.CDN_STATUSES:
            headers, body = pages[status]
            self.assertTrue(body.lower().startswith("<!doctype html>"), status)
            self.assertIn("content-security-policy", dict(headers))

    def test_viewports_and_schemes(self):
        self.assertEqual(sorted(fixtures.VIEWPORTS), ["desktop", "mobile"])
        self.assertEqual(fixtures.SCHEMES, ("light", "dark"))
        self.assertGreater(fixtures.VIEWPORTS["desktop"][0], fixtures.VIEWPORTS["mobile"][0])


class ProductionShapeTests(unittest.TestCase):
    """道具が本番と同じ見出し・同じ決まりで答えること。"""

    def test_web_answers_carry_the_headers_nginx_adds(self):
        headers = screens.web_headers(ROOT)
        self.assertEqual(len(headers), 8)
        self.assertIn("default-src 'self'", headers["Content-Security-Policy"])
        self.assertEqual(headers["X-Frame-Options"], "DENY")

    def test_admin_pages_carry_the_headers_the_real_app_adds(self):
        headers = screens.admin_headers(ROOT)
        self.assertIn("style-src 'self'", headers["content-security-policy"])
        self.assertEqual(headers["x-content-type-options"], "nosniff")

    def test_reserved_names_are_the_ones_in_nginx(self):
        template = read("docker/nginx/sycs.conf.template")
        found = re.findall(r"location ~ \^/\(([^)]+)\)\(/\|\$\) \{", template)
        self.assertEqual(len(found), 1, found)
        names = {name.replace("\\", "") for name in found[0].split("|")}
        self.assertEqual(names, set(fixtures.WEB_RESERVED))

    def test_the_not_found_page_is_the_file_nginx_serves(self):
        self.assertTrue((ROOT / fixtures.WEB_NOT_FOUND).is_file())
        self.assertIn(fixtures.WEB_NOT_FOUND.name, read("docker/nginx/Dockerfile"))

    def test_the_clock_is_noon_in_japan(self):
        self.assertEqual(fixtures.NOW.isoformat(), "2026-11-30T03:00:00+00:00")
        self.assertEqual((fixtures.TODAY - fixtures.LAST_SNAPSHOT).days, 1)


class WiringTests(unittest.TestCase):
    """CI とのつなぎ。"""

    def test_the_browser_image_matches_the_pinned_playwright(self):
        pinned = re.findall(r"^playwright==(\S+)$", read("tools/ui/requirements.txt"), re.MULTILINE)
        self.assertEqual(len(pinned), 1)
        workflow = read(".github/workflows/ui.yml")
        images = re.findall(r"^\s+image: (\S+)$", workflow, re.MULTILINE)
        self.assertEqual(images, [f"mcr.microsoft.com/playwright/python:v{pinned[0]}-noble"])

    def test_every_requirement_is_pinned(self):
        lines = [line for line in read("tools/ui/requirements.txt").splitlines() if line and not line.startswith("#")]
        self.assertGreaterEqual(len(lines), 4)
        for line in lines:
            self.assertRegex(line, r"^[A-Za-z0-9_.-]+==[0-9][0-9A-Za-z.]*$")

    def test_ci_calls_the_ui_workflow_and_keeps_it_out_of_the_gate(self):
        ci = read(".github/workflows/ci.yml")
        self.assertIn("    uses: ./.github/workflows/ui.yml\n", ci)
        needs = re.findall(r"^    needs: \[([^\]]+)\]$", ci[ci.index("  gate:") :], re.MULTILINE)
        self.assertEqual(needs, ["format, python, rust, mutation"])

    def test_the_workflow_compares_this_tree_with_main(self):
        workflow = read(".github/workflows/ui.yml")
        # 2 つの木を、それぞれ 2 つに分担して同時に撮る。分担は、全部の場面をちょうど 1 回ずつ撮る並びであること。
        for tree, out in ((".", "head"), (".ui-base", "base")):
            command = rf"screens\.py --root {re.escape(tree)} --out ui-out/{out} --shard (\d)/(\d) > "
            shards = re.findall(command, workflow)
            self.assertEqual(shards, [("1", "2"), ("2", "2")], tree)
        # 全部が終わるのを待つ。落とすのは、この木で撮れなかったときだけ（main の側は、場面や操作を足した変更では
        # 撮れないものがある）。
        for pid in ("head1", "head2"):
            self.assertIn(f'wait "${pid}" || status=1\n', workflow)
        for pid in ("base1", "base2"):
            self.assertIn(f'wait "${pid}" || echo ', workflow)
            self.assertNotIn(f'wait "${pid}" || status=1', workflow)
        self.assertIn('exit "$status"\n', workflow)
        self.assertIn("compare.py --base ui-out/base --head ui-out/head --out ui-out/diff", workflow)
        self.assertIn("          ref: main\n          path: .ui-base\n", workflow)

    def test_the_stylesheets_are_rebuilt_before_the_screenshots(self):
        """撮る前に、この木の class から CSS を作り直す（入っている CSS が古くても、正しく撮れるように）。"""
        workflow = read(".github/workflows/ui.yml")
        build = workflow.index("run: python3 tools/tailwind/build.py --root .\n")
        self.assertLess(build, workflow.index("screens.py --root . --out ui-out/head"))

    def test_dependabot_watches_the_requirements(self):
        self.assertIn("      - /tools/ui\n", read(".github/dependabot.yml"))

    def test_the_tools_need_no_package_to_be_imported(self):
        """道具は、ブラウザや絵の部品を、使うときにだけ読み込む（このテストが標準ライブラリだけで動くように）。"""
        for name in ("screens", "compare", "fixtures"):
            source = read(f"tools/ui/{name}.py")
            top = [line for line in source.splitlines() if line.startswith(("import ", "from "))]
            for line in top:
                self.assertNotRegex(line, r"\b(playwright|jinja2|markupsafe|PIL)\b", f"{name}: {line}")


class SteadyPictureTests(unittest.TestCase):
    """同じ画面を撮れば、毎回同じ絵になること（ブラウザ無しで確かめられる分）。"""

    # 画面の class を書いているファイル（Tailwind が class を拾う先と同じ。管理画面のテンプレートと JS は下で足す）。
    SOURCES = (
        "webapp/static/index.html",
        "webapp/static/app.js",
        "docker/nginx/web-not-found.html",
        "rust/apps/cdn/src/page.rs",
    )
    # 待ちの輪（daisyUI の loading）を書いた class の並び（引用符から引用符まで）。
    SPINNER = re.compile(r"""["'`]([^"'`\n]*\bloading loading-[a-z]+[^"'`\n]*)["'`]""")

    def test_spinners_are_hidden_when_motion_is_reduced(self):
        """待ちの輪には motion-reduce:hidden が付いていること。

        輪は SVG の中で回っていて、CSS の animation を止めても止まらない。撮る道具は「動きを抑える」設定で撮るので、
        付け忘れると、その場面は撮るたびに違う絵になる（2026-12-01 に、管理画面の部品の見本の場面が、6 回撮り直しても
        落ち着かなかった）。動きを抑える設定の人には、輪を出さず、横の文だけを見せる。
        """
        paths = [ROOT / relative for relative in self.SOURCES]
        paths += sorted((ROOT / "webapp_admin" / "templates").glob("*.html"))
        paths += sorted((ROOT / "webapp_admin" / "static" / "js").rglob("*.js"))
        found, missing = 0, []
        for path in paths:
            for classes in self.SPINNER.findall(path.read_text(encoding="utf-8")):
                found += 1
                if "motion-reduce:hidden" not in classes.split():
                    missing.append(f"{path.relative_to(ROOT).as_posix()}: {classes}")
        self.assertGreater(found, 4, "待ちの輪が見つからない（探し方が古い）")
        self.assertEqual(missing, [])


class CompareTests(unittest.TestCase):
    """比べる道具の、絵を使わない部分。"""

    def test_names_are_split_three_ways(self):
        with tempfile.TemporaryDirectory() as folder:
            base, head = Path(folder) / "base", Path(folder) / "head"
            for place, names in ((base, ("a.png", "b.png")), (head, ("b.png", "c.png", "report.json"))):
                place.mkdir()
                for name in names:
                    (place / name).write_bytes(b"")
            self.assertEqual(compare.pair_names(base, head), (["b.png"], ["a.png"], ["c.png"]))

    def test_a_missing_report_counts_as_a_failure(self):
        with tempfile.TemporaryDirectory() as folder:
            place = Path(folder) / "head"
            place.mkdir()
            self.assertEqual(len(compare.failed_shots(place)), 1)
            shots = [
                {"name": "x", "error": None, "console": ["error: a"]},
                {"name": "y", "error": "boom", "console": ["error: a"]},
            ]
            (place / "report.json").write_text(json.dumps({"shots": shots}), encoding="utf-8")
            self.assertEqual(compare.failed_shots(place), ["head: y: boom"])
            self.assertEqual(compare.console_lines(place), ["2 場面: error: a"])

    def test_summary_lists_the_changed_screens_largest_first(self):
        rows = [
            {"name": "same.png", "base_size": [10, 10], "head_size": [10, 10], "ratio": 0.0, "box": None},
            {"name": "small.png", "base_size": [10, 10], "head_size": [10, 10], "ratio": 0.01, "box": [0, 0, 1, 1]},
            {"name": "large.png", "base_size": [10, 10], "head_size": [10, 20], "ratio": 0.5, "box": [0, 0, 10, 20]},
        ]
        text = compare.summary(rows, ["gone.png"], ["new.png"], [], [])
        self.assertIn("- compared: 3", text)
        self.assertIn("- identical: 1", text)
        self.assertIn("- changed: 2 (of which the size changed: 1)", text)
        self.assertLess(text.index("large.png"), text.index("small.png"))
        self.assertNotIn("same.png", text)
        self.assertIn("`gone.png`", text)
        self.assertIn("`new.png`", text)


if __name__ == "__main__":
    unittest.main()
