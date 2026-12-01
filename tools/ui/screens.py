#!/usr/bin/env python3
"""画面のスクリーンショットを撮る（人が、手元の PC のブラウザで回す。CI では回さない）。

    python tools/ui/screens.py --root . --out <置き場> --channel msedge --only web-

CI では回さない: 全部の場面を撮って main と比べるジョブを 2026-12-01 に足したが、重すぎて時間切れになり、同じ日に
外した（本人の指示。docs/CI.ja.md の 2.）。画面を変えたら、触った画面の場面を --only で選んで、手元で撮る。

サーバーは立てない。ブラウザ（Playwright の Chromium）が出す要求を全部この道具が受けて、その場で答える:

  静的ファイル        root の下のファイルをそのまま返す（webapp/static・webapp_admin/static）
  管理画面のページ    テンプレート（webapp_admin/templates）を Jinja2 で描いて返す
  API                 決めてある偽物の答えを返す（tools/ui/fixtures.py。貴金属サイトは作った相場、管理画面は
                      Rust のテストの基準に入っている答え）。書き込みの要求は受けない（405）。押したあとの姿を
                      撮る場面だけ、場面が決めた答えを返す: 基準の中から名前で選んだ答えを順に（"replies"。
                      fixtures.admin_replies）か、道すじごとに差し替えた答え（"answers"）
  案内のページ        貴金属サイトの無い URL は nginx が返すファイル、配信（/dlaudio）は Rust のテストの基準の答え
  外（ほかのホスト）  出さない（止める。止めたものは report.json に残す）

本番と同じ見出し（Content-Security-Policy など）を付けて返すので、見出しが止めるもの（インラインのスタイルなど）は、
ここでも止まる。

撮る場面は fixtures.scenes()。場面ごとに、画面の幅（パソコン・スマホ）と配色（ライト・ダーク）の 4 通りを撮る。
時計は決めた時刻に止め、動きは止めて撮る（毎回同じ絵になるように）。

--root に別の木（main を取り出したものなど）を渡すと、この道具のまま、その木の画面を撮る（直す前と後を、
同じ撮り方で比べるため）。

撮れなかった場面が 1 つでもあれば、終わりの値は 1（絵と report.json は、撮れた分だけ残す）。

--shard 1/2 のように渡すと、場面を分けて撮る（全部の場面を撮るときに、2 つを同時に回して時間を半分にする）。
記録は report.1of2.json のように、分担ごとの名前で置く。

■ 使うブラウザと部品

--channel に msedge か chrome を渡すと、その PC に入っているブラウザを使う（Playwright のブラウザは取ってこない）。
要る部品は tools/ui/requirements.txt（リポジトリの外に作った仮想環境に入れる）。文字の形や絵の細部は OS と
ブラウザで変わるので、撮った絵は、同じ PC で撮った絵とだけ比べる（tools/ui/compare.py）。
"""

from __future__ import annotations

import argparse
import json
import re
import sys
import time
import traceback
from pathlib import Path
from urllib.parse import urlsplit

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import fixtures  # noqa: E402

CONTENT_TYPES = {
    ".html": "text/html; charset=utf-8",
    ".css": "text/css; charset=utf-8",
    ".js": "text/javascript; charset=utf-8",
    ".json": "application/json",
    ".webmanifest": "application/manifest+json",
    ".svg": "image/svg+xml",
    ".png": "image/png",
    ".webp": "image/webp",
    ".ico": "image/x-icon",
    ".woff": "font/woff",
    ".woff2": "font/woff2",
    ".map": "application/json",
}
# 管理画面の見出しを取り出す基準（本物の管理画面が HTML のページに付けた見出し）。
ADMIN_HEADER_SOURCE = fixtures.ADMIN_FIXTURES / "templates" / "expected.json"
ADMIN_HEADER_NAMES = ("content-security-policy", "referrer-policy", "x-content-type-options", "x-frame-options")
WEB_HEADER_SOURCE = Path("docker") / "nginx" / "sycs-web-security-headers.conf"
NO_STORE = "no-store, no-cache, must-revalidate, max-age=0"
NOT_FOUND = {"detail": "Not Found"}
# いま撮っている場面で、書き込みの要求に順に返す答え（fixtures.admin_replies）。場面ごとに shoot() が入れ直し、
# 答えた分だけ減る。空なら、書き込みの要求には 405 を返す（ふだんの場面）。場面の操作（sql_run）も、次に返す答えの
# SQL を見る。
REPLIES: list[dict] = []


def web_headers(root: Path) -> dict[str, str]:
    """貴金属サイトの答えに付ける見出し（nginx の設定に書いてある 8 つ）。"""
    path = root / WEB_HEADER_SOURCE
    if not path.is_file():
        return {}
    found = re.findall(r'^add_header (\S+) "([^"]*)" always;$', path.read_text(encoding="utf-8"), re.MULTILINE)
    return dict(found)


def html_steps(document: dict) -> list[dict]:
    """基準の中の、HTML の答えを返した段（要求と答えの組）。"""
    steps: list[dict] = []
    for case in document.get("cases", []):
        for step in case.get("steps") or ([case] if "response" in case else []):
            headers = dict(step.get("response", {}).get("headers", []))
            if headers.get("content-type", "").startswith("text/html"):
                steps.append(step)
    return steps


def admin_headers(root: Path) -> dict[str, str]:
    """管理画面のページに付ける見出し（基準に入っている、本物の管理画面の HTML の答えのもの）。"""
    path = root / ADMIN_HEADER_SOURCE
    if not path.is_file():
        return {}
    for step in html_steps(json.loads(path.read_text(encoding="utf-8"))):
        headers = dict(step["response"]["headers"])
        if "content-security-policy" in headers:
            return {name: headers[name] for name in ADMIN_HEADER_NAMES if name in headers}
    return {}


def send_json(route, status: int, payload: object, headers: dict[str, str]) -> None:
    """JSON の答え。"""
    body = json.dumps(payload, ensure_ascii=False)
    route.fulfill(status=status, headers={**headers, "content-type": "application/json"}, body=body)


def send_file(route, base: Path, relative: str, headers: dict[str, str]) -> None:
    """base の下のファイルを返す（base の外と、無いファイルは 404）。"""
    target = (base / relative).resolve()
    if base not in target.parents or not target.is_file():
        send_json(route, 404, NOT_FOUND, headers)
        return
    kind = CONTENT_TYPES.get(target.suffix.lower(), "application/octet-stream")
    route.fulfill(status=200, headers={**headers, "content-type": kind}, body=target.read_bytes())


