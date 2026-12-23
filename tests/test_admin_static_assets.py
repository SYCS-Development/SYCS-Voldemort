"""管理画面の静的ファイル（CSS・テンプレート・JS・アイコンのスプライト）と、画面の CSS を作る道具の決めごとのテスト。

どれも、本番の nginx と Rust の管理画面のイメージに焼き込むファイル（webapp_admin/static・webapp_admin/templates）と、
CSS を作る道具（tools/tailwind/）を文字のまま読んで確かめる（アプリも Tailwind も動かさない）。

2026-11-30 まで tests/test_admin_api.py（Python の管理画面のテスト）の中にあった。Python の管理画面を消したので、
アプリに頼らないものだけをここへ移した。

2026-12-01 に画面を Tailwind CSS と daisyUI で作り直した（決まりは docs/DESIGN_SYSTEM.ja.md）。自前の CSS 8 本
（tokens・base・components・desktop・motion・page・public・sql）の中を確かめていたテスト（余白と字の尺度・影と動きの
段階・公開ページの CSS が共通の class を上書きしないこと）は、その CSS と一緒に消した。代わりに、画面が読む CSS が
Tailwind の作った css/app.css の 1 本だけであること・インラインのスタイルが無いこと・class を拾う先・道具の版・
テーマの 2 つが揃っていて文字が読めること・対応していないブラウザへの案内（browser-check.js）を確かめる。
テンプレートの class が CSS にあること・文字の色の明るさは、以前と同じ考え方のまま、読む先を app.css とテーマに替えた。
"""

import hashlib
import json
import re
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ADMIN = ROOT / "webapp_admin"
TEMPLATES = ADMIN / "templates"
ADMIN_CSS = ADMIN / "static" / "css"
ADMIN_JS = ADMIN / "static" / "js"
TAILWIND = ROOT / "tools" / "tailwind"
SPRITE = ADMIN / "static" / "icons" / "sprite.svg"
# 設定パネルの宣言（Rust の管理画面が焼き込む。以前は Python の webapp_admin/schema/panels/ から作っていた）。
SCHEMA = ROOT / "rust" / "apps" / "admin" / "tests" / "fixtures" / "schema" / "schema.json"
# Tailwind が作った CSS の頭（ライセンスの注釈。tools/tailwind/build.py が --minify で作る）。
TAILWIND_BANNER = "/*! tailwindcss"
# <head> を持たない（ほかのテンプレートが取り込む）テンプレート。
PARTIALS = {"_site_footer.html"}
BROWSER_CHECK = "browser-check.js"
# JS の注釈と文字列。左から順に読むので、文字列の中の // や、注釈の中の引用符で読み違えない。
JS_COMMENTS_AND_STRINGS = re.compile(r"/\*.*?\*/|//[^\n]*|\"(?:\\.|[^\"\\\n])*\"|'(?:\\.|[^'\\\n])*'", re.S)
# テンプレートの注釈（Jinja の {# #} と HTML の <!-- -->）。
TEMPLATE_COMMENTS = re.compile(r"\{#.*?#\}|<!--.*?-->", re.S)


def _templates() -> dict[str, str]:
    """テンプレートの名前 → 中身。"""
    return {path.name: path.read_text(encoding="utf-8") for path in sorted(TEMPLATES.glob("*.html"))}


def _scripts() -> dict[str, str]:
    """管理画面の JS（static/js/ の下の全部）の、static/js/ からの道すじ → 中身。"""
    return {
        path.relative_to(ADMIN_JS).as_posix(): path.read_text(encoding="utf-8")
        for path in sorted(ADMIN_JS.rglob("*.js"))
    }


def _head(text: str) -> str:
    """<head> の中身（無ければ空）。"""
    found = re.search(r"<head>(.*?)</head>", text, re.S)
    return found.group(1) if found else ""


