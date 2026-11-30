"""管理画面と Web の静的ファイル（CSS・テンプレート・アイコンのスプライト）の決めごとのテスト。

どれも、本番の nginx と Rust の管理画面のイメージに焼き込むファイル（webapp_admin/static・webapp_admin/templates・
webapp/static）を文字のまま読んで確かめる（アプリは動かさない）。

2026-11-30 まで tests/test_admin_api.py（Python の管理画面のテスト）の中にあった。Python の管理画面を消したので、
アプリに頼らないものだけをここへ移した（中身は変えていない。アイコンのパネルの分だけ、読む先を Python のパネルの
宣言から、Rust の管理画面が焼き込む schema.json に変えた）。
"""

import json
import re
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SPRITE = ROOT / "webapp_admin" / "static" / "icons" / "sprite.svg"
# 設定パネルの宣言（Rust の管理画面が焼き込む。以前は Python の webapp_admin/schema/panels/ から作っていた）。
SCHEMA = ROOT / "rust" / "apps" / "admin" / "tests" / "fixtures" / "schema" / "schema.json"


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
    """テンプレートの class が、どこかの CSS で定義されていること。

    Bootstrap を外したあとも `badge-soft` や `ms-2` のような当時のクラスが
    残っていて、見た目だけが無言で崩れていた。名前の付け間違いも同じ形で出る。
    """

    ADMIN = Path(__file__).resolve().parent.parent / "webapp_admin"
    # 見た目を持たない、JS からも引かない純粋な目印（意図して許すもの）
    ALLOWED = {"public", "aero-page", "auth-page"}

    def _class_names(self, text: str) -> set[str]:
        import re

        names: set[str] = set()
        for attr in re.findall(r'class="([^"]*)"', text):
            attr = re.sub(r"\{[%{].*?[%}]\}", " ", attr)  # Jinja の式は数えない
            names.update(attr.split())
        return names

    def test_no_undefined_classes_in_templates(self):
        import re

        css = " ".join(path.read_text(encoding="utf-8") for path in (self.ADMIN / "static" / "css").glob("*.css"))
        js = " ".join(path.read_text(encoding="utf-8") for path in (self.ADMIN / "static" / "js").rglob("*.js"))
        defined = set(re.findall(r"\.([A-Za-z][\w-]*)", css))

        unknown: dict[str, set[str]] = {}
        for path in (self.ADMIN / "templates").glob("*.html"):
            for name in self._class_names(path.read_text(encoding="utf-8")):
                if name in defined or name in self.ALLOWED:
                    continue
                # JS が掴むためだけの目印は CSS に無くてよい
                if f'"{name}"' in js or f"'{name}'" in js or f".{name}" in js:
                    continue
                unknown.setdefault(name, set()).add(path.name)

        self.assertEqual(
            unknown,
            {},
            "CSS にもJSにも無い class がテンプレートに残っています: "
            + ", ".join(f"{name}({'/'.join(sorted(files))})" for name, files in sorted(unknown.items())),
        )

    def test_public_pages_do_not_redefine_shared_classes(self):
        """公開ページ用の CSS が、共通部品の名前を上書きしないこと。

        以前 public.css が base.css の .row（汎用の横並び）をグリッドに
        書き換えていて、公開ページで .row を使うと崩れる状態だった。
        """
        import re

        css_dir = self.ADMIN / "static" / "css"
        shared = set()
        for name in ("base.css", "components.css"):
            for selector in re.findall(
                r"^\s*\.([A-Za-z][\w-]*)\s*[,{]", (css_dir / name).read_text(encoding="utf-8"), re.M
            ):
                shared.add(selector)

        public = (css_dir / "public.css").read_text(encoding="utf-8")
        clashes = sorted(name for name in re.findall(r"^\s*\.([A-Za-z][\w-]*)\s*[,{]", public, re.M) if name in shared)
        self.assertEqual(clashes, [], f"共通クラスを公開ページ CSS が上書きしています: {clashes}")