class Site:
    """ブラウザの要求に、その場で答える（1 つの木ぶん）。"""

    def __init__(self, root: Path) -> None:
        """root の木から、答えに要るものを読んでおく。"""
        import jinja2
        import markupsafe

        self.root = root
        self.web_static = (root / "webapp" / "static").resolve()
        self.admin_static = (root / "webapp_admin" / "static").resolve()
        self.web_headers = web_headers(root)
        self.admin_headers = admin_headers(root)
        self.admin_api = fixtures.admin_api_index(root)
        self.cdn_pages = fixtures.cdn_pages(root)
        self.blocked: list[str] = []
        self.unmocked: list[str] = []
        self.templates = jinja2.Environment(
            loader=jinja2.FileSystemLoader(str(root / "webapp_admin" / "templates")),
            autoescape=True,
        )

        def icon(name: str, css_class: str = "icon") -> markupsafe.Markup:
            """テンプレートの icon（同梱のスプライトを指す svg）。"""
            ident = markupsafe.escape(name.removeprefix("bi-"))
            css = markupsafe.escape(css_class)
            return markupsafe.Markup(
                f'<svg class="{css}" aria-hidden="true" focusable="false">'
                f'<use href="/static/icons/sprite.svg#{ident}"></use></svg>'
            )

        self.templates.globals.update(
            admin_asset_url=lambda path: f"/static/{path}?v=ui",
            icon=icon,
            url_for=fixtures.url_for,
        )

    # ── 貴金属サイト ────────────────────────────────────────────────

    def web_api(self, route, request, url) -> None:
        """貴金属サイトの API（GET だけ。知らない道すじは 404 にして、report.json に残す）。"""
        target = url.path + (f"?{url.query}" if url.query else "")
        answer = fixtures.web_api(target) if request.method == "GET" else None
        if answer is None:
            self.unmocked.append(f"{request.method} {target}")
            answer = (404, NOT_FOUND)
        send_json(route, answer[0], answer[1], self.web_headers)

    def web_missing(self, route, path: str) -> None:
        """貴金属サイトの無い URL（予約の先頭の下は JSON の 404、ほかは案内のページ。nginx と同じ）。"""
        first = path.strip("/").split("/", 1)[0]
        page = self.root / fixtures.WEB_NOT_FOUND
        if first in fixtures.WEB_RESERVED or not page.is_file():
            send_json(route, 404, NOT_FOUND, self.web_headers)
            return
        headers = {**self.web_headers, "cache-control": NO_STORE, "content-type": CONTENT_TYPES[".html"]}
        route.fulfill(status=404, headers=headers, body=page.read_bytes())

    def web(self, route, request, url) -> None:
        """貴金属サイト（webapp/static と /api/）。"""
        path = url.path
        if path in ("/", "/index.html"):
            send_file(route, self.web_static, "index.html", {**self.web_headers, "cache-control": NO_STORE})
        elif path == "/manifest.webmanifest":
            send_file(route, self.web_static, "manifest.webmanifest", self.web_headers)
        elif path.startswith("/static/"):
            send_file(route, self.web_static, path[len("/static/") :], self.web_headers)
        elif path.startswith("/api/"):
            self.web_api(route, request, url)
        elif path.startswith(fixtures.GATEWAY_ROUTE):
            self.gateway_page(route, "web", path, self.web_headers)
        else:
            self.web_missing(route, path)

    def gateway_page(self, route, kind: str, path: str, headers: dict) -> None:
        """上流に届かないときの案内のページ（nginx が自分で返す 502・503・504。番号は、道すじの最後）。"""
        status = path.rsplit("/", 1)[-1]
        body = fixtures.gateway_page(self.root, kind, status)
        if body is None:
            send_json(route, 404, NOT_FOUND, {})
            return
        headers = {**headers, "cache-control": NO_STORE, "content-type": CONTENT_TYPES[".html"]}
        route.fulfill(status=int(status), headers=headers, body=body)

    # ── 管理画面と配信 ──────────────────────────────────────────────

    def admin_page(self, route, path: str) -> None:
        """管理画面のページ（テンプレートを描く）。表に無い道すじは、エラーのページ（404）。"""
        page = fixtures.ADMIN_PAGES.get(path) or fixtures.ADMIN_PAGES["/admin/no-such-page"]
        context = {
            "session": fixtures.SESSION,
            "csrf_token": fixtures.CSRF_TOKEN,
            "messages": [],
            **page["ctx"],
        }
        body = self.templates.get_template(page["template"]).render(**context)
        headers = {**self.admin_headers, "content-type": CONTENT_TYPES[".html"]}
        route.fulfill(status=page.get("status", 200), headers=headers, body=body)

    def admin_api_answer(self, route, request, path: str) -> None:
        """管理画面の API（GET だけ。基準に無い道すじは 404 にして、report.json に残す）。

        書き込みの要求は 405。ただし、場面が答えを決めてあれば（REPLIES）、その答えを順に返す。
        """
        if request.method != "GET":
            reply = REPLIES[0] if REPLIES else None
            if reply and reply["method"] == request.method and reply["path"] == path:
                REPLIES.pop(0)
                route.fulfill(status=reply["status"], headers={"content-type": reply["kind"]}, body=reply["body"])
                return
            send_json(route, 405, {"detail": "画面の確かめでは書き込みません。"}, {})
            return
        answer = self.admin_api.get(path)
        if answer is None:
            self.unmocked.append(f"{request.method} {path}")
            send_json(route, 404, NOT_FOUND, {})
            return
        route.fulfill(status=answer[0], headers={"content-type": answer[1]}, body=answer[2])

    def cdn_page(self, route, path: str) -> None:
        """配信の案内のページ（Rust のテストの基準に入っている答えを、見出しごと返す）。"""
        status = path.rsplit("/", 1)[-1]
        page = self.cdn_pages.get(int(status)) if status.isdigit() else None
        if page is None:
            send_json(route, 404, NOT_FOUND, {})
            return
        headers = {name: value for name, value in page[0] if name.lower() != "content-length"}
        route.fulfill(status=int(status), headers=headers, body=page[1])

    def admin(self, route, request, url) -> None:
        """管理画面（webapp_admin/static・/admin/api/・ページ）と、同じホストの配信（/dlaudio/）。"""
        path = url.path
        if path.startswith("/static/"):
            send_file(route, self.admin_static, path[len("/static/") :], {})
        elif path.startswith("/admin/api/"):
            self.admin_api_answer(route, request, path)
        elif path in fixtures.CDN_ASSETS:
            send_file(route, self.admin_static, fixtures.CDN_ASSETS[path], {})
        elif path.startswith("/dlaudio" + fixtures.GATEWAY_ROUTE):
            self.gateway_page(route, "cdn", path, {})
        elif path.startswith(fixtures.GATEWAY_ROUTE):
            self.gateway_page(route, "admin", path, {})
        elif path.startswith("/dlaudio/"):
            self.cdn_page(route, path)
        else:
            self.admin_page(route, path)

    def handle(self, route, request) -> None:
        """要求 1 つに答える（知らないホストへは出さない）。"""
        url = urlsplit(request.url)
        origin = f"{url.scheme}://{url.netloc}"
        try:
            if origin == fixtures.WEB_ORIGIN:
                self.web(route, request, url)
            elif origin == fixtures.ADMIN_ORIGIN:
                self.admin(route, request, url)
            else:
                self.blocked.append(request.url)
                route.abort()
        except Exception:  # 答えを作れなかったことを、その要求の失敗として残す（道具を止めない）
            self.unmocked.append(f"{request.method} {request.url}: {traceback.format_exc(limit=3)}")
            try:
                route.abort()
            except Exception:  # もう答えた要求（答えの途中で落ちた）は、止められない
                pass


# ── 開いたあとにすること ───────────────────────────────────────────────
#
# 何かが起きるのを待つときは、要素を探す待ち方（locator(...).wait_for）を使う。page.wait_for_function は使わない:
# 条件がすぐに成り立たないと、ページの中で文字を JavaScript として動かして見張るので、本番と同じ CSP
# （'unsafe-eval' を許していない）に止められて EvalError になる（すぐ成り立つときだけ通るので、気づきにくい）。


def open_first_faq(page) -> None:
    """よくある質問の 1 つ目を開く（開閉の作りが変わっても押せるように、ボタンでも summary でも探す）。"""
    target = page.locator("#faqAccordion button, #faqAccordion summary").first
    target.scroll_into_view_if_needed()
    target.click()
    page.wait_for_timeout(600)