def _theme_variables() -> dict[str, list[tuple[str, str]]]:
    """tools/tailwind/theme.css の daisyUI のテーマ（名前 → 書いた順の (変数の名前, 値)）。"""
    text = (TAILWIND / "theme.css").read_text(encoding="utf-8")
    themes: dict[str, list[tuple[str, str]]] = {}
    for block in re.findall(r'@plugin "\./vendor/daisyui-theme\.js" \{(.*?)\n\}', text, re.S):
        name = re.search(r'^\s*name: "([^"]+)";', block, re.M)
        assert name is not None, block[:80]
        themes[name.group(1)] = re.findall(r"^\s*(--[\w-]+)\s*:\s*([^;]+);", block, re.M)
    return themes


def _icons(value: object) -> list[str]:
    """宣言の中の "icon" の値を、入れ子の深さを問わず全部集める。"""
    if isinstance(value, dict):
        found = []
        for key, item in value.items():
            if key == "icon" and isinstance(item, str):
                found.append(item)
            else:
                found.extend(_icons(item))
        return found
    if isinstance(value, list):
        return [icon for item in value for icon in _icons(item)]
    return []


class IconTests(unittest.TestCase):
    """参照しているアイコンがスプライトに入っていること。

    抜けていても例外は出ず、アイコンが無言で消えるだけなので機械的に確かめる。
    """

    def setUp(self):
        sprite = SPRITE.read_text(encoding="utf-8")
        self.available = set(re.findall(r'<symbol[^>]*id="([^"]+)"', sprite))

    def test_panel_icons_exist(self):
        icons = _icons(json.loads(SCHEMA.read_text(encoding="utf-8")))
        self.assertTrue(icons)
        missing = sorted({icon for icon in icons if icon.removeprefix("bi-") not in self.available})
        self.assertEqual(missing, [], f"スプライトに無いパネルのアイコン: {missing}")

    def test_referenced_icons_exist(self):
        sys.path.insert(0, str(ROOT / "tools"))
        from build_icon_sprite import used_icon_names

        missing = sorted(set(used_icon_names()) - self.available)
        self.assertEqual(
            missing,
            [],
            f"参照しているのにスプライトに無いアイコン: {missing}"
            " — python tools/build_icon_sprite.py を実行してください。",
        )


class StylesheetTests(unittest.TestCase):
    """画面が読む CSS は、Tailwind が作った css/app.css の 1 本だけであること。"""

    def test_the_only_css_is_the_tailwind_build(self):
        """static/css/ にあるのは app.css だけで、Tailwind が作ったもの（先頭がライセンスの注釈）であること。

        自前の CSS は消した。残っていると nginx がそれも配り、読み込みの直し漏れに気づけない。app.css は
        tools/tailwind/build.py で作る（手で書かない。CI の Format が作り直す）。
        """
        self.assertEqual(sorted(path.name for path in ADMIN_CSS.iterdir()), ["app.css"])
        text = (ADMIN_CSS / "app.css").read_text(encoding="utf-8")
        self.assertTrue(text.startswith(TAILWIND_BANNER), f"app.css の頭が {text[:40]!r}")

    def test_pages_load_only_app_css(self):
        """<head> のあるテンプレートは、スタイルシートを css/app.css の 1 本だけ読み込むこと。"""
        for name, text in _templates().items():
            with self.subTest(name):
                links = re.findall(r"<link\b[^>]*\brel=\"stylesheet\"[^>]*>", TEMPLATE_COMMENTS.sub("", text))
                if name in PARTIALS:
                    self.assertEqual(links, [])
                    continue
                self.assertEqual(len(links), 1, links)
                self.assertIn("admin_asset_url('css/app.css')", links[0])

    def test_nothing_else_points_at_a_css_file(self):
        """テンプレートと JS が指す .css は css/app.css だけであること（消した CSS を、JS があとから読み込まない）。

        注釈の中は数えない（JS の文字列の中は数える。読み込む道すじは文字列で書くので）。
        """
        found = {}
        sources = {f"templates/{name}": TEMPLATE_COMMENTS.sub("", text) for name, text in _templates().items()}
        for name, text in _scripts().items():
            sources[f"static/js/{name}"] = re.sub(r"/\*.*?\*/|(?<![:\"'])//[^\n]*", "", text, flags=re.S)
        for name, text in sources.items():
            others = sorted(set(re.findall(r"[\w./-]*\.css\b", text)) - {"css/app.css", "/static/css/app.css"})
            if others:
                found[name] = others
        self.assertEqual(found, {}, "css/app.css のほかの CSS を指している")


