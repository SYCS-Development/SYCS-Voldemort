"""エラーのページが、どこが返すものも 1 つの形であること。

エラーのページは 4 か所から返る:

- 管理画面のアプリ（テンプレート webapp_admin/templates/error.html）
- 配信のアプリ（Rust が組み立てる。rust/apps/cdn/src/page.rs）
- nginx: 貴金属サイトの無い URL の案内（docker/nginx/web-not-found.html）
- nginx: アプリに届かないときの 502・503・504 の案内（docker/nginx/gateway-error-*.html）

2026-12-01 まで、この 3 種類は形がばらばらだった（管理画面は大きな番号と見出し、貴金属サイトは小さな「404 Not Found」と
太い見出し、配信は番号と見出しを 1 行に。アプリに届かないときは nginx の素のページ）。本人の指示で、**管理画面の 500 の
ページ（error.html）を元に、ほかを全部その写しにした**。ここでは、写しのままであること（外枠・カード・番号・見出し・文・
ボタンの並びの class が、error.html と 1 文字も違わないこと）と、nginx がそのページを返すようにつないであることを見る。
見た目そのものは、手元のブラウザで撮る道具の場面（*-gateway-error・web-not-found・cdn-404 など）で見る。
"""

import importlib.util
import json
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NGINX = ROOT / "docker" / "nginx"
ERROR_TEMPLATE = ROOT / "webapp_admin" / "templates" / "error.html"
CDN_PAGE = ROOT / "rust" / "apps" / "cdn" / "src" / "page.rs"
CDN_GOLDEN = ROOT / "rust" / "apps" / "cdn" / "tests" / "fixtures" / "dlaudio" / "expected.json"
WEB_NOT_FOUND = NGINX / "web-not-found.html"
# アプリに届かないときの案内（置き場 → ページと、そのページが読む CSS・スクリプト）。
GATEWAY = {
    "admin": (NGINX / "gateway-error-admin.html", "/static/css/app.css", "/static/js/browser-check.js"),
    "dlaudio": (NGINX / "gateway-error-dlaudio.html", "/dlaudio/static/app.css", "/dlaudio/static/browser-check.js"),
    "web": (NGINX / "gateway-error-web.html", "/static/styles.css", "/static/browser-check.js"),
}
# ページの中の番号（nginx の SSI が、実際の状態に置き換える）。
STATUS_ECHO = '<!--# echo var="status" default="502" -->'
# 形を決める部分（役目 → その開きタグを error.html から取り出す正規表現）。
PARTS = {
    "外枠": r"<body class=\"[^\"]*\">\n<main class=\"[^\"]*\">",
    "カード": r"<section class=\"[^\"]*\"",
    "番号": r"<p class=\"[^\"]*\">(?=\{\{ code \}\})",
    "見出し": r"<h1 class=\"[^\"]*\">(?=\{\{ message \}\})",
    "文": r"<p class=\"[^\"]*\">(?=\{\{ description)",
    "ボタンの並び": r"<div class=\"[^\"]*\">(?=\s*\{#)",
}


def read(path: Path) -> str:
    """ファイルを読む。"""
    return path.read_text(encoding="utf-8")


def skeleton() -> dict[str, str]:
    """500 のページ（error.html）の、形を決める開きタグ。"""
    template = read(ERROR_TEMPLATE)
    found = {}
    for name, pattern in PARTS.items():
        hits = re.findall(pattern, template)
        assert len(hits) == 1, f"error.html から「{name}」を 1 つだけ取り出せない: {hits}"
        found[name] = hits[0]
    return found