def calculate_gold(page) -> None:
    """純度計算に 12.5 グラムを入れて計算する。"""
    page.locator("#calcGrams").fill("12.5")
    # 開いたときの計算の結果がもう出ているので、押したあとの答えが届くのを待つ（出ているかどうかでは見分けられない）。
    with page.expect_response(lambda response: "/api/prices/calculate" in response.url, timeout=10000):
        page.locator("#calcButton").click()
    page.locator("#calcResult > *").first.wait_for(state="attached", timeout=10000)
    page.wait_for_timeout(300)


def open_landing_menu(page) -> None:
    """ランディングのスマホ用のナビを開く（ボタンは開く先を指す属性で探す。class は見た目の都合で変わる）。

    パソコンの幅ではボタンが隠れているので、押さない（開いていない絵になる）。
    """
    toggle = page.locator('button[aria-controls="landing-nav-mobile"]')
    if not toggle.is_visible():
        return
    toggle.click()
    opened = 'button[aria-controls="landing-nav-mobile"][aria-expanded="true"]'
    page.locator(opened).wait_for(state="attached", timeout=5000)
    page.wait_for_timeout(300)


def maximize_window(page) -> None:
    """開いている窓を最大化する（狭い画面では最初から画面いっぱいで、ボタンも出ていないので、何もしない）。"""
    button = page.locator('#window-layer button[aria-label="最大化"]').first
    if button.is_visible():
        button.click()
    page.wait_for_timeout(400)


def open_start_menu(page) -> None:
    """スタートメニューを開く（窓を開いたあと。もう開いていれば、そのまま）。"""
    start = page.locator("#start-button")
    if start.get_attribute("aria-expanded") != "true":
        start.click()
    page.wait_for_selector("#start-menu:not([hidden])", timeout=5000)
    page.wait_for_timeout(400)


def open_user_menu(page) -> None:
    """利用者のメニューを開く（窓が無いと起動のときにスタートメニューが開くので、Esc で閉じてから押す）。"""
    page.keyboard.press("Escape")
    page.wait_for_selector("#start-menu[hidden]", state="attached", timeout=5000)
    page.locator("#user-button").click()
    page.wait_for_selector("#user-menu:not([hidden])", timeout=5000)
    page.wait_for_timeout(400)


def operate_windows(page) -> None:
    """デスクトップの操作をひととおりする（撮る絵で、操作のあとの姿が正しいかを見る）。

    開いている窓（logging）を題の帯で動かし、スタートから 2 つ目（welcome）を開いて最小化し、3 つ目（vc-notify）を
    開いて閉じる。終わりは: 動かした窓が手前・タスクバーに 2 つ（最小化した方は薄い）・閉じた窓のボタンは無い。
    狭い画面では窓が画面いっぱいなので、動かす操作は効かない（それで正しい）。
    """
    titlebar = page.locator('#window-layer [data-app-id="logging"] > div').first
    box = titlebar.bounding_box()
    if box:
        page.mouse.move(box["x"] + 160, box["y"] + box["height"] / 2)
        page.mouse.down()
        page.mouse.move(box["x"] + 520, box["y"] + box["height"] / 2 + 60, steps=8)
        page.mouse.up()
    for app_id in ("welcome", "vc-notify"):
        page.locator("#start-button").click()
        page.locator(f'#start-groups button[data-app-id="{app_id}"]').click()
        page.wait_for_selector(f'#window-layer [data-app-id="{app_id}"]', timeout=5000)
        quiet(page, 3000)
    page.locator('#window-layer [data-app-id="vc-notify"] button[aria-label="閉じる"]').click()
    page.wait_for_selector('#window-layer [data-app-id="vc-notify"]', state="detached", timeout=5000)
    page.locator('#window-layer [data-app-id="welcome"] button[aria-label="最小化"]').click()
    page.wait_for_selector('#window-layer [data-app-id="welcome"][data-minimized]', state="attached", timeout=5000)
    # 押した場所にポインタが残ると、その下のボタンが「上に乗っている」色で写るので、隅へ逃がす
    page.mouse.move(0, 0)
    page.wait_for_timeout(400)


# 管理画面の小さな部品（webapp_admin/static/js/lib/）を、開いた窓の中に並べ、トーストを 4 種類出す。部品の見た目を
# 1 枚で確かめるための見本（中身は本物のアプリではない）。モジュールは、画面が読み込んだものと同じものを読む。
SHOW_PARTS = """async () => {
  const { el, field, loading, icon } = await import("/static/js/lib/dom.js");
  const { createTabs } = await import("/static/js/lib/tabs.js");
  const { toast } = await import("/static/js/lib/toast.js");
  const { fillSelect } = await import("/static/js/lib/choices.js");
  const body = document.querySelector("#window-layer > div").children[1];
  // 借りている窓（設定のパネル）は、中身の余白を自分で持つ印（data-plain・data-fill）を窓の中身の入れ物に付けて
  // いる。付けたままだと、見本の部品が窓の端にぴったり付いて撮れる（本物の、余白のある窓の姿にならない）。
  delete body.dataset.plain;
  delete body.dataset.fill;
  const select = fillSelect(el("select", { class: "select w-full" }),
    [{ value: "1", label: "#general" }, { value: "2", label: "#random" }], { placeholder: "未設定", value: "1" });
  const input = el("input", { class: "input w-full", value: "こんにちは" });
  // 複数行の欄は、決まり（docs/DESIGN_SYSTEM.ja.md の 4.）どおり rounded-box を付ける（付けないと丸薬の形になる）。
  const area = el("textarea", { class: "textarea w-full rounded-box", text: "複数行の入力" });
  const tabs = createTabs([
    { title: "入力の行（field）", node: el("div", { class: "flex flex-col gap-4" },
        field("名前", input, "補足の文です。長い補足は折り返して、入力欄の幅に収まります。"),
        field("チャンネル", select),
        field("入れ物を渡した欄", el("div", {}, area))) },
    { title: "数の印", node: el("div", {}, "2 つ目のタブ"), badge: 3 },
    { title: "読み込み中", node: loading() },
  ]);
  const note = el("p", {}, icon("bi-info-circle-fill"), " 字の大きさのアイコン（icon）");
  body.replaceChildren(tabs.el, loading("読み込みの印（loading）"), note);
  toast("お知らせ（info）", "info", { duration: 0 });
  toast("保存しました（success）", "success", { duration: 0 });
  toast("注意（warning）。長い文は折り返して、閉じるボタンは 1 行目に留まります。", "warning", { duration: 0 });
  toast("保存に失敗しました（danger）", "danger", { duration: 0 });
  return true;
}"""


def show_parts(page) -> None:
    """開いた窓の中身を、小さな部品の見本に入れ替え、トーストを出す。"""
    page.evaluate(SHOW_PARTS)
    page.wait_for_timeout(400)


def open_dropdown(page, menu: str) -> None:
    """開くメニュー（<details class="dropdown">）のボタン（<summary>）を押して、開くのを待つ。"""
    page.locator(f"{menu} > summary").click()
    page.locator(f"{menu}[open]").wait_for(state="attached", timeout=5000)
    page.wait_for_timeout(400)


def open_range_menu(page) -> None:
    """表示期間のメニューを開く（貴金属サイトの上の帯）。"""
    open_dropdown(page, "#rangeDropdown")


