"""文書が、宣言（Rust が焼き込む JSON）と同じことのテスト。

- docs/ADMIN.ja.md の設定の表 … 設定パネルの宣言（rust/apps/admin/tests/fixtures/schema/schema.json）
- docs/COMMANDS.ja.md           … Bot が Discord に登録する定義（rust/apps/bot/src/commands/definitions.json）

どちらの JSON も、Python のアプリを消してから（2026-11-30）は人が手で直す正本になった。それまでは Python の宣言から
作っていて、文書とのずれは Python の側の検査（tools/generate_admin_docs.py --check と tests/test_commands.py）が
落としていた。Python と一緒に消えたその 2 つの検査を、JSON を読む形で戻したもの。

文書と宣言がずれると、読んだ人の理解と実際の挙動がずれる（設定の上限・コマンドの名前）。定義の JSON は Discord が
受け付ける形の決まりも持つので、手で直したときの書き間違い（登録のときに初めて断られる形）も、ここで確かめる。
"""

import importlib.util
import json
import re
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parent.parent
ADMIN_DOC = ROOT / "docs" / "ADMIN.ja.md"
COMMANDS_DOC = ROOT / "docs" / "COMMANDS.ja.md"
SCHEMA = ROOT / "rust" / "apps" / "admin" / "tests" / "fixtures" / "schema" / "schema.json"
DEFINITIONS = ROOT / "rust" / "apps" / "bot" / "src" / "commands" / "definitions.json"

# Discord の決まり（アプリケーションコマンドの名前と説明・選択肢と子の数）。
NAME = re.compile(r"^[a-z0-9_-]{1,32}$")
MAX_DESCRIPTION = 100
MAX_CHILDREN = 25
MAX_CHOICES = 25
# 子がサブコマンド（1）かサブコマンドのグループ（2）。
SUBCOMMAND_TYPES = {1, 2}
# いまのコマンドの数（グループの下の、実際に打てるもの）。足したり消したりしたら、ここも直す。
LEAF_COUNT = 58


def _load(path: Path, name: str) -> ModuleType:
    """ファイルを、パスから module として読み込む（tools/ はパッケージではないので）。"""
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# ======================================================================
# docs/ADMIN.ja.md の設定の表と、設定パネルの宣言
# ======================================================================
UNITS = [("日", 86400), ("時間", 3600), ("分", 60), ("秒", 1)]
# 作った宣言（いまの本物の宣言が通らない分かれ道も、全部 1 回は通る形）。
MADE_UP = {
    "vocabulary": {"duration_units": [list(unit) for unit in UNITS]},
    "panels": [
        {
            "custom": True,
            "fields": [],
            "collections": [],
            "wire": {"title": "監視", "group": "概要", "path": None, "sections": []},
        },
        {
            "custom": False,
            "fields": [{}, {}, {}, {}, {}, {}, {}],
            "collections": [{}, {}, {}],
            "wire": {
                "title": "見本",
                "group": "基本設定",
                "path": "/admin/settings/sample",
                "sections": [
                    {
                        "title": "入力欄",
                        "fields": [
                            {"label": "回数", "widget": "int", "min": 1, "max": 9, "default": 3, "help": "1|2\n3"},
                            {"label": "間隔", "widget": "duration", "min": 60, "max": 2592000, "default": 90},
                            {"label": "下限だけ", "widget": "int", "min": 1, "nullable": True},
                            {"label": "声", "widget": "select", "choice_source": "tts_voices", "free_text": True},
                            {"label": "級", "widget": "select", "choices": [{"label": "甲"}, {"label": "乙"}]},
                            {"label": "本文", "widget": "textarea", "max_len": 200, "nullable": True},
                            {"label": "名|前", "widget": "未知の種類", "choice_source": "未知の供給元"},
                        ],
                        "collections": [],
                    },
                    {
                        "title": "一覧だけの節",
                        "fields": [],
                        "collections": [
                            {
                                "label": "辞書",
                                "max_items": 5,
                                "can_add": True,
                                "can_update": False,
                                "can_remove": True,
                                "help": "読み|替え",
                                "fields": [{"label": "単語", "widget": "text", "max_len": 50}],
                            },
                        ],
                    },
                    {
                        "title": "一覧が 2 つの節",
                        "fields": [],
                        "collections": [
                            {
                                "label": "見るだけ",
                                "can_add": False,
                                "can_update": False,
                                "can_remove": False,
                                "fields": [{"label": "ID", "widget": "snowflake"}],
                            },
                            {
                                "label": "直せる",
                                "can_add": False,
                                "can_update": True,
                                "can_remove": False,
                                "fields": [{"label": "有効", "widget": "bool"}],
                            },
                        ],
                    },
                ],
            },
        },
    ],
}
MADE_UP_BODY = """設定画面は 1 枚。単一項目が 7 個、一覧が 3 個あります。

### 監視

グループ: 概要

スキーマからではなく専用画面で表示します。

### 見本

グループ: 基本設定　/　旧URL: `/admin/settings/sample`（デスクトップの該当ウィンドウへ転送）

**入力欄**

| 項目 | 種類 | 条件 | 説明 |
|---|---|---|---|
| 回数 | 数値 | 1〜9、既定 3 | 1\\|2 3 |
| 間隔 | 期間 | 1分〜30日、既定 90秒 |  |
| 下限だけ | 数値 | 未設定可 |  |
| 声 | 選択 | TTS API から取得した声、取得できないときは直接入力 |  |
| 級 | 選択 | 甲 / 乙 |  |
| 本文 | 本文 | 200 文字まで、未設定可 |  |
| 名\\|前 | 未知の種類 | 未知の供給元 |  |


**辞書**（最大 5 件） — 追加・削除　読み\\|替え

| 入力 | 種類 | 条件 |
|---|---|---|
| 単語 | テキスト | 50 文字まで |

**一覧が 2 つの節**

**見るだけ** — 閲覧のみ

| 入力 | 種類 | 条件 |
|---|---|---|
| ID | Discord ID | — |

**直せる** — 編集

| 入力 | 種類 | 条件 |
|---|---|---|
| 有効 | オン/オフ | — |

"""