class InlineStyleTests(unittest.TestCase):
    """テンプレートと JS に、インラインのスタイル（<style> の要素と style 属性）が無いこと。

    管理画面は CSP（style-src 'self'）でインラインのスタイルを止めているので、書いても効かない。見た目は class だけで
    付ける（docs/DESIGN_SYSTEM.ja.md の 1.）。JS から要素の style に値を入れるもの（element.style.setProperty()・
    el.style.left = …）は属性ではないので CSP に止められず、実行時にしか決まらない値のために許している。
    ここでは数えない。
    """

    STYLE_ELEMENT = re.compile(r"<style\b", re.I)
    # 属性としての style="…"（JS の文字列の中の HTML も）と、setAttribute("style", …)。
    STYLE_ATTRIBUTE = re.compile(r"(?<![\w.$-])style\s*=\s*\\?[\"'`]|setAttribute\(\s*[\"'`]style[\"'`]", re.I)

    def test_no_inline_styles(self):
        sources = {f"templates/{name}": text for name, text in _templates().items()}
        sources.update({f"static/js/{name}": text for name, text in _scripts().items()})
        found = {}
        for name, text in sources.items():
            hits = self.STYLE_ELEMENT.findall(text) + self.STYLE_ATTRIBUTE.findall(text)
            if hits:
                found[name] = hits
        self.assertEqual(found, {}, "インラインのスタイルがある（class で書く）")


class TailwindToolTests(unittest.TestCase):
    """CSS を作る道具（tools/tailwind/）と、管理画面の class を拾う先が、決めたとおりであること。"""

    def test_admin_css_picks_classes_from_every_page(self):
        """webapp_admin/tailwind.css が、テンプレート・JS・配信の案内のページから class を拾うこと。

        Tailwind は自動で探さない（source(none)）。ここに無いファイルに書いた class は CSS に入らず、
        見た目が無言で消える。
        """
        text = (ADMIN / "tailwind.css").read_text(encoding="utf-8")
        self.assertIn('@import "tailwindcss" source(none);', text)
        self.assertIn('@import "../tools/tailwind/theme.css";', text)
        sources = set(re.findall(r'^@source "([^"]+)";', text, re.M))
        self.assertLessEqual({"./templates", "./static/js", "../rust/apps/cdn/src/page.rs"}, sources)
        for source in sorted(sources):
            with self.subTest(source):
                self.assertTrue((ADMIN / source).exists(), f"{source} が無い")

    def test_vendor_files_match_the_pin(self):
        """daisyUI の 2 ファイル（tools/tailwind/vendor/）の sha256 が、tools/tailwind/pin.json と同じであること。

        build.py も作る前に確かめるが、CSS を作らない検査（このテスト）でも、置き換え忘れと書き換えに気づけるように。
        """
        files = json.loads((TAILWIND / "pin.json").read_text(encoding="utf-8"))["daisyui"]["files"]
        self.assertEqual(sorted(files), sorted(path.name for path in (TAILWIND / "vendor").iterdir()))
        for name, digest in files.items():
            with self.subTest(name):
                self.assertEqual(hashlib.sha256((TAILWIND / "vendor" / name).read_bytes()).hexdigest(), digest)

    def test_both_themes_define_the_same_variables(self):
        """sycs-light と sycs-dark が、同じ名前の変数を同じ数だけ持つこと。

        片方にだけ足すと、もう片方の配色でその色が daisyUI の既定に落ちる（ライトの色がダークに混ざる）。
        """
        themes = _theme_variables()
        self.assertEqual(sorted(themes), ["sycs-dark", "sycs-light"])
        names = {theme: [name for name, _ in variables] for theme, variables in themes.items()}
        for theme, listed in names.items():
            with self.subTest(theme):
                self.assertTrue(listed)
                self.assertEqual(len(listed), len(set(listed)), f"{theme} に同じ変数が 2 回ある")
        self.assertEqual(sorted(names["sycs-light"]), sorted(names["sycs-dark"]))