def open_notify_menu(page) -> None:
    """通知のメニューを開く（貴金属サイトの上の帯）。"""
    open_dropdown(page, "#notifyDropdown")


def maximize_gold_chart(page) -> None:
    """金のグラフを全画面のダイアログで開く。"""
    page.locator('[data-chart="gold"][data-chart-action="maximize"]').click()
    page.locator("#chartMaximizeModal[open]").wait_for(state="attached", timeout=5000)
    # 押した所がそのままグラフの上に来るので、指（の位置）をグラフの外へ逃がす（十字線と吹き出しを写さない）。
    page.mouse.move(1, 1)
    page.wait_for_timeout(600)


# 金のグラフと、その入れ物（カード）の幅。グラフは幅を px で持つ（Lightweight Charts が、入れ物の大きさの変化を
# 見て付け直す）ので、入れ物が縮んだことがグラフに伝わらないと、大きいままカードからはみ出す。
CHART_WIDTHS = """() => {
  const chart = document.querySelector("#goldChart");
  const inner = chart.querySelector("table, canvas");
  const card = document.querySelector('article[data-metal="gold"]');
  const page = document.documentElement;
  return {
    chart: Math.round(chart.getBoundingClientRect().width),
    inner: inner ? Math.round(inner.getBoundingClientRect().width) : 0,
    card: Math.round(card.getBoundingClientRect().width),
    column: Math.round(card.parentElement.getBoundingClientRect().width),
    overflow: page.scrollWidth - page.clientWidth,
  };
}"""


def chart_widths(page, when: str) -> dict:
    """グラフの幅を測り、入れ物に収まっていなければ例外にする（その場面の失敗になる）。

    見るのは 3 つ: グラフがカードより広くない・カードが、カードを並べる列より広くない（パソコンの幅では、はみ出した
    カードが隣の列に重なるだけで、ページは横に伸びない。ページの幅だけ見ていると見逃す）・ページが横に伸びていない。
    """
    page.wait_for_timeout(600)
    widths = page.evaluate(CHART_WIDTHS)
    fits = widths["inner"] <= widths["chart"] + 1 and widths["chart"] <= widths["card"]
    if not fits or widths["card"] > widths["column"] + 1 or widths["overflow"] > 1:
        raise RuntimeError(f"{when}、グラフが入れ物に収まっていない: {widths}")
    return widths


def restore_gold_chart(page) -> None:
    """金のグラフを拡大表示にしてから閉じ、元の幅に戻ることを確かめる（撮るのは、戻したあと）。

    2026-12-01 に本番で、拡大表示から戻してもグラフが大きいまま、カードからはみ出した。カードを並べる格子が
    中身の幅より縮まない作りで、入れ物が縮んだことがグラフに伝わっていなかった。
    """
    page.locator("#goldChart canvas").first.wait_for(state="attached", timeout=10000)
    before = chart_widths(page, "開いた直後")
    maximize_gold_chart(page)
    page.keyboard.press("Escape")
    page.locator("#chartMaximizeModal:not([open])").wait_for(state="attached", timeout=5000)
    after = chart_widths(page, "拡大表示から戻したあと")
    if abs(after["chart"] - before["chart"]) > 1:
        raise RuntimeError(f"拡大表示から戻したグラフの幅が、開く前と違う: {before['chart']} → {after['chart']}")
    page.mouse.move(1, 1)


def narrow_window_and_back(page) -> None:
    """画面を狭めて、グラフが一緒に縮むことを確かめ、元の幅に戻す（撮るのは、戻したあと）。

    スマホを横から縦に回したとき・パソコンで窓を狭めたときに当たる。上と同じ原因で、縮まなかった。
    """
    page.locator("#goldChart canvas").first.wait_for(state="attached", timeout=10000)
    before = chart_widths(page, "開いた直後")
    size = page.viewport_size
    # 本文の幅が実際に縮む所まで狭める（パソコンの幅は、本文の最大の幅〔1280px〕より狭く、2 列の並びのままの 1100px へ。
    # スマホの幅は 360px へ）。
    narrow = 360 if size["width"] < 600 else 1100
    page.set_viewport_size({"width": narrow, "height": size["height"]})
    narrowed = chart_widths(page, "画面を狭めたあと")
    if narrowed["chart"] >= before["chart"]:
        raise RuntimeError(f"画面を狭めても、グラフが縮んでいない: {before['chart']} → {narrowed['chart']}")
    page.set_viewport_size(size)
    after = chart_widths(page, "画面を戻したあと")
    if abs(after["chart"] - before["chart"]) > 1:
        raise RuntimeError(f"画面を戻したグラフの幅が、開いた直後と違う: {before['chart']} → {after['chart']}")


def show_summary_view(page) -> None:
    """マーケットの表示を「最新価格」に切り替える。"""
    page.locator("#marketViewSummary").click()
    page.wait_for_timeout(300)


def toggle_theme(page) -> None:
    """配色の切り替えボタンを押す（グラフが描けてから。描いたあとの色の付け直しを見るため）。"""
    page.locator("#goldChart canvas").first.wait_for(state="attached", timeout=10000)
    page.locator("#themeToggle").click()
    page.mouse.move(1, 1)
    page.wait_for_timeout(400)


def open_forecast_details(page) -> None:
    """金のカードの「予測の根拠」の「詳細を見る」を開く。"""
    target = page.locator("#goldWidgetForecastNote summary").first
    target.wait_for(timeout=10000)
    target.scroll_into_view_if_needed()
    target.click()
    page.wait_for_timeout(300)


# 利用者の一覧に並ぶ ID の詳細は、基準に無い（基準の詳細は、一覧に出てこない ID のもの）。詳細を開くときだけ、要求の
# 行き先を、基準にある詳細（中身がいちばん多い、BAN 中の利用者）へ差し替えて、この道具に答えさせる。一覧の要求
# （/users/state?…）は、この形に当たらない。
USER_DETAIL = re.compile(r"/admin/api/users/state/[^/?]+")
USER_DETAIL_SOURCE = "/admin/api/users/state/555555555555555555"


def open_user_detail(page) -> None:
    """利用者の一覧の最後の行（BAN 中）の「詳細」を押し、開いた詳細の節を窓の上端まで送る。"""
    page.route(
        USER_DETAIL,
        lambda route: route.fallback(url=USER_DETAIL.sub(USER_DETAIL_SOURCE, route.request.url, count=1)),
    )
    window = page.locator('#window-layer [data-app-id="user-state"]')
    window.get_by_role("button", name="詳細", exact=True).last.click()
    window.get_by_text("履歴（").wait_for(timeout=5000)
    window.locator("section").last.evaluate("(node) => node.scrollIntoView({ block: 'start' })")
    page.wait_for_timeout(400)


def type_guild_id(page) -> None:
    """サーバーのデータの窓で、確かめのサーバー ID を打つ（消すボタンが押せる姿になる。押さない）。"""
    guild_id = page.locator('meta[name="guild-id"]').get_attribute("content") or ""
    window = page.locator('#window-layer [data-app-id="guild-data"]')
    window.locator('input[aria-label="確認のためのサーバーID"]').fill(guild_id)
    button = window.locator("button:enabled", has_text="このサーバーのデータを削除")
    button.wait_for(timeout=5000)
    button.scroll_into_view_if_needed()
    page.wait_for_timeout(400)