class AdminSettingsDocTests(unittest.TestCase):
    """docs/ADMIN.ja.md の設定の表が、設定パネルの宣言から作ったものと同じこと。"""

    @classmethod
    def setUpClass(cls) -> None:
        """表を作る道具と、宣言を読み込む。"""
        cls.generator = _load(ROOT / "tools" / "generate_admin_docs.py", "generate_admin_docs")
        cls.schema = json.loads(SCHEMA.read_text(encoding="utf-8"))

    def test_the_settings_section_matches_the_declaration(self):
        """文書の設定の節が、いまの宣言から作り直しても 1 文字も変わらないこと。

        変わるなら、宣言（schema.json）を直したのに文書が古い（か、文書の表を手で書き換えた）。CI の Format が
        作り直した文書をブランチに積むので、それを取り込めば直る。
        """
        current = ADMIN_DOC.read_text(encoding="utf-8")
        updated = self.generator.updated_document(current)
        self.assertIsNotNone(updated, "docs/ADMIN.ja.md に、設定の節の印（BEGIN / END generated: settings）が無い")
        self.assertEqual(
            updated,
            current,
            "docs/ADMIN.ja.md の設定の表が、宣言（schema.json）と合っていない。"
            "CI の Format が作り直したものを取り込むこと（手元では回さない）",
        )

    def test_the_section_is_not_empty(self):
        """文書の節に、宣言のパネルが全部（題の見出しとして）載っていること。

        道具が空の節を作っても、文書と「同じ」になってしまわないように、中身があることを直に見る。
        """
        current = ADMIN_DOC.read_text(encoding="utf-8")
        section = current.partition(self.generator.BEGIN)[2].partition(self.generator.END)[0]
        titles = [panel["wire"]["title"] for panel in self.schema["panels"]]
        self.assertGreaterEqual(len(titles), 10)
        for title in titles:
            self.assertIn(f"\n### {title}\n", section)
        self.assertIn("| 項目 | 種類 | 条件 | 説明 |", section)

    def test_every_widget_and_source_has_a_name(self):
        """宣言が使える入力欄の種類と選択肢の供給元に、文書での呼び方が全部あること。

        無いと、表にそのままの名前（voice_channel など）が出る。種類を足したときに、ここで気づく。
        """
        vocabulary = self.schema["vocabulary"]
        self.assertEqual(sorted(vocabulary["widgets"]), sorted(self.generator.WIDGET_LABELS))
        self.assertEqual(sorted(vocabulary["choice_sources"]), sorted(self.generator.SOURCE_LABELS))

    def test_durations_are_written_in_the_largest_unit_that_divides(self):
        """期間は、割り切れる一番大きい単位で書くこと（割り切れなければ秒のまま）。

        秒のまま「60〜2592000」と載せても、何日なのか読み取れない。単位は宣言の vocabulary のもの。
        """
        units = [(label, factor) for label, factor in self.schema["vocabulary"]["duration_units"]]
        self.assertEqual(units, UNITS)
        for seconds, text in ((2592000, "30日"), (86400, "1日"), (7200, "2時間"), (600, "10分"), (90, "90秒")):
            self.assertEqual(self.generator.humanize(seconds, units), text)
        self.assertEqual(self.generator.humanize(0, units), "0秒")
        self.assertEqual(self.generator.humanize(-60, units), "-60秒")

    def test_a_made_up_declaration_is_rendered_as_written(self):
        """作った宣言から、決めたとおりの節ができること。

        いまの本物の宣言が通らない分かれ道（閲覧だけの一覧・件数の上限・直接入力・表を壊す文字・知らない種類）も、
        宣言を直した日に初めて通る。そのときに黙って違う表を作らないように、作りを固定しておく。
        """
        rendered = self.generator.render(MADE_UP)
        # 節は「始まりの印・空行・この節の作り方の注・空行・中身・終わりの印」の順。
        begin, note, body = rendered.split("\n\n", 2)
        self.assertEqual(begin, self.generator.BEGIN)
        self.assertTrue(note.startswith("<!-- ") and note.endswith(" -->"), note)
        self.assertIn("tools/generate_admin_docs.py", note)
        self.assertEqual(body, MADE_UP_BODY + self.generator.END)

    def test_a_document_without_the_marks_is_reported(self):
        """文書に節の印が無ければ、作り直さずに None を返すこと（文書の末尾に黙って足したりしない）。"""
        self.assertIsNone(self.generator.updated_document("# 管理 UI\n", MADE_UP))
        only_begin = f"# 管理 UI\n{self.generator.BEGIN}\n"
        self.assertIsNone(self.generator.updated_document(only_begin, MADE_UP))

    def test_only_the_section_is_replaced(self):
        """作り直すのは印の間だけで、前後の文は 1 文字も変えないこと。"""
        begin, end = self.generator.BEGIN, self.generator.END
        document = f"前の文\n\n{begin}\n古い表\n{end}\n\n後ろの文\n"
        updated = self.generator.updated_document(document, MADE_UP)
        self.assertEqual(updated, f"前の文\n\n{self.generator.render(MADE_UP)}\n\n後ろの文\n")
        self.assertNotIn("古い表", updated)