class ThemeContrastTests(unittest.TestCase):
    """文字の色が、地の色に対して読める明るさ（WCAG AA の 4.5:1）を保っていること。

    以前、補助の文字に使っていた淡い色が 4.5:1 に届いていなかった（管理画面 3.04:1 / 公開ページ 3.23:1 /
    PWA 3.06:1）。薄いほど上品に見えるので、目視では気づきにくく、じわじわ薄くなりやすい。いまの色はテーマ
    （tools/tailwind/theme.css）にしか無いので、そこから読んで測る。補足の文字は text-base-content/70
    （docs/DESIGN_SYSTEM.ja.md の 3.）なので、その濃さでも測る。
    """

    MIN_RATIO = 4.5
    SURFACES = ("base-100", "base-200", "base-300")
    # 色の面と、その上の文字（-content）。
    ROLES = ("primary", "secondary", "accent", "neutral", "info", "success", "warning", "error")
    # 地の上に、文字の色として置くもの（リンク・値上がりと値下がり・知らせの文字）。
    TEXT_COLOURS = ("primary", "info", "success", "warning", "error")
    # 補足の文字の濃さ（text-base-content/70）。
    MUTED = 0.7

    @staticmethod
    def _channels(colour: str) -> list[int]:
        raw = colour.strip().lstrip("#")
        if not re.fullmatch(r"[0-9a-fA-F]{6}", raw):
            raise AssertionError(f"#rrggbb でない色: {colour!r}")
        return [int(raw[i : i + 2], 16) for i in (0, 2, 4)]

    @classmethod
    def _luminance(cls, colour: str) -> float:
        parts = [value / 255 for value in cls._channels(colour)]
        linear = [c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4 for c in parts]
        return 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2]

    @classmethod
    def _contrast(cls, fore: str, back: str) -> float:
        a, b = cls._luminance(fore), cls._luminance(back)
        high, low = max(a, b), min(a, b)
        return (high + 0.05) / (low + 0.05)

    @classmethod
    def _blend(cls, fore: str, back: str, alpha: float) -> str:
        """半透明の文字を地に重ねた色（ブラウザと同じく、sRGB の値のまま混ぜる）。"""
        mixed = [round(alpha * f + (1 - alpha) * b) for f, b in zip(cls._channels(fore), cls._channels(back))]
        return "#" + "".join(f"{value:02x}" for value in mixed)

    @classmethod
    def _pairs(cls, colours: dict[str, str]):
        """(説明, 文字の色, 地の色) を並べる。"""
        text = colours["base-content"]
        for surface in cls.SURFACES:
            back = colours[surface]
            yield f"base-content on {surface}", text, back
            yield f"base-content/70 on {surface}", cls._blend(text, back, cls.MUTED), back
        for role in cls.ROLES:
            yield f"{role}-content on {role}", colours[f"{role}-content"], colours[role]
        for role in cls.TEXT_COLOURS:
            for surface in ("base-100", "base-200"):
                yield f"{role} on {surface}", colours[role], colours[surface]

    def test_text_colours_meet_wcag_aa(self):
        for theme, variables in _theme_variables().items():
            colours = {name.removeprefix("--color-"): value for name, value in variables if name.startswith("--color-")}
            for label, fore, back in self._pairs(colours):
                with self.subTest(f"{theme}: {label}"):
                    ratio = self._contrast(fore, back)
                    self.assertGreaterEqual(
                        round(ratio, 2),
                        self.MIN_RATIO,
                        f"{fore} on {back} は {ratio:.2f}:1 で、本文に必要な {self.MIN_RATIO}:1 に届いていません",
                    )