# ── 開発者パネル（webapp_admin/static/js/apps/dev.js）を押したあとの姿 ─────────────────────
#
# 開発者パネルは、押して初めて中身が出る面が多い（地震の一覧・設定の表示・ユーザーの調査）。押したあとの姿と、
# 誤りと空の姿を撮る。答えを変えたい要求は、このページだけの route で先に答える（ページの route は、Site.handle を
# つないだ context の route より先に効く）。書き込み（POST）は Site が 405 で断るので、押すと誤りのトーストが出る。
# 誤りの答え（4xx・5xx）は、ブラウザのコンソールに「Failed to load resource」を残す（わざと出したもの）。

DEV_GUILD = "900000000000000001"
DEV_USER_ID = "123456789012345678"
# 調べたユーザーのアイコン（本物は cdn.discordapp.com。外へは出さないので、ここで小さな絵を返す）。
DEV_AVATAR = (
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8"><rect width="8" height="8" fill="#5865f2"/>'
    '<circle cx="4" cy="3.2" r="1.6" fill="#fff"/><path d="M1.5 8a2.5 2.5 0 0 1 5 0z" fill="#fff"/></svg>'
)
# JSONL がまだ無いプロセスのログ（テキストへ倒れたとき）。重大度ごとの色・例外の行が前の行の色を引き継ぐ・
# 長い行は折り返さずに横へ送る・絞り込みの欄が押せなくなる、を見る。
DEV_TEXT_LOG = {
    "source": "bot",
    "path": "/app/logs/bot.log",
    "structured": False,
    "lines": [
        "2026-11-30 11:58:00 [INFO] [system] main: 起動しました",
        "2026-11-30 11:58:01 [DEBUG] [voice] voice_check: 接続を確かめます",
        "2026-11-30 11:58:02 [WARNING] [tts] services.tts_queue: 読み上げが遅れています",
        "2026-11-30 11:58:03 [ERROR] [earthquake] services.earthquake_service: 受信に失敗しました",
        "Traceback (most recent call last):",
        '  File "/app/services/earthquake_service.py", line 120, in receive',
        "TimeoutError: 30 秒待っても答えがありませんでした",
        "2026-11-30 11:58:04 [INFO] [bot] main: " + "長い行は折り返さずに、横へ送って読みます。" * 6,
        "",
        "2026-11-30 11:58:05 [CRITICAL] [system] main: 停止しました",
    ],
}
DEV_ERROR = "画面の確かめ用の誤りです。"


def json_answer(status: int, payload: object):
    """route に渡す、決めた JSON を返す答え。"""
    body = json.dumps(payload, ensure_ascii=False)
    return lambda route: route.fulfill(status=status, content_type="application/json", body=body)


def dev_tab(page, name: str) -> None:
    """開発者パネルのタブを押す（名前で探す。class は見た目の都合で変わる）。"""
    page.get_by_role("tab", name=name, exact=True).click()
    page.wait_for_timeout(250)


def dev_settle(page) -> None:
    """押したあとの要求が答えられ、描き直されるのを待つ。"""
    quiet(page, 3000)
    page.wait_for_timeout(250)


def dev_press_through(page, *, pick_event: bool) -> None:
    """開発者パネルの、押すと中身が出るところを順に押す。

    送信: ギルドを選ぶ（3 つのチャンネルの欄に一覧が入る）。地震: 直近の地震を取得し（pick_event なら 1 件目を
    選び）、送信先のギルドを選ぶ（チャンネルの欄とリプレイのボタンが押せるようになる）。設定: 1 つ目の「表示」が
    404 になるギルド（ID が 12）なので、2 つ目を表示する。調査: ユーザーを調べる。最後に送信のタブで「転送」を
    押す（確かめの無い書き込み。405 で断られ、誤りのトーストが出る）。
    """
    page.get_by_label("ギルド", exact=True).select_option(DEV_GUILD)
    dev_settle(page)
    dev_tab(page, "地震")
    page.get_by_role("button", name="直近の地震を取得", exact=True).click()
    dev_settle(page)
    if pick_event:
        page.get_by_role("button", name="選ぶ", exact=True).first.click()
    page.get_by_label("送信先", exact=True).select_option(DEV_GUILD)
    dev_settle(page)
    dev_tab(page, "設定")
    page.get_by_role("button", name="表示", exact=True).nth(1).click()
    dev_settle(page)
    dev_tab(page, "調査")
    page.get_by_placeholder("ユーザーID").fill(DEV_USER_ID)
    page.get_by_role("button", name="調べる", exact=True).click()
    dev_settle(page)
    dev_tab(page, "送信")
    page.get_by_role("button", name="転送", exact=True).click()
    page.get_by_text("画面の確かめでは書き込みません。").wait_for(timeout=5000)
    # 押した場所にポインタが残ると、その下のボタンが「上に乗っている」色で写るので、隅へ逃がす
    page.mouse.move(0, 0)
    page.wait_for_timeout(300)


def operate_dev(page) -> None:
    """開発者パネルを、押して中身を出した姿にする（各タブは、そのあと 1 つずつ撮る）。

    ログはテキストへ倒れた答えを返す（JSONL の姿は admin-app-dev で撮れる）。
    """
    page.route(
        "https://cdn.discordapp.com/**",
        lambda route: route.fulfill(status=200, content_type="image/svg+xml", body=DEV_AVATAR),
    )
    page.route(re.compile(r"/admin/api/dev/logs\?"), json_answer(200, DEV_TEXT_LOG))
    dev_press_through(page, pick_event=True)


def dev_errors(page) -> None:
    """開発者パネルを、誤りと空の姿にする（各タブは、そのあと 1 つずつ撮る）。

    開き直す前に答えを差し替える: 一覧（overview）は、待機中のシグナル・キャッシュ・スティッキーを空にし、
    Discord に繋がらなかった理由（discord_error）を付ける。チャンネルの一覧・設定の表示・ログは 500、ユーザーは
    404、地震は「200 で、理由つきの空」（サーバーが取得の失敗を返す形）。そのうえで operate_dev と同じところを
    押す（チャンネルの欄が手入力に切り替わる・その場の誤りが出る）。
    """
    overview = page.evaluate("() => fetch('/admin/api/dev/overview').then((response) => response.json())")
    overview.update(
        pending_signals=[],
        stickies=[],
        cache={"entries": [], "expired": 0},
        discord_error="Discord API からギルドの一覧を取得できませんでした（画面の確かめ用の誤りです）。",
    )
    page.route(re.compile(r"/admin/api/dev/overview$"), json_answer(200, overview))
    page.route(re.compile(r"/admin/api/dev/channels\?"), json_answer(500, {"detail": DEV_ERROR}))
    page.route(
        re.compile(r"/admin/api/dev/earthquakes$"),
        json_answer(200, {"events": [], "error": "P2PQuake の API が 503 を返しました"}),
    )
    page.route(re.compile(r"/admin/api/dev/settings/"), json_answer(500, {"detail": DEV_ERROR}))
    page.route(re.compile(r"/admin/api/dev/user\?"), json_answer(404, {"detail": "ユーザーが見つかりません。"}))
    page.route(re.compile(r"/admin/api/dev/logs\?"), json_answer(500, {"detail": DEV_ERROR}))
    page.reload(wait_until="load")
    page.wait_for_selector('[role="tab"]', timeout=15000)
    quiet(page, 5000)
    dev_press_through(page, pick_event=False)


# SQL エディタの部品は、役割（エディタの名前・ボタンの名前）で探す。class は見た目の都合で変わる。
SQL_WINDOW = '#window-layer [data-app-id="sql"]'