class SameShapeTests(unittest.TestCase):
    """どのエラーのページも、500 のページ（error.html）の写しであること。"""

    @classmethod
    def setUpClass(cls) -> None:
        """500 のページの形を取り出す。"""
        cls.parts = skeleton()

    def check(self, name: str, page: str, buttons: bool) -> None:
        """ページに、500 のページと同じ開きタグが、同じ順に 1 つずつあること。"""
        wanted = [part for part in PARTS if buttons or part != "ボタンの並び"]
        positions = []
        for part in wanted:
            with self.subTest(page=name, part=part):
                self.assertEqual(page.count(self.parts[part]), 1, self.parts[part])
                positions.append(page.find(self.parts[part]))
        self.assertEqual(positions, sorted(positions), f"{name}: 並びが 500 のページと違う")
        if not buttons:
            self.assertNotIn("btn", re.sub(r"<!--.*?-->", "", page, flags=re.S), f"{name}: ボタンは置かない")

    def test_the_shape_is_the_one_the_design_rules_describe(self):
        """500 のページそのものの形（番号がいちばん大きく、その下に見出し・文・ボタン）。

        ここを変えるなら、ほかのページも一緒に変える（ほかのテストが、同じでないと落とす）。
        """
        self.assertIn("text-6xl", self.parts["番号"])
        self.assertIn("text-primary", self.parts["番号"])
        self.assertIn("text-2xl", self.parts["見出し"])
        self.assertIn("text-base-content/70", self.parts["文"])
        self.assertIn("card", self.parts["カード"].split('"')[1].split())

    def test_the_web_not_found_page(self):
        page = read(WEB_NOT_FOUND)
        self.check("web-not-found.html", page, buttons=True)
        self.assertIn(self.parts["番号"] + "404</p>", page)
        self.assertIn('<a class="btn btn-primary" href="/">', page)

    def test_the_gateway_pages(self):
        for name, (path, stylesheet, script) in GATEWAY.items():
            page = read(path)
            self.check(path.name, page, buttons=True)
            with self.subTest(name):
                # 番号は決め打ちにしない（502・503・504 のどれでも、実際の状態が出る）
                self.assertIn(self.parts["番号"] + STATUS_ECHO + "</p>", page)
                self.assertEqual(re.findall(r'<link rel="stylesheet" href="([^"]+)"', page), [stylesheet])
                self.assertEqual(re.findall(r'<script src="([^"]+)"></script>', page), [script])
                self.assertEqual(page.count("<a "), 1)

    def test_the_cdn_page(self):
        """配信の案内のページ（Rust の定数）。ボタンは置かない（Discord のリンクから開いた人には、行き先が無い）。"""
        source = read(CDN_PAGE)
        consts = dict(re.findall(r'const (PAGE_\w+): &str = r#"(.*?)"#;', source, re.S))
        self.assertEqual(sorted(consts), ["PAGE_CARD", "PAGE_MESSAGE", "PAGE_TITLE"])
        page = consts["PAGE_CARD"] + "404" + consts["PAGE_TITLE"] + "題" + consts["PAGE_MESSAGE"] + "文"
        self.check("page.rs", page, buttons=False)
        self.assertTrue(consts["PAGE_CARD"].endswith(self.parts["番号"]))
        self.assertTrue(consts["PAGE_TITLE"].endswith(self.parts["見出し"]))
        self.assertTrue(consts["PAGE_MESSAGE"].endswith(self.parts["文"]))

    def test_the_cdn_golden_has_the_same_shape(self):
        """Rust のテストの基準に入っている案内のページ（本物の答えの見本）も、同じ形であること。"""
        pages = 0
        for case in json.loads(read(CDN_GOLDEN))["cases"]:
            for step in case["steps"]:
                body = step["response"].get("body")
                if isinstance(body, str) and body.startswith("<!doctype html>"):
                    pages += 1
                    for part in ("外枠", "カード", "番号", "見出し", "文"):
                        self.assertEqual(body.count(self.parts[part]), 1, f"{case['name']}: {part}")
                    self.assertIn(f"{self.parts['番号']}{step['response']['status']}</p>", body, case["name"])
        self.assertGreater(pages, 50)