class TemplateClassTests(unittest.TestCase):
    """テンプレートに書いた class が、Tailwind の作った CSS（css/app.css）にあること。

    Tailwind は、知らない名前（書き間違い・消した既定の色の red-500 など）を黙って飛ばす。見た目だけが無言で崩れる
    ので、機械的に確かめる（Bootstrap を外したあとに、当時の class が残って崩れていたことがある）。JS が掴むためだけの
    目印は、CSS に無くてよい（JS の中に名前があれば許す）。Jinja の式の中の名前は数えない。
    """

    # 見た目を持たず、JS からも引かない、純粋な目印（意図して許すもの）。足すときは、なぜ要るかを書く。
    ALLOWED: set[str] = set()
    # CSS のセレクタの中の class の名前。\: や \/ の逃がしと、\32  のような 16 進の逃がしも読む。
    SELECTOR = re.compile(r"\.((?:\\[0-9a-fA-F]{1,6}[ \t\n]?|\\[^\n0-9a-fA-F]|[\w-])+)")
    ESCAPE = re.compile(r"\\([0-9a-fA-F]{1,6})[ \t\n]?|\\(.)")

    @classmethod
    def _defined(cls) -> set[str]:
        """app.css のセレクタに出てくる class の名前（逃がしを戻したもの）。"""
        css = (ADMIN_CSS / "app.css").read_text(encoding="utf-8")

        def unescape(match: re.Match) -> str:
            return chr(int(match.group(1), 16)) if match.group(1) else match.group(2)

        return {cls.ESCAPE.sub(unescape, name) for name in cls.SELECTOR.findall(css)}

    @staticmethod
    def _class_names(text: str) -> set[str]:
        names: set[str] = set()
        for value in re.findall(r'\sclass="([^"]*)"', TEMPLATE_COMMENTS.sub("", text)):
            names.update(re.sub(r"\{[%{].*?[%}]\}", " ", value).split())
        return names

    def test_every_template_class_is_in_the_css(self):
        defined = self._defined() | self.ALLOWED
        js = " ".join(_scripts().values())
        unknown: dict[str, set[str]] = {}
        for page, text in _templates().items():
            for name in sorted(self._class_names(text) - defined):
                # JS が掴むためだけの目印は CSS に無くてよい
                if f'"{name}"' in js or f"'{name}'" in js or f".{name}" in js:
                    continue
                unknown.setdefault(name, set()).add(page)
        self.assertEqual(
            unknown,
            {},
            "CSS にも JS にも無い class がテンプレートにあります（書き間違いか、Tailwind に無い名前）: "
            + ", ".join(f"{name}({'/'.join(sorted(pages))})" for name, pages in sorted(unknown.items())),
        )


