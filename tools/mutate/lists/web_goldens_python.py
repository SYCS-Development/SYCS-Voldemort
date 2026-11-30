"""tools/web_goldens.py（nginx の答えの基準のうち、静的ファイルの中身で決まる値の作り直し）の変異。

KIND は python（tests/ の unittest を全部回す。捕まえるのは tests/test_nginx_web.py の WebGoldensToolTests と、
本物の基準が今の webapp/static と合っていることの確かめ）。道具が誤ると、CI の Format が違う値を積んで smoke.sh の
突き合わせが落ちるか、--check が書き換えて黙って通るか、消えたファイルの例を黙って残す。
"""

KIND = "python"
MUTS = [
    (
        "変異なし（通るはず）",
        "tools/web_goldens.py",
        'MARK = "body_of"',
        'MARK = "body_of"',
    ),
    (
        "版のハッシュでファイルの間に \\0 を挟まない",
        "tools/web_goldens.py",
        r'        digest.update(b"\0")',
        '        digest.update(b"")',
    ),
    (
        "sw.js の版に sw.js 自身を入れない",
        "tools/web_goldens.py",
        'sw_version = content_hash([files["app.js"], files["styles.css"], files["sw.js"]])',
        'sw_version = content_hash([files["app.js"], files["styles.css"]])',
    ),
    (
        "Range の終わりのバイトを切り出さない",
        "tools/web_goldens.py",
        "    return body[start : end + 1]",
        "    return body[start:end]",
    ),
    (
        "本文の長さ（body_length）を作り直さない",
        "tools/web_goldens.py",
        '    response["body_length"] = len(part)',
        '    response["body_length"] = response["body_length"]',
    ),
    (
        "content-length を作り直さない",
        "tools/web_goldens.py",
        "        length[1] = str(len(part))",
        "        length[1] = length[1]",
    ),
    (
        "HEAD の答えの content-length を作り直さない",
        "tools/web_goldens.py",
        "    length[1] = str(len(body))",
        "    length[1] = length[1]",
    ),
    (
        "Range の答えの content-range の全体の大きさを作り直さない",
        "tools/web_goldens.py",
        '    pair[1] = f"bytes {start}-{end}/{len(body)}"',
        "    pair[1] = pair[1]",
    ),
    (
        "--check でも基準を書き換える",
        "tools/web_goldens.py",
        "    if not check:",
        "    if True:",
    ),
    (
        "印が指すファイルが無くても、黙って飛ばす",
        "tools/web_goldens.py",
        '            problems.append(f"{where}: 印「{mark}」が指すファイルが無い（例を残すか消すかは、人が決める）")',
        "            pass",
    ),
    (
        "文字のファイルに CR があっても止まらない",
        "tools/web_goldens.py",
        "    if crlf:",
        "    if False:",
    ),
    (
        "書き戻すと整形が変わる基準でも止まらない",
        "tools/web_goldens.py",
        "    if dump(document) != text:\n        raise GoldenError(",
        "    if False:\n        raise GoldenError(",
    ),
    (
        "合う本文が 2 つ以上のとき、要求の URL で絞らない",
        "tools/web_goldens.py",
        "        found = [name for name in found if name == hinted] or found",
        "        found = found",
    ),
    (
        "URL の % を戻さずに、指すファイルを決める",
        "tools/web_goldens.py",
        '    for part in unquote(target.split("?", 1)[0]).split("/"):',
        '    for part in target.split("?", 1)[0].split("/"):',
    ),
    (
        "content-length のある gzip の答えでも止まらない",
        "tools/web_goldens.py",
        '    if encoding[1] != "gzip" or _header(response, "content-length") is not None:',
        '    if encoding[1] != "gzip":',
    ),
    (
        "印が 1 つも無い基準を、黙って通す",
        "tools/web_goldens.py",
        "    if not marked:",
        "    if False:",
    ),
]