def sql_run(page) -> None:
    """SQL エディタで「実行」を押し、答えが描かれるまで待つ。

    場面が答えを決めてあれば（REPLIES）、先にその答えの要求に書いてある SQL をエディタへ入れる（絵の中で、
    エディタの SQL と結果が食い違わないように）。
    """
    window = page.locator(SQL_WINDOW)
    editor = window.locator('textarea[aria-label="SQL"]')
    editor.wait_for(timeout=10000)
    if REPLIES and REPLIES[0].get("sql"):
        editor.fill(REPLIES[0]["sql"] + "\n")
    with page.expect_response(lambda response: "/admin/api/sql/query" in response.url, timeout=10000):
        window.get_by_role("button", name="実行", exact=True).click()
    page.wait_for_timeout(400)


def sql_write_mode(page) -> None:
    """切り替えのボタン（いまの状態の「読み取り専用」）を押す（書き込みにする前の、確かめのダイアログが出る）。"""
    page.locator(SQL_WINDOW).get_by_role("button", name="読み取り専用", exact=True).click()
    page.locator(f"{SQL_WINDOW} dialog[open]").wait_for(timeout=5000)
    page.wait_for_timeout(300)


def sql_confirm_write(page) -> None:
    """確かめのダイアログで「切り替える」を押し、切り替えのボタンの字が「書き込み」になるのを待つ。"""
    page.locator(f"{SQL_WINDOW} dialog[open]").get_by_role("button", name="切り替える", exact=True).click()
    page.locator(f"{SQL_WINDOW} dialog:not([open])").wait_for(state="attached", timeout=5000)
    page.locator(SQL_WINDOW).get_by_role("button", name="書き込み", exact=True).wait_for(timeout=5000)
    page.wait_for_timeout(300)


def sql_history(page) -> None:
    """結果の上の「履歴」のタブを押す。"""
    page.locator(SQL_WINDOW).get_by_role("button", name="履歴", exact=True).click()
    page.wait_for_timeout(300)


def sql_open_table(page) -> None:
    """木で public の users を開いて列を出し、その表の定義（DDL）を出す。

    木は画面が狭いと畳むので（スマホ幅。窓の幅ではなく画面の幅で決まる）、そのときは何もしない（畳んだ絵になる）。
    """
    window = page.locator(SQL_WINDOW)
    table = window.get_by_role("button", name="users", exact=True)
    if not table.is_visible():
        return
    table.click()
    # 定義のボタンは、表の名前のボタンと同じ行（親）にある
    with page.expect_response(lambda response: "/admin/api/sql/ddl" in response.url, timeout=10000):
        table.locator("xpath=..").get_by_role("button", name="定義（DDL）", exact=True).click()
    # 押した場所にポインタが残ると、その行の「上に乗っている」色と、行の操作のボタンが写るので、隅へ逃がす
    page.mouse.move(0, 0)
    page.wait_for_timeout(400)


def sql_suggest(page) -> None:
    """エディタに名前を打ちかけ（SELECT * FROM u）、Ctrl+Space で入力補完の候補を出す（木の表の名前と、キーワード）。"""
    editor = page.locator(f'{SQL_WINDOW} textarea[aria-label="SQL"]')
    editor.fill("SELECT *\n  FROM u")
    editor.press("End")
    editor.press("Control+Space")
    # 候補は、選んでいる 1 つ目に data-active が付く
    page.wait_for_selector(f"{SQL_WINDOW} button[data-active]", timeout=5000)
    page.wait_for_timeout(300)


def edit_first_field(page) -> None:
    """開いた設定のパネルの、最初の選択の欄を、いまと違う選択肢に変える（未保存の姿にする）。"""
    select = page.locator("#window-layer section select").first
    current = select.input_value()
    for value in select.locator("option").evaluate_all("(options) => options.map((option) => option.value)"):
        if value != current:
            select.select_option(value=value)
            break
    page.wait_for_timeout(300)


def save_panel(page) -> None:
    """設定のパネルの「保存」を押し、知らせ（トースト）が出るのを待つ（答えは場面の "answers" で決める）。"""
    page.get_by_role("button", name="保存", exact=True).click()
    page.locator('[role="status"]').first.wait_for(timeout=5000)
    # 押した場所にポインタが残ると、その下のボタンが「上に乗っている」色で写るので、隅へ逃がす
    page.mouse.move(0, 0)
    page.wait_for_timeout(400)


def add_to_collection(page) -> None:
    """設定のパネルの一覧の「追加」を、入力を空のまま押す（答えは場面の "answers" で決める）。

    検証の誤りは欄の下に出るので、そこが見えるよう、追加の入力の面を窓の中に送ってから撮る。
    """
    button = page.locator("#window-layer button", has_text="追加").first
    button.scroll_into_view_if_needed()
    with page.expect_response(lambda response: response.request.method == "POST", timeout=5000):
        button.click()
    page.mouse.move(0, 0)
    page.wait_for_timeout(400)


def open_remove_confirm(page) -> None:
    """設定のパネルの一覧の 1 行目の「削除」を押して、確かめのダイアログを出す（消さずに、出たところを撮る）。"""
    page.locator('#window-layer button[aria-label="削除"]').first.click()
    page.wait_for_selector("dialog[open]", timeout=5000)
    page.wait_for_timeout(400)


ACTIONS = {
    "open_first_faq": open_first_faq,
    "calculate_gold": calculate_gold,
    "open_landing_menu": open_landing_menu,
    "maximize_window": maximize_window,
    "open_start_menu": open_start_menu,
    "open_user_menu": open_user_menu,
    "operate_windows": operate_windows,
    "show_parts": show_parts,
    "open_range_menu": open_range_menu,
    "open_notify_menu": open_notify_menu,
    "maximize_gold_chart": maximize_gold_chart,
    "restore_gold_chart": restore_gold_chart,
    "narrow_window": narrow_window_and_back,
    "show_summary_view": show_summary_view,
    "toggle_theme": toggle_theme,
    "open_forecast_details": open_forecast_details,
    "open_user_detail": open_user_detail,
    "type_guild_id": type_guild_id,
    "operate_dev": operate_dev,
    "dev_errors": dev_errors,
    "sql_run": sql_run,
    "sql_write_mode": sql_write_mode,
    "sql_confirm_write": sql_confirm_write,
    "sql_history": sql_history,
    "sql_open_table": sql_open_table,
    "sql_suggest": sql_suggest,
    "edit_first_field": edit_first_field,
    "save_panel": save_panel,
    "add_to_collection": add_to_collection,
    "open_remove_confirm": open_remove_confirm,
}

# ── 壁紙（利用者ごとに選ぶ。webapp_admin/static/js/wm/wallpaper.js）──────────────────────────────
#
# 壁紙は localStorage に、利用者ごとの鍵で覚える。撮る道具の閲覧の場は毎回まっさらなので、覚えた値が別の場面に
# 持ち越されることは無い。確かめたいこと（壊れた値を捨てる・開き直しても残る）は、操作の中で確かめ、違えば
# 例外にして、その場面の失敗にする。

WALLPAPER_DIALOG = "dialog.modal[open]"
# 鍵（画面の <meta name="sycs-user-id"> から作る。wallpaper.js と同じ作り方）に値を入れる・読む。
WALLPAPER_SET = """(value) => {
  const id = document.querySelector('meta[name="sycs-user-id"]')?.content || "anonymous";
  localStorage.setItem("voldemort.desktop.wallpaper.v1." + id, value);
}"""
WALLPAPER_GET = """() => {
  const id = document.querySelector('meta[name="sycs-user-id"]')?.content || "anonymous";
  return localStorage.getItem("voldemort.desktop.wallpaper.v1." + id);
}"""