class TextContrastTests(unittest.TestCase):
    """本文に使う色が、背景に対して読める明るさを保っていること。

    補助テキスト（タイムスタンプ・型名・カテゴリラベル・フッターのリンク）に
    使っていた淡色トークンが、いずれも WCAG AA の 4.5:1 に届いていなかった
    （管理画面 3.04:1 / 公開ページ 3.23:1 / PWA 3.06:1）。薄いほど上品に
    見えるので、目視では気付きにくく、じわじわ薄くなりやすい。

    色は3つの CSS で別々に定義されているので、実際のファイルから読んで測る。
    """

    ROOT = Path(__file__).resolve().parent.parent
    MIN_RATIO = 4.5

    # (説明, CSSファイル, トークン名, 想定する背景色) — 背景は同じ CSS の地の色
    CASES = [
        ("管理画面 淡色（ライト）", "webapp_admin/static/css/tokens.css", "--fg-subtle", "#ffffff", 0),
        ("管理画面 淡色（ダーク）", "webapp_admin/static/css/tokens.css", "--fg-subtle", "#0d1117", 1),
        ("管理画面 中間色（ライト）", "webapp_admin/static/css/tokens.css", "--fg-muted", "#ffffff", 0),
        ("公開ページ 淡色（ライト）", "webapp_admin/static/css/public.css", "--ink-3", "#ffffff", 0),
        ("公開ページ 淡色（ダーク）", "webapp_admin/static/css/public.css", "--ink-3", "#000000", 1),
        ("PWA 淡色（ライト・本文地）", "webapp/static/styles.css", "--ink-soft", "#f7f7f7", 0),
        ("PWA 淡色（ライト・カード）", "webapp/static/styles.css", "--ink-soft", "#ffffff", 0),
        ("PWA 中間色（ライト）", "webapp/static/styles.css", "--ink-muted", "#ffffff", 0),
    ]

    @staticmethod
    def _luminance(colour: str) -> float:
        raw = colour.lstrip("#")
        parts = [int(raw[i : i + 2], 16) / 255 for i in (0, 2, 4)]
        linear = [c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4 for c in parts]
        return 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2]

    @classmethod
    def _contrast(cls, fore: str, back: str) -> float:
        a, b = cls._luminance(fore), cls._luminance(back)
        high, low = max(a, b), min(a, b)
        return (high + 0.05) / (low + 0.05)

    def _token(self, css_path: str, name: str, occurrence: int) -> str:
        """CSS から宣言を読む。occurrence 0 がライト、1 がダークの上書き。"""
        text = (self.ROOT / css_path).read_text(encoding="utf-8")
        found = re.findall(rf"{re.escape(name)}\s*:\s*(#[0-9a-fA-F]{{6}})", text)
        self.assertGreater(len(found), occurrence, f"{css_path} に {name} の宣言が足りません: {found}")
        return found[occurrence]

    def test_text_tokens_meet_wcag_aa(self):
        for label, css_path, name, background, occurrence in self.CASES:
            with self.subTest(label):
                colour = self._token(css_path, name, occurrence)
                ratio = self._contrast(colour, background)
                self.assertGreaterEqual(
                    round(ratio, 2),
                    self.MIN_RATIO,
                    f"{label}: {colour} on {background} は {ratio:.2f}:1 で、"
                    f"本文に必要な {self.MIN_RATIO}:1 に届いていません",
                )


class SpacingScaleTests(unittest.TestCase):
    """余白と字の段階が、尺度として成り立っていること。

    数字を格子へ丸めること自体が目的ではない。「同じ役割なのに値が違う」
    「入れ子の内と外で広さの順が逆」を防ぐのが目的なので、順序を検査する。
    """

    ROOT = Path(__file__).resolve().parent.parent

    def _tokens(self) -> dict[str, int]:
        text = (self.ROOT / "webapp_admin/static/css/tokens.css").read_text(encoding="utf-8")
        found = {}
        for name, value in re.findall(r"(--(?:gap|text)-[a-z0-9]+)\s*:\s*(\d+)px", text):
            found.setdefault(name, int(value))
        return found

    def test_the_outer_gap_is_wider_than_the_inner_one(self):
        """節どうしは、節の中の項目どうしより広く離す。

        同じ 14px にしていたころは、「項目が並んでいる」のか「別の節が
        始まった」のかが間隔から読み取れなかった。
        """
        gaps = self._tokens()
        for name in ("--gap-icon", "--gap-inline", "--gap-stack", "--gap-section"):
            self.assertIn(name, gaps, f"{name} が tokens.css に無い")
        self.assertLess(gaps["--gap-icon"], gaps["--gap-stack"])
        self.assertLess(gaps["--gap-stack"], gaps["--gap-section"])

    def test_the_icon_gap_is_written_in_one_place(self):
        """アイコンと文字の間が、また複数の値に分かれていないこと。

        以前は .btn 6px / .chip 5px / .menu-item 8px と三通りあった。
        """
        css_dir = self.ROOT / "webapp_admin/static/css"
        offenders = []
        for name in ("components", "desktop"):
            text = (css_dir / f"{name}.css").read_text(encoding="utf-8")
            text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
            for block in re.finditer(r"([^{}]+)\{([^{}]*)\}", text):
                selector = " ".join(block.group(1).split())
                if not any(key in selector for key in (".btn", ".chip", ".menu-item")):
                    continue
                for value in re.findall(r"gap\s*:\s*(\d+)px", block.group(2)):
                    offenders.append(f"{name}.css: {selector[:40]} → gap {value}px")
        self.assertEqual(
            offenders,
            [],
            "アイコンと文字の間に生の値が残っています（--gap-icon を使う）:" + chr(10) + chr(10).join(offenders),
        )

    def test_font_sizes_are_whole_pixels(self):
        """0.5px 刻みを使わない（端末で丸め方が違い、行の高さが揃わない）。"""
        css_dir = self.ROOT / "webapp_admin/static/css"
        offenders = []
        for path in css_dir.glob("*.css"):
            if path.name == "public.css":  # 読み物ページは別の尺度
                continue
            for value in re.findall(r"font-size:\s*([0-9]+\.[0-9]+)px", path.read_text(encoding="utf-8")):
                offenders.append(f"{path.name}: {value}px")
        self.assertEqual(offenders, [], f"小数の字の大きさ: {offenders}")