class BrowserCheckTests(unittest.TestCase):
    """対応していないブラウザに「使用できません」を出すスクリプト（browser-check.js）を、全部のページが読むこと。

    画面の CSS（Tailwind CSS v4 と daisyUI 5）は新しい CSS の機能を前提にしていて、古いブラウザでは何の画面か
    分からない形で出る。代わりに案内だけを出す。古いブラウザで動くことが目的なので、読み込み方と書き方に決まりがある
    （中身の説明は、そのファイルの頭）。
    """

    ADMIN_FILE = ADMIN_JS / BROWSER_CHECK
    WEB_FILE = ROOT / "webapp" / "static" / BROWSER_CHECK
    # モジュールと、遅らせる読み込み。古いブラウザはモジュールを読まない（読まなければ案内も出ない）。
    DEFERRED = re.compile(r"\btype=\\?\"module\\?\"|\bdefer\b|\basync\b")

    @staticmethod
    def _loading_tags(text: str, src: str) -> list[str]:
        """src がその道すじ（?v= の版は問わない）の <script> の開きタグ。Rust の文字列の中の \\" も読む。"""
        pattern = r"<script\b[^>]*\bsrc=\\?\"" + re.escape(src) + r"(?:\?[^\"\\]*)?\\?\"[^>]*>"
        return re.findall(pattern, text)

    def test_every_admin_page_loads_it(self):
        """<head> のあるテンプレート 9 本のどれも、<head> の中で 1 回だけ、モジュールでも遅らせもせずに読み込むこと。

        読み込む行には data-ui-extra を付ける（Rust のテストは、Python のころの基準と比べる前に、その印の行を除く。
        rust/apps/admin/tests/support/mod.rs の without_styling）。
        """
        pages = {name: text for name, text in _templates().items() if name not in PARTIALS}
        self.assertEqual(len(pages), 9, sorted(pages))
        for name, text in pages.items():
            with self.subTest(name):
                lines = [line for line in text.splitlines() if BROWSER_CHECK in line]
                self.assertEqual(len(lines), 1, lines)
                self.assertIn("data-ui-extra", lines[0])
                tags = self._loading_tags(_head(text), "{{ admin_asset_url('js/browser-check.js') }}")
                self.assertEqual(len(tags), 1, f"<head> の中で読み込んでいない: {lines}")
                self.assertNotRegex(tags[0], self.DEFERRED)
        for name in PARTIALS:
            self.assertNotIn(BROWSER_CHECK, (TEMPLATES / name).read_text(encoding="utf-8"))

    def test_the_two_copies_are_the_same(self):
        """貴金属サイトと管理画面に置いた 2 つ（ホストが別なので 1 つを共有できない）の中身が同じであること。"""
        self.assertEqual(self.ADMIN_FILE.read_bytes(), self.WEB_FILE.read_bytes())

    def test_it_is_written_in_old_javascript(self):
        """古い書き方（ES5）だけで書いてあること（注釈と文字列の中は数えない）。

        アロー関数・const・let・テンプレート文字列は、対応していないブラウザでは構文の誤りになり、ファイルごと
        動かない（案内が出ない）。
        """
        code = JS_COMMENTS_AND_STRINGS.sub(" ", self.ADMIN_FILE.read_text(encoding="utf-8"))
        for pattern in (r"=>", r"\bconst\b", r"\blet\b", r"`"):
            with self.subTest(pattern):
                self.assertNotRegex(code, pattern)

    def test_the_other_pages_load_it_too(self):
        """貴金属サイトの画面・無い URL の案内（nginx）・配信の案内のページ（Rust）も、同じスクリプトを読むこと。"""
        # 配信のページは /dlaudio/ の下から読む（配信のリンクを外へ出しているホストには、/dlaudio/ の下しか通して
        # いないことがある。nginx が、管理画面の /static/js/browser-check.js と同じファイルを返す。つなぎは
        # tests/test_cdn_page_assets.py が見る）。page.rs は、下のテストにも同じ文字があるので、ページの定数
        # （PAGE_CARD）の中だけを見る。
        page_rs = (ROOT / "rust" / "apps" / "cdn" / "src" / "page.rs").read_text(encoding="utf-8")
        card = page_rs[page_rs.index("const PAGE_CARD") : page_rs.index("const PAGE_MESSAGE")]
        index = (ROOT / "webapp" / "static" / "index.html").read_text(encoding="utf-8")
        not_found = (ROOT / "docker" / "nginx" / "web-not-found.html").read_text(encoding="utf-8")
        pages = (
            ("index.html", index, "static/browser-check.js"),
            ("web-not-found.html", not_found, "/static/browser-check.js"),
            ("page.rs", card, "/dlaudio/static/browser-check.js"),
        )
        for name, text, src in pages:
            with self.subTest(name):
                tags = self._loading_tags(text, src)
                self.assertEqual(len(tags), 1, f"{src} を読み込む <script> が 1 つでない: {tags}")
                self.assertNotRegex(tags[0], self.DEFERRED)


