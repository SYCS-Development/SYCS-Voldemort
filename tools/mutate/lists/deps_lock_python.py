"""間接の依存を固定する道具（tools/lock_requirements.py）と、固定を読ませる行の変異。

捕まえるのは tests/test_lock_requirements.py。どれも、壊れると「固定したつもりで、していない」か
「関係のないパッケージまで最新へ動く」になるところ。
"""

KIND = "python"
TOOL = "tools/lock_requirements.py"
MUTS = [
    ("変異なし（通るはず）", TOOL, 'CONSTRAINTS = "constraints.txt"', 'CONSTRAINTS = "constraints.txt"'),
    (
        "名前を小文字にしない（同じパッケージを別のものと見る）",
        TOOL,
        'return re.sub(r"[-_.]+", "-", name).lower()',
        'return re.sub(r"[-_.]+", "-", name)',
    ),
    (
        "版を書いていない行（yt-dlp）を、わざと固定していない行と見ない",
        TOOL,
        'spec == "", source))',
        "False, source))",
    ),
    (
        "`==1.*` を、1 つの版への固定と読む",
        TOOL,
        r'_EXACT = re.compile(r"^==\s*([A-Za-z0-9][A-Za-z0-9._+!-]*)$")',
        r'_EXACT = re.compile(r"^==\s*([A-Za-z0-9][A-Za-z0-9._+!*-]*)$")',
    ),
    (
        "pip に渡す写しに `-c` の行を残す（外した固定を pip がまた読む）",
        TOOL,
        'lines.append("" if line.startswith(("-c", "--constraint")) else line)',
        "lines.append(line)",
    ),
    (
        "入れ子の requirements を黙って通す",
        TOOL,
        'if line.startswith(("-r", "--requirement")):',
        "if False:",
    ),
    (
        "いまの固定を pip に渡さない（毎回すべてが最新へ動く）",
        TOOL,
        r'pinned = "".join(f"{name}=={version}\n" for name, version in sorted(pins.items()))',
        'pinned = ""',
    ),
    (
        "pip の標準出力を読まない（何がぶつかったかの段を見落とす）",
        TOOL,
        "return False, done.stdout + done.stderr",
        "return False, done.stderr",
    ),
    (
        "合わない要求を出している側を見ない",
        TOOL,
        "    if not named:",
        "    if False:",
    ),
    (
        "名指しされた固定があっても、要求を出している側のほうを外す",
        TOOL,
        "    if not named:",
        "    if True:",
    ),
    (
        "外して解けたあと、元の固定で解けないことを確かめない（たまたまの失敗で固定が動く）",
        TOOL,
        "    if dropped:",
        "    if False:",
    ),
    (
        "元の固定で解けても、外したほうの結果を使う",
        TOOL,
        "            return again",
        "            return output",
    ),
    (
        "== で書いたもの・版を書いていないものの古い固定を、pip に守らせる",
        TOOL,
        "elsewhere = {direct.name for direct in directs if direct.exact is not None or direct.floating}",
        "elsewhere = set()",
    ),
    (
        "== で書いたものも constraints.txt に書く（版を 2 か所に書く）",
        TOOL,
        "if item.name in exact or item.name in floating:",
        "if item.name in floating:",
    ),
    (
        "版を書いていないもの（yt-dlp）も固定する",
        TOOL,
        "if item.name in exact or item.name in floating:",
        "if item.name in exact:",
    ),
    (
        "pip そのものも固定する（依存を入れている pip が、自分を入れ直す）",
        TOOL,
        "if item.name in SHIPPED_WITH_PYTHON:",
        "if False:",
    ),
    (
        "入っている pip も、固定と比べる（正しいイメージで落ちる）",
        TOOL,
        "if name and canonical(name) not in SHIPPED_WITH_PYTHON:",
        "if name:",
    ),
    (
        "名前の順に並べない（作るたびに行の順が変わる）",
        TOOL,
        "for item in sorted(items, key=lambda item: item.name):",
        "for item in items:",
    ),
    (
        "成り立たない条件の要求も、頼んだ側に数える",
        TOOL,
        'if marker.evaluate({**environment, "extra": extra}):',
        "if True:",
    ),
    (
        "extra つきで頼まれたことを、頼まれた側に伝えない",
        TOOL,
        "if not set(wanted.extras) <= extras[child]:",
        "if False:",
    ),
    (
        "requirements*.txt が付けた extra を見ない",
        TOOL,
        "extras = {item.name: set(item.extras) for item in items}",
        "extras = {item.name: set() for item in items}",
    ),
    (
        "入っている版が固定と違っても通す",
        TOOL,
        "elif not same_version(pinned, version):",
        "elif False:",
    ),
    (
        "固定の無いものが入っていても通す",
        TOOL,
        "pinned = exact.get(name, pins.get(name))",
        "pinned = exact.get(name, pins.get(name, version))",
    ),
    (
        "わざと固定していないもの（yt-dlp）も、固定と比べて落とす",
        TOOL,
        "        if name in floating:",
        "        if False:",
    ),
    (
        "requirements.txt に書いたものが入っていなくても通す",
        TOOL,
        "if direct.source == production and direct.name not in installed:",
        "if False:",
    ),
    (
        "`1.5` と `1.5.0` を違う版と見る",
        TOOL,
        r'return re.sub(r"(\.0)+$", "", version.strip().lower())',
        "return version.strip().lower()",
    ),
    (
        "解けないのに終了コード 0 で終わる（Format が「差分なし」で通る）",
        TOOL,
        "    if new_text is None:\n        return 1",
        "    if new_text is None:\n        return 0",
    ),
    (
        "requirements.txt から、固定を読ませる行を消す",
        "requirements.txt",
        "\n-c constraints.txt\n",
        "\n",
    ),
    (
        "Dockerfile が constraints.txt を写さない",
        "Dockerfile",
        "COPY requirements.txt constraints.txt ./",
        "COPY requirements.txt ./",
    ),
]