class GatewayWiringTests(unittest.TestCase):
    """アプリに届かないとき（502・503・504）に、nginx が素のページではなく、案内のページを返すこと。"""

    @classmethod
    def setUpClass(cls) -> None:
        """設定とイメージの作りを読む。"""
        template = read(NGINX / "sycs.conf.template")
        web = template.index("    listen 8000;")
        cls.admin, cls.web = template[template.index("    listen 5001;") : web], template[web:]
        cls.dockerfile = read(NGINX / "Dockerfile")

    def test_each_server_points_at_its_own_page(self):
        pattern = r"^( +)error_page 502 503 504 (\S+);$"
        self.assertEqual(re.findall(pattern, self.web, re.M), [("    ", "/_sycs_gateway_error/web.html")])
        # 管理画面の側は、サーバー全体の既定（管理画面の CSS を読むページ）と、配信（/dlaudio/）の中の上書き
        admin = re.findall(pattern, self.admin, re.M)
        self.assertEqual(
            admin, [("    ", "/_sycs_gateway_error/admin.html"), ("        ", "/_sycs_gateway_error/dlaudio.html")]
        )
        cdn = self.admin[self.admin.index("    location /dlaudio/ {") :]
        self.assertIn("error_page 502 503 504 /_sycs_gateway_error/dlaudio.html;", cdn[: cdn.index("\n    }\n")])

    def test_the_status_is_kept_and_upstream_answers_pass_through(self):
        """状態を書き換えない（error_page に = を付けない）・アプリが自分で返したエラーは差し替えない。"""
        for server in (self.admin, self.web):
            # 注釈は見ない（「proxy_intercept_errors は付けない」と、注釈に書いてある）
            directives = "\n".join(line for line in server.splitlines() if not line.lstrip().startswith("#"))
            self.assertNotRegex(directives, r"error_page 502 503 504 =")
            self.assertNotIn("proxy_intercept_errors", directives)

    def test_the_pages_are_served_from_an_internal_location_with_ssi(self):
        for name, server in (("admin", self.admin), ("web", self.web)):
            with self.subTest(name):
                start = server.index("    location /_sycs_gateway_error/ {\n")
                block = server[start : server.index("\n    }\n", start)]
                for line in ("internal;", "root /srv/errors;", "ssi on;", "default_type text/html;", "charset utf-8;"):
                    self.assertIn(f"        {line}\n", block)
                self.assertIn('add_header Cache-Control "no-store" always;', block)

    def test_the_image_carries_every_page(self):
        for name, (path, _stylesheet, _script) in GATEWAY.items():
            line = f"COPY docker/nginx/{path.name} /srv/errors/_sycs_gateway_error/{name}.html\n"
            self.assertIn(line, self.dockerfile, name)

    def test_the_smoke_test_asks_for_the_pages_it_can_reach(self):
        """本物の nginx で確かめるのは、上流が居ないだけで出せる 2 枚（管理画面・Web）。

        配信の 1 枚は、配信を止めても nginx が 60 秒待つので、確かめていない（返す仕組みは同じ内側の場所。/dlaudio/ が
        そのページを指していることは、上の test_each_server_points_at_its_own_page が見る）。
        """
        smoke = read(NGINX / "smoke.sh")
        for stylesheet in ("/static/css/app.css", "/static/styles.css"):
            self.assertEqual(len(re.findall(rf"^gateway_page_is {re.escape(stylesheet)} ", smoke, re.M)), 1, stylesheet)

    def test_tailwind_reads_the_classes_of_every_page(self):
        """ページの class が、そのページの読む CSS に入ること（Tailwind が class を拾う先に、ページが入っている）。"""
        web = read(ROOT / "webapp" / "tailwind.css")
        admin = read(ROOT / "webapp_admin" / "tailwind.css")
        self.assertIn('@source "../docker/nginx/web-not-found.html";', web)
        self.assertIn('@source "../docker/nginx/gateway-error-web.html";', web)
        self.assertIn('@source "../docker/nginx/gateway-error-admin.html";', admin)
        self.assertIn('@source "../docker/nginx/gateway-error-dlaudio.html";', admin)
        self.assertIn('@source "../rust/apps/cdn/src/page.rs";', admin)

    def test_the_screenshot_tool_serves_the_same_files(self):
        spec = importlib.util.spec_from_file_location("ui_fixtures_errors", ROOT / "tools" / "ui" / "fixtures.py")
        assert spec is not None and spec.loader is not None
        fixtures = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(fixtures)
        pages = {ROOT / path for path in fixtures.GATEWAY_PAGES.values()}
        self.assertEqual(pages, {path for path, _stylesheet, _script in GATEWAY.values()})
        self.assertEqual(fixtures.GATEWAY_ECHO, STATUS_ECHO)
        body = fixtures.gateway_page(ROOT, "admin", "503")
        self.assertIsNotNone(body)
        self.assertIn(">503</p>", body)
        self.assertNotIn("echo var", body)
        self.assertIsNone(fixtures.gateway_page(ROOT, "admin", "abc"))


if __name__ == "__main__":
    unittest.main()