class ElevationAndMotionTests(unittest.TestCase):
    """影と動きが、その場しのぎの値ではなく段階になっていること。"""

    ROOT = Path(__file__).resolve().parent.parent
    CSS = ROOT / "webapp_admin/static/css"

    # 相互作用ではない長さ。ここだけは生の値でよい。
    #   spin        … 読み込み中の回転（無限ループ）
    #   aurora      … 壁紙のオーロラ（無限ループ）
    #   taskbar-rise / fade-up … 起動時に一度だけ流れる演出
    ALLOWED_RAW = ("spin", "aurora-drift", "taskbar-rise", "fade-up")

    def test_the_elevation_scale_exists_in_both_themes(self):
        """暗い地では影が見えにくいので、テーマごとに濃さを持つこと。

        白を固定値で書いてダークで破綻させた前例があるので、影も同じ轍を
        踏まないよう両方に定義を要求する。
        """
        text = (self.CSS / "tokens.css").read_text(encoding="utf-8")
        for name in ("--shadow-1", "--shadow-2"):
            found = re.findall(re.escape(name) + r"\s*:", text)
            self.assertEqual(len(found), 2, f"{name} はライトとダークの両方に要る（いま {len(found)} 箇所）")
        for name in ("--glow-soft", "--glow-strong", "--dur-0", "--dur-1", "--dur-2", "--dur-3"):
            self.assertIn(name, text, f"{name} が tokens.css に無い")

    def test_interaction_timings_go_through_the_tokens(self):
        """相互作用の長さを生の秒数で書かない。

        以前は .12s / .15s / .18s / .3s / .05s が各ファイルに散っており、
        motion.css だけがトークンを使っていた。同じ要素の長さが2箇所で
        別々に決まっている状態だった。
        """
        offenders = []
        for path in sorted(self.CSS.glob("*.css")):
            if path.name == "public.css":  # 読み物ページは別体系
                continue
            text = path.read_text(encoding="utf-8")
            for line_no, line in enumerate(text.split(chr(10)), 1):
                if not re.search(r"(transition|animation)\s*:", line):
                    continue
                if any(key in line for key in self.ALLOWED_RAW):
                    continue
                for raw in re.findall(r"(?<![\w.-])(\.?\d+(?:\.\d+)?m?s)(?![\w.-])", line):
                    offenders.append(f"{path.name}:{line_no} {raw}")
        self.assertEqual(
            offenders, [], "生の時間が残っています（var(--dur-*) を使う）:" + chr(10) + chr(10).join(offenders)
        )

    def test_the_glow_has_only_two_strengths(self):
        """光りの強さが半端に散っていないこと。

        もとは 0 0 10px / 14px / 16px / 20px / 22px と5通りあった。
        置いてあるだけは soft、指を乗せたら strong の2段にする。
        """
        offenders = []
        for name in ("desktop", "page", "components"):
            text = (self.CSS / f"{name}.css").read_text(encoding="utf-8")
            text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
            # アクセント色（水色）の光りだけを見る。Discord のブランド色
            # rgb(88,101,242) のように、色そのものに意味がある光りは別。
            # 「0 0 0 3px」はフォーカスリング（広がり付き）で、光りではない。
            # 直前が "0 0 " のものは除く。
            pattern = r"(?:^|[:,])\s*0 0 \d+px rgba\(\s*" r"(\d+),\s*(\d+),\s*(\d+)"
            for match in re.findall(pattern, text):
                r, g, b = (int(v) for v in match)
                if b > 230 and g > 160 and r < 160:
                    offenders.append(f"{name}.css: rgb({r},{g},{b})")
        self.assertEqual(
            offenders,
            [],
            "アクセントの光りに生の値が残っています" "（--glow-soft / --glow-strong を使う）: " + str(offenders),
        )


if __name__ == "__main__":
    unittest.main()