def reopen_desktop(page) -> None:
    """ページを開き直す（窓が無いと起動のときにスタートメニューが開くので、閉じておく）。"""
    page.reload(wait_until="load")
    quiet(page, 8000)
    page.wait_for_selector("#start-menu:not([hidden])", timeout=10000)
    page.keyboard.press("Escape")
    page.wait_for_selector("#start-menu[hidden]", state="attached", timeout=5000)


def seed_broken_wallpaper(page) -> None:
    """壊れた値（url() を抜け出そうとする data: でない値）を覚えさせて開き直し、捨てられて既定になることを確かめる。"""
    page.evaluate(WALLPAPER_SET, '{"kind":"image","data":"x\\") ; background:red"}')
    reopen_desktop(page)
    if page.evaluate(WALLPAPER_GET) is not None:
        raise RuntimeError("壊れた壁紙の値が、起動のあとも残っている")
    if page.evaluate("() => document.getElementById('desktop').dataset.wallpaper") is not None:
        raise RuntimeError("壊れた壁紙の値で、画像の壁紙になっている")


def open_wallpaper(page) -> None:
    """利用者のメニューから、壁紙を選ぶダイアログを開く。"""
    open_user_menu(page)
    page.locator("#user-menu").get_by_role("button", name="壁紙を変える").click()
    page.wait_for_selector(WALLPAPER_DIALOG, timeout=5000)
    page.mouse.move(0, 0)
    page.wait_for_timeout(400)


def close_wallpaper(page) -> None:
    """壁紙のダイアログを、題の横の閉じるボタンで閉じる。"""
    page.locator(WALLPAPER_DIALOG).get_by_role("button", name="壁紙の設定を閉じる").click()
    page.wait_for_selector(WALLPAPER_DIALOG, state="detached", timeout=5000)


def pick_wallpaper(page) -> None:
    """用意した壁紙（夕焼け）を選んで閉じ、開き直しても残っていることを確かめる（撮るのは開き直したあと）。"""
    open_wallpaper(page)
    page.locator(WALLPAPER_DIALOG).get_by_role("button", name="夕焼け").click()
    if page.locator(WALLPAPER_DIALOG).get_by_role("button", name="夕焼け").get_attribute("aria-pressed") != "true":
        raise RuntimeError("選んだ壁紙に、選んでいる印が付いていない")
    close_wallpaper(page)
    reopen_desktop(page)
    if "from-warning/30" not in (page.locator("#desktop").get_attribute("class") or ""):
        raise RuntimeError("開き直したら、選んだ壁紙が残っていない")
    page.mouse.move(0, 0)
    page.wait_for_timeout(400)


