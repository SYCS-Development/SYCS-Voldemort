"""配信（/dlaudio）の案内のページが読む CSS とスクリプトの、つなぎのテスト。

配信の案内のページ（リンクの期限切れなど）は、Rust が HTML を組み立てる（rust/apps/cdn/src/page.rs）。見た目は
管理画面と同じ CSS の class で付け、CSS とスクリプトは `/dlaudio/static/` の下から読む。配信のリンクを外へ出している
ホストには `/dlaudio/` の下しか通していないことがあり、管理画面の `/static/` が届かないため。

ページ（Rust）・nginx の設定・イメージ・撮る道具の 4 か所が同じ URL と同じファイルを指していないと、案内のページが
飾りなしの素の文字で出る（2026-12-01 まで、別の理由で実際にそう出ていた）。ここで、4 か所が合っていることを見る。
"""

import importlib.util
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PAGE = ROOT / "rust" / "apps" / "cdn" / "src" / "page.rs"
TEMPLATE = ROOT / "docker" / "nginx" / "sycs.conf.template"
HEADERS = ROOT / "docker" / "nginx" / "sycs-admin-static-headers.conf"
DOCKERFILE = ROOT / "docker" / "nginx" / "Dockerfile"
SMOKE = ROOT / "docker" / "nginx" / "smoke.sh"
ADMIN_STATIC = ROOT / "webapp_admin" / "static"
# 案内のページが読むもの（URL → nginx のイメージの中の置き場）。
ASSETS = {
    "/dlaudio/static/app.css": "/srv/admin/static/css/app.css",
    "/dlaudio/static/browser-check.js": "/srv/admin/static/js/browser-check.js",
}


def read(path: Path) -> str:
    """ファイルを読む。"""
    return path.read_text(encoding="utf-8")


def admin_server() -> str:
    """nginx の設定のうち、管理画面と配信（5001 番）の server の部分。"""
    template = read(TEMPLATE)
    start = template.index("    listen 5001;")
    return template[start : template.index("    listen 8000;")]


def location(server: str, head: str) -> str:
    """`location <head> {` から、その閉じかっこまで（中に入れ子の {} は無い前提）。"""
    start = server.index(f"    location {head} {{\n")
    return server[start : server.index("\n    }\n", start)]


def header_lines(text: str) -> list[str]:
    """add_header の行（前後の空白を除く）。"""
    return [line.strip() for line in text.splitlines() if line.strip().startswith("add_header ")]


class CdnPageAssetTests(unittest.TestCase):
    """案内のページ・nginx・イメージ・撮る道具が、同じ URL と同じファイルを指している。"""

    def test_the_page_reads_exactly_the_two_files_under_dlaudio(self):
        page = read(PAGE)
        self.assertEqual(re.findall(r'<link rel="stylesheet" href="([^"]+)">', page), ["/dlaudio/static/app.css"] * 2)
        self.assertEqual(
            re.findall(r'<script src="([^"]+)"></script>', page), ["/dlaudio/static/browser-check.js"] * 2
        )
        # 管理画面の /static/ は、配信のリンクのホストには通っていないことがある。そこから読ませない。
        self.assertNotIn('"/static/', page)

    def test_nginx_serves_each_file_from_the_admin_static_files(self):
        server = admin_server()
        for url, target in ASSETS.items():
            block = location(server, f"= {url}")
            self.assertIn(f"        alias {target};\n", block, url)
            self.assertIn("        include /etc/nginx/sycs-static-types.conf;\n", block, url)
            self.assertIn("        include /etc/nginx/sycs-admin-static-headers.conf;", block, url)
            relative = target.removeprefix("/srv/admin/static/")
            self.assertTrue((ADMIN_STATIC / relative).is_file(), relative)
        self.assertEqual(len(re.findall(r"location = /dlaudio/static/", server)), len(ASSETS))

    def test_the_two_files_get_the_same_headers_as_the_admin_static_files(self):
        """/static/ の場所に直に書いてある見出しと、include するファイルの見出しが、同じ並び・同じ値。"""
        static = header_lines(location(admin_server(), "/static/"))
        self.assertEqual(header_lines(read(HEADERS)), static)
        self.assertGreaterEqual(len(static), 9)

    def test_the_image_carries_the_header_file(self):
        self.assertIn("COPY docker/nginx/sycs-admin-static-headers.conf /etc/nginx/\n", read(DOCKERFILE))

    def test_the_smoke_test_compares_both_files_with_the_admin_ones(self):
        smoke = read(SMOKE)
        for url in ASSETS:
            self.assertIn(f'fetch "$ADMIN{url}"\n', smoke)
        self.assertEqual(smoke.count('cmp -s "$work/body" "$work/app.css"'), 1)
        self.assertEqual(smoke.count('cmp -s "$work/body" "$work/browser-check.js"'), 1)

    def test_the_screenshot_tool_answers_the_same_urls(self):
        spec = importlib.util.spec_from_file_location("ui_fixtures_cdn", ROOT / "tools" / "ui" / "fixtures.py")
        assert spec is not None and spec.loader is not None
        fixtures = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(fixtures)
        wanted = {url: target.removeprefix("/srv/admin/static/") for url, target in ASSETS.items()}
        self.assertEqual(fixtures.CDN_ASSETS, wanted)


if __name__ == "__main__":
    unittest.main()
