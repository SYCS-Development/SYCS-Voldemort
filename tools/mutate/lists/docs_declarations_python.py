"""文書と宣言の突き合わせ（tests/test_docs_match_declarations.py）の変異。

docs/ADMIN.ja.md の設定の表は、設定パネルの宣言（schema.json）から tools/generate_admin_docs.py が作る。
docs/COMMANDS.ja.md は、Bot が登録する定義（definitions.json）と同じでなければならない。Python のアプリを消した
（2026-11-30）ときに、Python の宣言を読んでいた 2 つの検査が消えたので、JSON を読む形で戻した。

KIND は python（tests/ の unittest を全部回す）。変える先は、表を作る道具と、文書・宣言そのもの（文書だけを
直す・宣言だけを直す、のどちらも落ちること）。
"""

KIND = "python"
G = "tools/generate_admin_docs.py"
ADMIN = "docs/ADMIN.ja.md"
COMMANDS = "docs/COMMANDS.ja.md"
SCHEMA = "rust/apps/admin/tests/fixtures/schema/schema.json"
DEFINITIONS = "rust/apps/bot/src/commands/definitions.json"
ESCAPE = r'''    return (text or "").replace("|", "\\|").replace("\n", " ")'''
MUTS = [
    (
        "変異なし（通るはず）",
        G,
        'BEGIN = "<!-- BEGIN generated: settings -->"',
        'BEGIN = "<!-- BEGIN generated: settings -->"',
    ),
    (
        "期間を、割り切れない単位で書く",
        G,
        "            if value % factor == 0:",
        "            if value % factor != 0:",
    ),
    (
        "0 秒を「0日」と書く",
        G,
        "    if value > 0:",
        "    if value >= 0:",
    ),
    (
        "下限か上限の片方しか無くても範囲を書く",
        G,
        '    if field.get("min") is not None and field.get("max") is not None:',
        '    if field.get("min") is not None or field.get("max") is not None:',
    ),
    (
        "期間を秒のまま、数値を単位つきで書く",
        G,
        '        parts += _bounds_and_default(field, units if widget == "duration" else None)',
        '        parts += _bounds_and_default(field, units if widget == "int" else None)',
    ),
    (
        "選択肢を条件に書かない",
        G,
        '    elif field.get("choices"):',
        '    elif field.get("choices") and False:',
    ),
    (
        "直接入力できない欄に「直接入力」と書く",
        G,
        '        if field.get("free_text"):',
        '        if not field.get("free_text"):',
    ),
    (
        "未設定にできない欄に「未設定可」と書く",
        G,
        '    if field.get("nullable"):',
        '    if not field.get("nullable"):',
    ),
    (
        "表の区切りの | を潰さない（表が壊れる）",
        G,
        ESCAPE,
        r'''    return (text or "").replace("|", "|").replace("\n", " ")''',
    ),
    (
        "説明の改行を潰さない（表が壊れる）",
        G,
        ESCAPE,
        r'''    return (text or "").replace("|", "\\|").replace("\n", "\n")''',
    ),
    (
        "件数の上限を、上限の無い一覧に書く",
        G,
        """    limit = f"（最大 {collection['max_items']} 件）" if collection.get("max_items") else \"\"""",
        """    limit = f"（最大 {collection['max_items']} 件）" if not collection.get("max_items") else \"\"""",
    ),
    (
        "編集できるかを、追加できるかで決める",
        G,
        '            ("編集", collection["can_update"]),',
        '            ("編集", collection["can_add"]),',
    ),
    (
        "専用画面のパネルを、宣言から描く画面として書く",
        G,
        '    if panel["custom"]:',
        '    if not panel["custom"]:',
    ),
    (
        "一覧が 1 つだけの節にも見出しを書き、2 つの節の見出しを省く",
        G,
        '        if section["fields"] or len(section["collections"]) != 1:',
        '        if section["fields"] or len(section["collections"]) != 2:',
    ),
    (
        "設定画面の枚数に、専用画面も数える",
        G,
        """        f"設定画面は {sum(1 for panel in panels if not panel['custom'])} 枚。\"""",
        """        f"設定画面は {sum(1 for panel in panels)} 枚。\"""",
    ),
    (
        "終わりの印が無い文書も作り直す",
        G,
        "    if BEGIN not in current or END not in current:",
        "    if BEGIN not in current and END not in current:",
    ),
    (
        "節のあとの文を捨てる",
        G,
        "    return head + render(schema) + tail",
        "    return head + render(schema)",
    ),
    (
        "文書の表だけを直す（宣言はそのまま）",
        ADMIN,
        "| ログレベル | 選択 | NONE / ERROR / INFO / DEBUG |",
        "| ログレベル | 選択 | NONE / ERROR / INFO |",
    ),
    (
        "宣言の名前だけを直す（文書はそのまま）",
        SCHEMA,
        '"label": "ログレベル"',
        '"label": "ログの細かさ"',
    ),
    (
        "文書のコマンドの名前だけを直す（定義はそのまま）",
        COMMANDS,
        "| `/quake status` | 地震設定表示 |",
        "| `/quake state` | 地震設定表示 |",
    ),
    (
        "文書の頭のグループの数を違える",
        COMMANDS,
        "**17 個のグループ**",
        "**18 個のグループ**",
    ),
    (
        "定義のコマンドの名前を、Discord が受け付けない形（大文字）にする",
        DEFINITIONS,
        '"name": "min_scale"',
        '"name": "minScale"',
    ),
    (
        "定義のコマンドの説明を空にする（Discord が受け付けない）",
        DEFINITIONS,
        '"description": "【管理者】地震通知の最小震度を設定します"',
        '"description": ""',
    ),
]