def sample_png(width: int = 320, height: int = 200) -> bytes:
    """撮るときに選ばせる画像（横は青から橙、縦に明るくなるグラデーションの PNG。標準ライブラリだけで作る）。"""
    import struct
    import zlib

    rows = bytearray()
    for y in range(height):
        rows.append(0)  # 行ごとのフィルタ（なし）
        for x in range(width):
            rows += bytes((40 + 200 * x // width, 80 + 120 * y // height, 200 - 120 * x // width))

    def chunk(kind: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    pixels = chunk(b"IDAT", zlib.compress(bytes(rows), 9))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + pixels + chunk(b"IEND", b"")


def pick_wallpaper_image(page) -> None:
    """自分の画像を選ぶ。先に画像でないファイルを選ばせて知らせが出ることを見てから、画像を選び、閉じて開き直す。"""
    open_wallpaper(page)
    picker = page.locator(f'{WALLPAPER_DIALOG} input[type="file"]')
    picker.set_input_files(files=[{"name": "note.txt", "mimeType": "text/plain", "buffer": b"not an image"}])
    # 知らせはダイアログの中に出る（外に出すと、幕の下で押せない）
    notice = page.locator(WALLPAPER_DIALOG).get_by_role("status").filter(has_text="画像として読めませんでした")
    notice.wait_for(timeout=5000)
    notice.get_by_role("button", name="閉じる").click()
    notice.wait_for(state="detached", timeout=5000)
    picker.set_input_files(files=[{"name": "sample.png", "mimeType": "image/png", "buffer": sample_png()}])
    page.wait_for_selector('#desktop[data-wallpaper="image"]', state="attached", timeout=10000)
    page.locator(WALLPAPER_DIALOG).get_by_role("button", name="自分の画像").wait_for(timeout=5000)
    close_wallpaper(page)
    reopen_desktop(page)
    stored = page.evaluate(WALLPAPER_GET) or ""
    if '"kind":"image"' not in stored or "data:image/jpeg;base64," not in stored:
        raise RuntimeError("選んだ画像が、JPEG の data: の URL として覚えられていない")
    page.wait_for_selector('#desktop[data-wallpaper="image"]', state="attached", timeout=5000)
    page.mouse.move(0, 0)
    page.wait_for_timeout(400)


ACTIONS.update(
    {
        "seed_broken_wallpaper": seed_broken_wallpaper,
        "open_wallpaper": open_wallpaper,
        "pick_wallpaper": pick_wallpaper,
        "pick_wallpaper_image": pick_wallpaper_image,
    }
)

# ページの下まで 1 画面ずつ送ってから、上に戻す（見えてから読み込む画像や、見えてから描くグラフを出し切る）。
SCROLL_THROUGH = """async () => {
  const step = window.innerHeight;
  for (let y = 0; y < document.documentElement.scrollHeight; y += step) {
    window.scrollTo(0, y);
    await new Promise((resolve) => setTimeout(resolve, 80));
  }
  window.scrollTo(0, 0);
  return true;
}"""

# 撮る直前に、文字の形と画像が出そろい、そのあとの描き直しが 2 回済むのを待つ（待たないと、同じ画面でも、画像の
# 読み込みや描き直しの途中が写って、数画素ずつ違う絵になる）。
SETTLE = """async () => {
  await document.fonts.ready;
  await Promise.all(Array.from(document.images, (image) => image.decode().catch(() => undefined)));
  await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  return true;
}"""


# 続けて撮った 2 枚が同じになるまで撮り直す回数の上限と、撮り直すまでの間（ミリ秒）。
STABLE_TRIES = 6
STABLE_PAUSE = 250


def capture(page, path: Path, full_page: bool) -> int:
    """続けて撮った 2 枚が同じになるまで撮り直して、最後の 1 枚を置く。撮った回数を返す。

    すりガラス（backdrop-filter）の下地や、あとから届く中身は、描き終わるまでに数フレームかかることがある。
    1 枚だけ撮ると、同じ画面でも、撮る瞬間によって数画素ずつ違う絵になる（CI で、同じ木を 2 回撮って確かめた）。
    """
    previous = None
    for attempt in range(1, STABLE_TRIES + 1):
        current = page.screenshot(full_page=full_page, animations="disabled", caret="hide")
        if current == previous:
            break
        previous = current
        page.wait_for_timeout(STABLE_PAUSE)
    path.write_bytes(current)
    return attempt


def quiet(page, timeout: int) -> bool:
    """通信が静まるのを待つ（定期的に取りに行く画面は静まらないので、時間で見切る）。"""
    try:
        page.wait_for_load_state("networkidle", timeout=timeout)
    except Exception:  # 時間切れ（Playwright の TimeoutError）。撮るのはやめない
        return False
    return True


def capture_each(page, scene: dict, path: Path) -> int:
    """場面の "each" に当たる要素（タブなど）を 1 つずつ押して、そのたびに撮る（<名前>~<番号>.png）。撮った数を返す。"""
    taken = 0
    for index, target in enumerate(page.locator(scene["each"]).all(), start=1):
        if not target.is_visible():
            continue
        target.click()
        page.wait_for_timeout(300)
        quiet(page, 3000)
        page.evaluate(SETTLE)
        capture(page, path.with_name(f"{path.stem}~{index}.png"), scene["full_page"])
        taken += 1
    return taken


def visit(page, scene: dict, path: Path) -> list[str]:
    """場面を開き、決めた操作をして、撮る。気づいたこと（静まらなかった、など）を返す。"""
    notes: list[str] = []
    page.goto(scene["url"], wait_until="load", timeout=30000)
    if not quiet(page, 8000):
        notes.append("通信が静まらなかった（開いた直後）")
    if scene.get("wait_for"):
        page.wait_for_selector(scene["wait_for"], timeout=15000)
        quiet(page, 5000)
    for action in scene.get("actions", []):
        ACTIONS[action](page)
    if scene["full_page"]:
        page.evaluate(SCROLL_THROUGH)
    page.wait_for_timeout(500)
    page.evaluate(SETTLE)
    attempts = capture(page, path, scene["full_page"])
    if attempts >= STABLE_TRIES:
        notes.append(f"絵が落ち着かなかった（{attempts} 回撮った）")
    elif attempts > 2:
        notes.append(f"{attempts} 回撮った")
    if scene.get("each"):
        notes.append(f"each: {capture_each(page, scene, path)} 枚")
    return notes


def answer_with(site: Site, method: str, answer: tuple[int, str, str]):
    """場面が決めた答え（fixtures の "answers"）を返す。決めた方法の要求だけ。ほかは、いつもの答え方に任せる。"""

    def handler(route, request) -> None:
        """要求 1 つに答える。"""
        if request.method != method:
            site.handle(route, request)
            return
        route.fulfill(status=answer[0], headers={"content-type": answer[1]}, body=answer[2])

    return handler


def shoot(browser, site: Site, scene: dict, viewport: str, scheme: str, out: Path) -> dict:
    """場面 1 つを、その幅・その配色で撮る。"""
    width, height = fixtures.VIEWPORTS[viewport]
    name = f"{scene['name']}__{viewport}__{scheme}"
    result: dict = {"name": name, "url": scene["url"], "console": [], "notes": [], "error": None}
    context = browser.new_context(
        viewport={"width": width, "height": height},
        color_scheme=scheme,
        reduced_motion="reduce",
        locale="ja-JP",
        timezone_id="Asia/Tokyo",
        service_workers="block",
        device_scale_factor=1,
    )

    def on_console(message) -> None:
        """ブラウザのコンソールの、誤りと警告を残す。"""
        if message.type in ("error", "warning"):
            result["console"].append(f"{message.type}: {message.text}")

    # この場面で、書き込みの要求に返す答え（決めていない場面は空。前の場面の残りも、ここで捨てる）
    REPLIES[:] = fixtures.admin_replies(site.root, scene.get("replies", []))
    started = time.monotonic()
    try:
        context.route("**/*", site.handle)
        # 場面ごとに差し替える答え（「方法 道すじ」→ 答え。あとから足した道すじが先に効く）
        for key, answer in scene.get("answers", {}).items():
            method, path = key.split(" ", 1)
            context.route(fixtures.ADMIN_ORIGIN + path, answer_with(site, method, answer))
        page = context.new_page()
        if scene.get("init"):
            page.add_init_script(scene["init"])
        page.clock.set_fixed_time(fixtures.NOW)
        page.on("pageerror", lambda error: result["console"].append(f"pageerror: {error}"))
        page.on("console", on_console)
        result["notes"] = visit(page, scene, out / f"{name}.png")
    except Exception as error:  # 1 つの場面の失敗で、ほかを撮るのをやめない
        result["error"] = f"{type(error).__name__}: {error}".splitlines()[0][:400]
    finally:
        context.close()
    # かかった秒数（どの場面が遅いかを、あとから report.json で見られるように）。
    result["seconds"] = round(time.monotonic() - started, 1)
    return result


def chosen_scenes(root: Path, only: str, shard: str) -> list[dict]:
    """撮る場面（--only で絞り、--shard の「何番目/いくつ」で分担する）。"""
    wanted = [part for part in only.split(",") if part] or [""]
    scenes = [scene for scene in fixtures.scenes(root) if any(part in scene["name"] for part in wanted)]
    if not shard:
        return scenes
    index, _, count = shard.partition("/")
    return scenes[int(index) - 1 :: int(count)]


def shoot_all(root: Path, out: Path, only: str, channel: str | None = None, shard: str = "") -> dict:
    """全部の場面を撮って、結果（report.json の中身）を返す。"""
    from playwright.sync_api import sync_playwright

    site = Site(root)
    scenes = chosen_scenes(root, only, shard)
    shots: list[dict] = []
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel=channel) if channel else playwright.chromium.launch()
        for scene in scenes:
            for viewport in fixtures.VIEWPORTS:
                for scheme in fixtures.SCHEMES:
                    shot = shoot(browser, site, scene, viewport, scheme, out)
                    shots.append(shot)
                    print(("NG " if shot["error"] else "ok ") + shot["name"] + f" {shot['error'] or ''}", flush=True)
        browser.close()
    return {"shots": shots, "blocked": sorted(set(site.blocked)), "unmocked": sorted(set(site.unmocked))}


def main(argv: list[str]) -> int:
    """全部の場面を撮り、report.json に結果を残す。"""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, required=True, help="撮る木（リポジトリの直下）")
    parser.add_argument("--out", type=Path, required=True, help="絵と report.json を置く場所")
    parser.add_argument("--only", default="", help="この文字を名前に含む場面だけ撮る（, で区切って複数）")
    parser.add_argument("--channel", default=None, help="その PC に入っているブラウザを使う（msedge・chrome）")
    parser.add_argument("--shard", default="", help="場面を分担して撮る（「1/2」なら、2 つに分けた 1 つ目）")
    args = parser.parse_args(argv)
    if args.shard and not re.fullmatch(r"[1-9]\d*/[1-9]\d*", args.shard):
        parser.error("--shard は「何番目/いくつ」（例: 1/2）")
    args.out.mkdir(parents=True, exist_ok=True)
    report = shoot_all(args.root.resolve(), args.out, args.only, args.channel, args.shard)
    # 分担して撮るときは、記録を分担ごとの名前で置く（同じ置き場に、ほかの分担の記録と並ぶ。比べる道具が全部読む）。
    name = f"report.{args.shard.replace('/', 'of')}.json" if args.shard else "report.json"
    (args.out / name).write_text(json.dumps(report, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    failed = [shot["name"] for shot in report["shots"] if shot["error"]]
    noisy = [shot["name"] for shot in report["shots"] if shot["console"]]
    print(f"shots: {len(report['shots'])} / failed: {len(failed)} / with console messages: {len(noisy)}")
    print(f"blocked: {len(report['blocked'])} / unmocked: {len(report['unmocked'])}")
    for line in report["unmocked"]:
        print(f"unmocked: {line}")
    return 1 if failed or not report["shots"] else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