# ======================================================================
# docs/COMMANDS.ja.md と、Bot が Discord に登録する定義
# ======================================================================
def _children(node: dict) -> tuple[list[dict], list[dict]]:
    """定義の 1 つの、（子のサブコマンドとグループ, 引数）。"""
    options = node.get("options") or []
    subcommands = [option for option in options if option.get("type") in SUBCOMMAND_TYPES]
    arguments = [option for option in options if option.get("type") not in SUBCOMMAND_TYPES]
    return subcommands, arguments


def _walk(definitions: list[dict]) -> list[tuple[str, dict]]:
    """定義を根から全部たどる（「quake channel」のような、空白でつないだ名前と、その定義）。"""
    found: list[tuple[str, dict]] = []

    def visit(node: dict, prefix: str) -> None:
        """node と、その下を並べる。"""
        name = f"{prefix} {node['name']}".strip()
        found.append((name, node))
        for child in _children(node)[0]:
            visit(child, name)

    for definition in definitions:
        visit(definition, "")
    return found


class CommandDefinitionsTests(unittest.TestCase):
    """Bot が登録するコマンドの定義の形と、docs/COMMANDS.ja.md。

    定義（definitions.json）は、起動のたびに Bot が Discord へ全部を置き換えで登録する。形が Discord の決まりに
    反していると、登録が丸ごと断られ、コマンドが 1 つも使えなくなる。それが分かるのは本番で起動したとき。
    """

    @classmethod
    def setUpClass(cls) -> None:
        """定義を読み、たどっておく。"""
        cls.definitions = json.loads(DEFINITIONS.read_text(encoding="utf-8"))
        cls.nodes = _walk(cls.definitions)
        cls.leaves = {name: node for name, node in cls.nodes if not _children(node)[0]}
        cls.groups = {name: node for name, node in cls.nodes if _children(node)[0]}

    def test_every_command_lives_under_a_group(self):
        """平坦な名前を並べると、/ の一覧が長くなり関連するものが離れる。"""
        loose = [name for name in self.leaves if " " not in name]
        self.assertEqual(loose, [], f"グループに属していない: {loose}")

    def test_the_command_picker_stays_short(self):
        """/ を押したときに並ぶグループの数を増やしすぎないこと。"""
        self.assertLessEqual(len(self.definitions), MAX_CHILDREN, f"トップレベル {len(self.definitions)} 個")

    def test_groups_hold_only_subcommands_within_the_discord_limit(self):
        """Discord は、グループの子を 25 個までしか受け付けない。子と引数を混ぜることもできない。"""
        for name, node in self.groups.items():
            subcommands, arguments = _children(node)
            self.assertLessEqual(len(subcommands), MAX_CHILDREN, f"/{name}")
            self.assertEqual(arguments, [], f"/{name} に、サブコマンドと引数が混ざっている")

    def test_names_and_descriptions_are_valid_for_discord(self):
        """名前は英小文字・数字・_・- で 32 文字まで、説明は 1〜100 文字（コマンドも引数も）。"""
        for name, node in self.nodes:
            self.assertRegex(node["name"], NAME, f"/{name}")
            self.assertTrue(1 <= len(node.get("description") or "") <= MAX_DESCRIPTION, f"/{name} の説明")
            for argument in _children(node)[1]:
                where = f"/{name} の引数 {argument.get('name')}"
                self.assertRegex(argument["name"], NAME, where)
                self.assertTrue(1 <= len(argument.get("description") or "") <= MAX_DESCRIPTION, f"{where} の説明")

    def test_arguments_follow_the_discord_rules(self):
        """引数は 25 個まで・必須のものが先・選択肢は 25 個まで・同じ名前を 2 つ持たない。"""
        for name, node in self.leaves.items():
            arguments = _children(node)[1]
            self.assertLessEqual(len(arguments), MAX_CHILDREN, f"/{name}")
            names = [argument["name"] for argument in arguments]
            self.assertEqual(len(names), len(set(names)), f"/{name} の引数の名前が重なっている")
            required = [bool(argument.get("required")) for argument in arguments]
            out_of_order = f"/{name} の必須の引数が、任意の引数より後ろにある"
            self.assertEqual(required, sorted(required, reverse=True), out_of_order)
            for argument in arguments:
                self.assertLessEqual(len(argument.get("choices") or []), MAX_CHOICES, f"/{name} {argument['name']}")

    def test_sibling_names_are_unique(self):
        """同じ親の下に、同じ名前のコマンドが 2 つ無いこと（/log channel と /quake channel は親が違うので別）。"""
        names = [name for name, _ in self.nodes]
        self.assertEqual(len(names), len(set(names)))
        self.assertIn("log channel", self.leaves)
        self.assertIn("quake channel", self.leaves)

    def test_nothing_is_lost(self):
        """コマンドの数が、決めた数であること（定義を手で直したときに、消すつもりの無いものを消していない）。"""
        self.assertEqual(len(self.leaves), LEAF_COUNT, sorted(self.leaves))

    def test_the_docs_list_exactly_what_is_registered(self):
        """ドキュメントと実装のずれは、読んだ人の理解と挙動のずれになる。"""
        doc = COMMANDS_DOC.read_text(encoding="utf-8")
        # <details> の中は旧名からの対応表。いまのコマンドではないので外す。
        doc = re.sub(r"<details>.*?</details>", "", doc, flags=re.S)

        # `/dict add word` の "word" は引数。コマンド名の切れ目は引数と
        # 区別がつかないので、登録されている名前の側から探しにいく。
        missing = sorted(name for name in self.leaves if not re.search(rf"`/{re.escape(name)}(?=[ `\[<])", doc))
        self.assertEqual(missing, [], f"実装にあるがドキュメントに無い: {missing}")

        known = {name for name, _ in self.nodes}
        mentioned = re.findall(r"`/([a-z0-9_]+(?: [a-z0-9_]+)*)", doc)
        self.assertTrue(mentioned)
        stale = sorted({m for m in mentioned if not any(m == k or m.startswith(k + " ") for k in known)})
        self.assertEqual(stale, [], f"ドキュメントにあるが実装に無い: {stale}")

    def test_the_docs_state_the_real_counts(self):
        """文書の頭に書いたグループとコマンドの数が、定義の数と同じこと。

        数だけが古いまま残っていた（定義は 17 グループ・58 コマンドなのに、文書は 18・64 と書いていた）。
        """
        doc = COMMANDS_DOC.read_text(encoding="utf-8")
        found = re.search(r"\*\*(\d+) 個のグループ\*\*で、その下に全 (\d+) コマンド", doc)
        self.assertIsNotNone(found, "docs/COMMANDS.ja.md の頭に、グループとコマンドの数の文が無い")
        assert found is not None
        self.assertEqual((int(found.group(1)), int(found.group(2))), (len(self.definitions), len(self.leaves)))


if __name__ == "__main__":
    unittest.main()