class AccessHintTests(unittest.TestCase):
    """開発者パネルと SQL エディタは Cloudflare Access の後ろ。ログインが切れたら、ログインし直す道を案内する。"""

    def test_the_guarded_paths_are_the_panels_api(self):
        """api.js が Access の後ろと見なす道は、開発者パネルと SQL エディタが叩く道そのもの（片方だけ変えない）。"""
        api = (ADMIN_JS / "lib" / "api.js").read_text(encoding="utf-8")
        found = re.search(r"export const ACCESS_PATHS = \[(.*?)\];", api)
        assert found is not None
        guarded = set(re.findall(r'"([^"]+)"', found.group(1)))
        bases = set()
        for name in ("dev.js", "sql.js"):
            base = re.search(r'^const BASE = "([^"]+)";$', (ADMIN_JS / "apps" / name).read_text(encoding="utf-8"), re.M)
            assert base is not None, name
            bases.add(base.group(1))
        self.assertEqual(guarded, bases)
        self.assertIn('export const ACCESS_LOGIN_PATH = "/admin/dev";', api)
        # 確かめる道は、Discord に尋ねない専用の道（overview だと、窓が続けて読む 2 回目を Discord が 429 で断る）。
        self.assertIn('const ACCESS_PROBE = "/admin/api/dev/access";', api)
        dev = (ROOT / "rust" / "apps" / "admin" / "src" / "dev" / "mod.rs").read_text(encoding="utf-8")
        self.assertIn('Route::new("/admin/api/dev/access", &get, with_site(site, access)),', dev)
        # 転送を追わずに読み直して、別オリジンへの転送（Access）かを見分ける。
        self.assertIn('redirect: "manual"', api)
        self.assertIn('probe.type === "opaqueredirect"', api)

    def test_the_guarded_windows_go_through_access(self):
        """開発者パネルと SQL エディタの窓は、開く前に Access を確かめ、通れなければ /admin/dev へ移る。"""
        api = (ADMIN_JS / "lib" / "api.js").read_text(encoding="utf-8")
        found = re.search(r"export const ACCESS_APPS = \[(.*?)\];", api)
        assert found is not None
        guarded = set(re.findall(r'"([^"]+)"', found.group(1)))
        # 開発者だけのパネル（schema の dev_only）が、Access の後ろの窓そのもの。
        schema_path = ROOT / "rust" / "apps" / "admin" / "tests" / "fixtures" / "schema" / "schema.json"
        schema = json.loads(schema_path.read_text(encoding="utf-8"))
        self.assertEqual(guarded, {panel["id"] for panel in schema["panels"] if panel.get("dev_only")})
        self.assertIn("window.location.assign(ACCESS_LOGIN_PATH);", api)
        desktop = (ADMIN_JS / "wm" / "desktop.js").read_text(encoding="utf-8")
        self.assertIn("if (ACCESS_APPS.includes(appId) && !(await accessPassed())) {", desktop)
        self.assertIn("goThroughAccess(appId);", desktop)
        # 前回の並びを戻すときは、ログインへ移らない。
        self.assertIn("await this.open(rect.appId, rect, { restoring: true });", desktop)
        # 戻ってきてもまだ通れないなら、ログインへ移り直さない（回り続けない）。
        self.assertIn("if (this.afterAccess) {", desktop)
        main = (ADMIN_JS / "main.js").read_text(encoding="utf-8")
        self.assertIn('const returned = target === "dev" ? api.takeAccessReturn() : null;', main)
        # /admin/dev は Access を通ったあと、管理画面の #dev へ戻す（main.js が戻ってきたと見分ける印）。
        routes = (ROOT / "rust" / "apps" / "admin" / "src" / "routes.rs").read_text(encoding="utf-8")
        self.assertIn('("/admin/dev", "dev"),', routes)
        self.assertIn('Reply::redirect(303, &format!("/admin/overview#{panel}"))', routes)

    def test_the_doc_names_the_paths(self):
        """手順書が、Access の後ろの道と、ログインし直す道を挙げている。"""
        doc = (ROOT / "docs" / "ADMIN.ja.md").read_text(encoding="utf-8")
        for path in ("/admin/dev", "/admin/api/dev", "/admin/api/sql"):
            self.assertIn(f"`{path}`", doc)
        self.assertIn("ACCESS_PATHS", doc)


if __name__ == "__main__":
    unittest.main()
