#!/usr/bin/env python3
"""管理UIの設定一覧を docs/ADMIN.ja.md に生成する。

    python tools/generate_admin_docs.py          # 生成して書き込む
    python tools/generate_admin_docs.py --check   # 差分があれば 1 を返す

設定パネルの宣言（rust/apps/admin/tests/fixtures/schema/schema.json。Rust の管理画面がビルドのときに焼き込む
もの）だけを見て表を作るので、宣言を直したら文書も追従する。手で表を書き足さない。

**手元の PC では回さない。** CI の Format（.github/workflows/format.yml）が作り直し、差分があれば Autofix が
ブランチに積む。文書が宣言と合っているかは tests/test_admin_docs.py が確かめる。

2026-11-30 まで、宣言は Python（webapp_admin/schema/panels/）にあり、この道具もそれを import していた。Python の
管理画面を消したので、宣言の正本は schema.json になった（そこから作る表は、消す前と 1 文字も変わらない）。
標準ライブラリだけで動く。
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOC_PATH = ROOT / "docs" / "ADMIN.ja.md"
SCHEMA_PATH = ROOT / "rust" / "apps" / "admin" / "tests" / "fixtures" / "schema" / "schema.json"
BEGIN = "<!-- BEGIN generated: settings -->"
END = "<!-- END generated: settings -->"

# 入力欄の種類（schema.json の "widget"）の、文書での呼び方。
WIDGET_LABELS: dict[str, str] = {
    "text": "テキスト",
    "textarea": "本文",
    "int": "数値",
    "bool": "オン/オフ",
    "select": "選択",
    "channel": "テキストチャンネル",
    "voice_channel": "ボイスチャンネル",
    "role": "ロール",
    "checklist": "複数選択",
    "snowflake": "Discord ID",
    "duration": "期間",
}
# 選択肢の供給元（schema.json の "choice_source"）の、文書での呼び方。
SOURCE_LABELS: dict[str, str] = {
    "channels": "テキストチャンネル一覧から選択",
    "voice_channels": "ボイスチャンネル一覧から選択",
    "roles": "ロール一覧から選択",
    "tts_voices": "TTS API から取得した声",
}
Units = list[tuple[str, int]]


def humanize(seconds: int, units: Units) -> str:
    """秒を「30日」「10分」のように、割り切れる一番大きい単位で書く（割り切れなければ秒のまま）。

    秒のまま「60〜2592000」と載せても、何日なのか読み取れない。単位（大きい順の、呼び方と秒数）は宣言の
    vocabulary.duration_units。管理画面の入力欄と検証のエラー文も、同じ単位を使う。
    """
    value = int(seconds)
    if value > 0:
        for label, factor in units:
            if value % factor == 0:
                return f"{value // factor}{label}"
    return f"{value}秒"


def _bounds_and_default(field: dict, units: Units | None) -> list[str]:
    """数値と期間の「下限〜上限」と「既定」（units があれば期間として単位つきで書く）。"""

    def show(value: int) -> str:
        """期間なら単位つき、数値ならそのまま。"""
        return str(value) if units is None else humanize(value, units)

    parts: list[str] = []
    if field.get("min") is not None and field.get("max") is not None:
        parts.append(f"{show(field['min'])}〜{show(field['max'])}")
    if field.get("default") is not None:
        parts.append(f"既定 {show(field['default'])}")
    return parts


def _constraint(field: dict, units: Units) -> str:
    """入力欄 1 つの「条件」の欄（範囲・既定・選択肢・文字数・未設定にできるか）。"""
    widget = field["widget"]
    parts: list[str] = []
    if widget in ("duration", "int"):
        parts += _bounds_and_default(field, units if widget == "duration" else None)
    elif field.get("choices"):
        parts.append(" / ".join(choice["label"] for choice in field["choices"]))
    elif field.get("choice_source"):
        parts.append(SOURCE_LABELS.get(field["choice_source"], field["choice_source"]))
        if field.get("free_text"):
            parts.append("取得できないときは直接入力")
    elif widget in ("textarea", "text") and field.get("max_len"):
        parts.append(f"{field['max_len']} 文字まで")
    if field.get("nullable"):
        parts.append("未設定可")
    return "、".join(parts) or "—"


def _escape(text: str | None) -> str:
    """表の 1 つの欄に入れられる形にする（区切りの | と改行を潰す）。"""
    return (text or "").replace("|", "\\|").replace("\n", " ")


def _widget(field: dict) -> str:
    """入力欄の種類の呼び方（表に無い種類は、そのままの名前）。"""
    return WIDGET_LABELS.get(field["widget"], field["widget"])


def _field_rows(fields: list[dict], units: Units) -> list[str]:
    """単一項目の表の行。"""
    return [
        f"| {_escape(field['label'])} | {_widget(field)} "
        f"| {_escape(_constraint(field, units))} | {_escape(field.get('help'))} |"
        for field in fields
    ]


def _collection_block(collection: dict, units: Units) -> list[str]:
    """一覧 1 つ（名前・件数の上限・できる操作と、入力欄の表）。"""
    limit = f"（最大 {collection['max_items']} 件）" if collection.get("max_items") else ""
    actions = [
        name
        for name, enabled in (
            ("追加", collection["can_add"]),
            ("編集", collection["can_update"]),
            ("削除", collection["can_remove"]),
        )
        if enabled
    ]
    lines = [
        "",
        f"**{collection['label']}**{limit} — {'・'.join(actions) or '閲覧のみ'}"
        + (f"　{_escape(collection['help'])}" if collection.get("help") else ""),
        "",
        "| 入力 | 種類 | 条件 |",
        "|---|---|---|",
    ]
    lines += [
        f"| {_escape(field['label'])} | {_widget(field)} | {_escape(_constraint(field, units))} |"
        for field in collection["fields"]
    ]
    return lines


def _panel_block(panel: dict, units: Units) -> list[str]:
    """パネル 1 枚（題・グループ・旧 URL と、節ごとの表）。"""
    wire = panel["wire"]
    lines = [f"### {wire['title']}", ""]
    meta = [f"グループ: {wire['group']}"]
    if wire.get("path"):
        meta.append(f"旧URL: `{wire['path']}`（デスクトップの該当ウィンドウへ転送）")
    lines += ["　/　".join(meta), ""]

    if panel["custom"]:
        lines += ["スキーマからではなく専用画面で表示します。", ""]
        return lines

    for section in wire["sections"]:
        # 一覧だけの節は、直後にコレクション名が続いて見出しが重複するので省く
        if section["fields"] or len(section["collections"]) != 1:
            lines.append(f"**{section['title']}**")
        if section["fields"]:
            lines += ["", "| 項目 | 種類 | 条件 | 説明 |", "|---|---|---|---|"]
            lines += _field_rows(section["fields"], units)
        for collection in section["collections"]:
            lines += _collection_block(collection, units)
        lines.append("")
    return lines


def render(schema: dict | None = None) -> str:
    """宣言から、文書の設定の節（BEGIN から END まで）を作る。"""
    if schema is None:
        schema = json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))
    panels = schema["panels"]
    units: Units = [(label, factor) for label, factor in schema["vocabulary"]["duration_units"]]
    lines = [
        BEGIN,
        "",
        "<!-- この節は tools/generate_admin_docs.py が、設定パネルの宣言",
        "     （rust/apps/admin/tests/fixtures/schema/schema.json）から生成します。直接編集しても次の生成で消えます。",
        "     宣言を直したら、CI の Format が作り直してブランチに積みます（手元では回しません）。 -->",
        "",
        f"設定画面は {sum(1 for panel in panels if not panel['custom'])} 枚。"
        f"単一項目が {sum(len(panel['fields']) for panel in panels)} 個、"
        f"一覧が {sum(len(panel['collections']) for panel in panels)} 個あります。",
        "",
    ]
    for panel in panels:
        lines += _panel_block(panel, units)
    lines.append(END)
    return "\n".join(lines)


def updated_document(current: str, schema: dict | None = None) -> str | None:
    """文書の設定の節を作り直したもの（印が無ければ None）。"""
    if BEGIN not in current or END not in current:
        return None
    head, _, rest = current.partition(BEGIN)
    _, _, tail = rest.partition(END)
    return head + render(schema) + tail


def main() -> int:
    """文書を作り直す（--check なら、比べるだけ）。"""
    check_only = "--check" in sys.argv
    current = DOC_PATH.read_text(encoding="utf-8")
    updated = updated_document(current)
    if updated is None:
        print(f"{DOC_PATH.name} に生成マーカー（{BEGIN}）がありません。")
        return 1

    if check_only:
        if updated != current:
            print("文書が宣言（schema.json）と一致していません。CI の Format が作り直したものを取り込んでください。")
            return 1
        print("文書は宣言（schema.json）と一致しています。")
        return 0

    if updated == current:
        print("変更はありません。")
        return 0

    DOC_PATH.write_text(updated, encoding="utf-8", newline="\n")
    print(f"更新しました: {DOC_PATH.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
