#!/usr/bin/env python3
"""nginx の答えの基準のうち、Web の静的ファイルの中身で決まる値を、今のファイルから作り直す。

    python tools/web_goldens.py               # 作り直して、基準を書き換える
    python tools/web_goldens.py --check       # 書き換えずに、作り直すと違う所を出す（違えば 1）
    python tools/web_goldens.py --annotate    # 印の無い答えに、本文の出どころの印を付ける（値は変えない）
    python tools/web_goldens.py --root <木>   # 別の木について（テストが、使い捨ての木で回す）

基準は rust/apps/web/tests/fixtures/ の static_files と web_shell の expected.json（nginx が自分で返す Web の答え。
docker/nginx/web_golden.py が、作ったばかりの nginx のイメージに突き合わせる）。Python の Web を消す前に、本物の
Python に答えさせて固定した。状態と見出しの決まりは固定のままでよいが、本文のハッシュと長さは webapp/static の
中身で決まるので、画面を直すたびに変わる。とくに styles.css は Tailwind のビルドの出力（tools/tailwind/build.py）で、
class を 1 つ変えるたびに styles.css と、版を入れた index.html・sw.js の本文が変わる。2026-11-30 までは、app.js を
1 行直すたびに手で計算し直していたが、それは成り立たなくなった。CI の Format が、CSS を作り直した**あと**に
この道具を回し、ずれていれば Autofix がブランチに積む。手元で回してもよい（標準ライブラリだけで動き、書き換えるのは
2 つの基準だけ）。

■ 印（答えの "body_of"）

どの答えが、どのファイルの中身を返しているのかを、基準の答えそのものに書いておく。値は nginx のイメージの
/srv/web/ からの道すじ（docker/nginx/Dockerfile が焼き込む場所）:

    "static/<道すじ>"    webapp/static/<道すじ> そのもの（/static/… と /manifest.webmanifest）
    "shell/index.html"   webapp/static/index.html に版を入れたもの（docker/nginx/web_assets.sh。/ と /index.html）
    "shell/sw.js"        webapp/static/sw.js に版を入れたもの（同じく。/sw.js）

版の入れ方は web_assets.sh と同じ（消した Python の webapp/asset_version.py と同じ。tests/test_nginx_web.py が、
ここと Python の写しが同じバイトを出すことと、その写しと script が同じバイトを出すことを確かめる）。

印は人が書かない。--annotate が、今の値（本文のハッシュと長さ）が今のファイルと一致することから付ける（基準と
ファイルが合っている木で回す）。合うファイルが 2 つ以上あれば（同じ中身のアイコン・本文の無い HEAD）、要求の URL が
指すファイルに絞る。200 と 206 のほかの答えと、合うファイルの無い答え（FastAPI が出していた /docs など、静的
ファイルでないもの）には付けない。何に付けて、何に付けなかったかを数えて出す。

■ 作り直す値（印の付いた答えだけ。状態とほかの見出しは触らない）

    GET の 200      body_sha256・body_length・content-length（あれば）・body（本文そのものを持つ答えだけ）
    gzip の 200     body_sha256・body_length（どちらも伸ばしたあとの中身のもの。content-length は無い）
    HEAD の 200     content-length だけ（本文は空のまま）
    Range の 206    content-range の全体の大きさと、切り出した部分の body_sha256・body_length・content-length・body

body（本文そのもの）は、基準を作った道具が、本文の小さい答えにだけ入れていた。あるものだけ書き換え、足さない。

■ 止まるとき（1 で終わり、何も書き換えない）

- 印が指すファイルが無い。消したファイルの例を残すか消すかは人が決める（例の名前を出す）
- 作り直し方を決めていない形の答え（Range の範囲が、短くなった本文に収まらない・gzip の答えに content-length が
  ある・本文そのもの〔body〕を持つのに本文が UTF-8 の文字でない・本文を JSON として持つ）
- 基準に印が 1 つも無い（黙って 0 件で通らない。--annotate で付ける）
- webapp/static の文字のファイル（.css・.html・.js など）に CR がある。手元の Windows の取り出し（core.autocrlf）で
  CRLF になったもの。nginx のイメージに入るリポジトリの中身は LF なので、そのまま作ると違う値になる
- 基準を読んでそのまま書き戻すと、今のファイルと 1 バイトでも違う。書き方（インデント 1・ensure_ascii なし・
  末尾の改行 1 つ・LF）を変えないため。手で整形し直したなら、先に戻す

webapp/static にファイルを足したり消したりしたときの例（file:…・gzip:…）は作らない。足したファイルの例は、同じ
拡張子の file: の例を写して名前・target・印を変えてから、この道具で値を入れる（tests/test_nginx_web.py が、
webapp/static の全部のファイルに例があることを確かめる）。
"""

from __future__ import annotations

import argparse
import copy
import hashlib
import json
import re
import sys
from pathlib import Path
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parent.parent
STATIC = Path("webapp") / "static"
FIXTURES = Path("rust") / "apps" / "web" / "tests" / "fixtures"
GOLDENS = (FIXTURES / "static_files" / "expected.json", FIXTURES / "web_shell" / "expected.json")
MARK = "body_of"
SHELL_INDEX = "shell/index.html"
SHELL_WORKER = "shell/sw.js"
# 印を付ける答えの状態（ファイルの中身を返す答え。Range に答える 206 も）。
ANSWERED = (200, 206)
# 印を付けるときに、URL から指すファイルを決める表（/static/… のほか）。nginx の場所の割り振り（sycs.conf.template）。
URL_FILES = {
    "": SHELL_INDEX,
    "index.html": SHELL_INDEX,
    "sw.js": SHELL_WORKER,
    "manifest.webmanifest": "static/manifest.webmanifest",
}
# CR があってはいけない文字のファイル（画像やフォントは、中身に CR のバイトがあってよい）。
TEXT_SUFFIXES = frozenset({".css", ".html", ".js", ".json", ".map", ".svg", ".txt", ".webmanifest"})
# 版の入れ方。web_assets.sh（消した webapp/asset_version.py の _ASSET_QUERY_PATTERNS と _CACHE_NAME_PATTERN）と同じ。
# index.html は app.js の参照を全部済ませてから styles.css（sed も、書いた順に当てる）。
ASSET_QUERY_PATTERNS = (
    re.compile(r"(static/app\.js)(\?v=[^\"']*)?"),
    re.compile(r"(static/styles\.css)(\?v=[^\"']*)?"),
)
CACHE_NAME_PATTERN = re.compile(r'(const\s+CACHE_NAME\s*=\s*")[^"]*(")')
CONTENT_RANGE = re.compile(r"bytes (\d+)-(\d+)/(\d+)")
EMPTY_SHA256 = hashlib.sha256(b"").hexdigest()

Step = tuple[str, dict]


class GoldenError(Exception):
    """作り直せない（人が決めること）。文は、そのまま出す。"""


# ---------------------------------------------------------------- nginx が返す本文
def content_hash(parts: list[bytes]) -> str:
    """版。中身のあとに \\0 を 1 つずつ挟んでつないだものの sha256 の頭 12 桁（web_assets.sh の digest）。"""
    digest = hashlib.sha256()
    for part in parts:
        digest.update(part)
        digest.update(b"\0")
    return digest.hexdigest()[:12]


def render_shell(files: dict[str, bytes]) -> dict[str, bytes]:
    """版を入れた index.html と sw.js（web_assets.sh と同じバイト）。files は webapp/static の名前 → 中身。

    index.html の版は app.js・styles.css、sw.js の版は app.js・styles.css・書き換える前の sw.js の中身で決まる。
    """
    index_version = content_hash([files["app.js"], files["styles.css"]])
    index = files["index.html"].decode("utf-8")
    for pattern in ASSET_QUERY_PATTERNS:
        index = pattern.sub(rf"\1?v={index_version}", index)
    sw_version = content_hash([files["app.js"], files["styles.css"], files["sw.js"]])
    worker = CACHE_NAME_PATTERN.sub(rf"\g<1>metal-tracker-{sw_version}\g<2>", files["sw.js"].decode("utf-8"))
    return {SHELL_INDEX: index.encode("utf-8"), SHELL_WORKER: worker.encode("utf-8")}


def load_sources(root: Path) -> dict[str, bytes]:
    """印の名前 → nginx が返す本文。webapp/static の全部のファイルと、版を入れた index.html・sw.js。

    版を入れる元（index.html・sw.js・app.js・styles.css）のどれかが無ければ、shell/ の 2 つは入れない（それを指す
    印が「無い」として止まる。nginx のイメージも web_assets.sh で止まる）。
    """
    static = root / STATIC
    files = {path.relative_to(static).as_posix(): path.read_bytes() for path in static.rglob("*") if path.is_file()}
    crlf = sorted(name for name, body in files.items() if Path(name).suffix.lower() in TEXT_SUFFIXES and b"\r" in body)
    if crlf:
        raise GoldenError(
            f"{STATIC.as_posix()} の文字のファイルに CR がある（リポジトリの中身は LF。手元の Windows の取り出しで"
            f" CRLF になっていないか）: {', '.join(crlf)}"
        )
    sources = {f"static/{name}": body for name, body in sorted(files.items())}
    if all(name in files for name in ("index.html", "sw.js", "app.js", "styles.css")):
        try:
            sources.update(render_shell(files))
        except UnicodeDecodeError as exc:
            raise GoldenError(f"index.html か sw.js が UTF-8 の文字でない（{exc}）") from exc
    return sources


# ---------------------------------------------------------------- 答え 1 つの作り直し
def _header(response: dict, name: str) -> list | None:
    """答えの見出し（[名前, 値]。並びの中のものをそのまま返すので、書き換えられる）。無ければ None。"""
    for pair in response["headers"]:
        if pair[0] == name:
            return pair
    return None


def _head(response: dict, body: bytes) -> dict:
    """HEAD の答え: content-length だけを本文の長さにする（本文は空のまま）。"""
    length = _header(response, "content-length")
    if length is None or response["body_length"] != 0 or response["body_sha256"] != EMPTY_SHA256:
        raise GoldenError("HEAD の答えの形が分からない（本文が空で、content-length があるはず）")
    length[1] = str(len(body))
    return response


def _check_encoding(response: dict) -> None:
    """圧縮した答えは gzip だけで、content-length が無いこと（圧縮したあとの長さは、ここでは作れない）。"""
    encoding = _header(response, "content-encoding")
    if encoding is None:
        return
    if encoding[1] != "gzip" or _header(response, "content-length") is not None:
        raise GoldenError(f"圧縮した答え（{encoding[1]}）の作り直し方を決めていない（gzip で content-length 無しだけ）")


def _cut(response: dict, body: bytes) -> bytes:
    """Range に答える 206: content-range の全体の大きさを本文の長さにして、範囲の部分を切り出す。"""
    pair = _header(response, "content-range")
    found = CONTENT_RANGE.fullmatch(pair[1]) if pair is not None else None
    if found is None:
        raise GoldenError("206 の答えに「bytes <始め>-<終わり>/<全体>」の content-range が無い")
    start, end = int(found.group(1)), int(found.group(2))
    if end >= len(body):
        raise GoldenError(f"Range の例（{start}-{end}）が、今の本文（{len(body)} バイト）に収まらない")
    pair[1] = f"bytes {start}-{end}/{len(body)}"
    return body[start : end + 1]


def _set_body(response: dict, part: bytes) -> None:
    """本文の値（ハッシュ・長さ・content-length・本文そのもの）を part のものにする。"""
    response["body_sha256"] = hashlib.sha256(part).hexdigest()
    response["body_length"] = len(part)
    length = _header(response, "content-length")
    if length is not None:
        length[1] = str(len(part))
    if "body" in response:
        try:
            response["body"] = part.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise GoldenError("本文そのもの（body）を持つ答えだが、本文が UTF-8 の文字でない") from exc


def refreshed(step: dict, body: bytes) -> dict:
    """本文 body から作り直した答え（基準の答えの写しを書き換えて返す。作り直せない形なら GoldenError）。"""
    response = copy.deepcopy(step["response"])
    if response.get("json") is not None:
        raise GoldenError("本文を JSON として持つ答え（json）は、作り直し方を決めていない")
    if step["request"]["method"] == "HEAD":
        return _head(response, body)
    _check_encoding(response)
    part = _cut(response, body) if response["status"] == 206 else body
    _set_body(response, part)
    return response


# ---------------------------------------------------------------- 印を付ける
def url_file(target: str) -> str | None:
    """要求の URL が指す本文の印。% を戻し、空の段と . と .. を畳む（nginx が場所を選ぶ前にするのと同じ）。"""
    parts: list[str] = []
    for part in unquote(target.split("?", 1)[0]).split("/"):
        if part == "..":
            parts = parts[:-1]
        elif part not in ("", "."):
            parts.append(part)
    path = "/".join(parts)
    return path if path.startswith("static/") else URL_FILES.get(path)


def candidates(step: dict, sources: dict[str, bytes]) -> list[str]:
    """今の値と合う本文の印（その本文から作り直しても、答えが 1 つも変わらないもの）。"""
    found = []
    for name, body in sources.items():
        try:
            if refreshed(step, body) == step["response"]:
                found.append(name)
        except GoldenError:
            continue
    return found


def choose(step: dict, sources: dict[str, bytes]) -> tuple[str | None, str]:
    """付ける印と、付けないときの理由。合うものが 2 つ以上なら、要求の URL が指すものに絞る。"""
    found = candidates(step, sources)
    if len(found) > 1:
        hinted = url_file(step["request"]["target"])
        found = [name for name in found if name == hinted] or found
    if len(found) == 1:
        return found[0], ""
    if found:
        return None, f"合う本文が 2 つ以上あり、URL でも絞れない（{', '.join(found)}）"
    return None, "合う本文が無い（静的ファイルでない答え）"


def _steps(document: dict) -> list[Step]:
    """基準の要求と答えの組を、場所の名前（例の名前と何回目か）と並べる。"""
    return [
        (f"{case['name']} の {index} 回目", step)
        for case in document["cases"]
        for index, step in enumerate(case["steps"], start=1)
    ]


def annotate(document: dict, sources: dict[str, bytes]) -> tuple[dict[str, int], list[str]]:
    """印の無い 200・206 の答えに印を付ける（値は変えない）。（付けた印の種類ごとの数, 付けなかった所と理由）を返す。"""
    counts: dict[str, int] = {}
    left: list[str] = []
    for where, step in _steps(document):
        response = step["response"]
        if MARK in response or response["status"] not in ANSWERED:
            continue
        name, why = choose(step, sources)
        if name is None:
            left.append(f"{where}: {why}")
            continue
        response[MARK] = name
        kind = name if name.startswith("shell/") else "static/…"
        counts[kind] = counts.get(kind, 0) + 1
    return counts, left


# ---------------------------------------------------------------- 作り直す
def _short(value: object) -> str:
    """値を 1 行に収まる長さで（ハッシュは頭だけ）。"""
    if isinstance(value, str) and len(value) > 20:
        value = value[:16] + "…"
    return json.dumps(value, ensure_ascii=False)


def _differences(old: dict, new: dict) -> list[str]:
    """作り直して変わった値（「名前 前 → 後」）。"""
    lines = [
        f"{key} {_short(old.get(key))} → {_short(new.get(key))}"
        for key in ("body_sha256", "body_length", "body")
        if old.get(key) != new.get(key)
    ]
    lines += [f"{a[0]} {_short(a[1])} → {_short(b[1])}" for a, b in zip(old["headers"], new["headers"]) if a != b]
    return lines


def refresh(document: dict, sources: dict[str, bytes]) -> tuple[list[str], list[str]]:
    """印の付いた答えを作り直す（document を書き換える）。（変わった所, 作り直せなかった所）を返す。"""
    changes: list[str] = []
    problems: list[str] = []
    marked = 0
    for where, step in _steps(document):
        mark = step["response"].get(MARK)
        if mark is None:
            continue
        marked += 1
        if mark not in sources:
            problems.append(f"{where}: 印「{mark}」が指すファイルが無い（例を残すか消すかは、人が決める）")
            continue
        try:
            fresh = refreshed(step, sources[mark])
        except GoldenError as exc:
            problems.append(f"{where}（{mark}）: {exc}")
            continue
        changes += [f"{where}: {line}" for line in _differences(step["response"], fresh)]
        step["response"] = fresh
    if not marked:
        problems.append(f"印（{MARK}）が 1 つも無い（--annotate で付ける）")
    return changes, problems


def dump(document: dict) -> str:
    """基準の書き方（インデント 1・ensure_ascii なし・末尾の改行 1 つ）。"""
    return json.dumps(document, ensure_ascii=False, indent=1) + "\n"


def read_golden(path: Path) -> tuple[dict, str]:
    """基準を読む（読んでそのまま書き戻したものが、今のファイルと 1 バイトも違わないこと）。"""
    text = path.read_bytes().decode("utf-8")
    document = json.loads(text)
    if dump(document) != text:
        raise GoldenError(
            f"{path.as_posix()}: 読んでそのまま書き戻すと、今のファイルと違う（書き方を変えないため止める。"
            "インデント 1・ensure_ascii なし・末尾の改行 1 つ・LF のはず）"
        )
    return document, text


def _annotate_all(root: Path, documents: dict[Path, tuple[dict, str]], sources: dict[str, bytes]) -> int:
    """全部の基準に印を付けて書き戻し、付けた数と付けなかった所を出す。"""
    for path, (document, text) in documents.items():
        counts, left = annotate(document, sources)
        total = sum(1 for _, step in _steps(document) if MARK in step["response"])
        detail = "・".join(f"{kind} {count}" for kind, count in sorted(counts.items())) or "なし"
        print(f"{path.parent.name}: 印を付けた {sum(counts.values())}（{detail}）。印のある答えは全部で {total}")
        for line in left:
            print(f"  付けなかった 200・206 の答え: {line}")
        if dump(document) != text:
            (root / path).write_bytes(dump(document).encode("utf-8"))
    return 0


def _refresh_all(root: Path, documents: dict[Path, tuple[dict, str]], sources: dict[str, bytes], check: bool) -> int:
    """全部の基準を作り直す（check なら比べるだけ）。作り直せない所が 1 つでもあれば、何も書き換えない。"""
    changes: list[str] = []
    problems: list[str] = []
    stale: list[Path] = []
    for path, (document, text) in documents.items():
        found, failed = refresh(document, sources)
        changes += [f"{path.parent.name} {line}" for line in found]
        problems += [f"{path.parent.name} {line}" for line in failed]
        if dump(document) != text:
            stale.append(path)
    for line in problems:
        print(f"NG: {line}")
    if problems:
        print("web_goldens: 作り直せない答えがあるので、何も書き換えない")
        return 1
    for line in changes:
        print(f"{'違う' if check else '直した'}: {line}")
    if not check:
        for path in stale:
            (root / path).write_bytes(dump(documents[path][0]).encode("utf-8"))
    names = "・".join(path.parent.name for path in stale) or "なし"
    print(f"web_goldens: 作り直すと違う基準 {names}（{len(changes)} か所）" + ("" if check else "。書き換えた"))
    return 1 if check and stale else 0


def run(root: Path, mode: str) -> int:
    """mode（write・check・annotate）のとおりに回し、終わりの番号を返す。"""
    try:
        sources = load_sources(root)
        documents = {path: read_golden(root / path) for path in GOLDENS}
    except GoldenError as exc:
        print(f"NG: {exc}")
        return 1
    if mode == "annotate":
        return _annotate_all(root, documents, sources)
    return _refresh_all(root, documents, sources, check=mode == "check")


def main(argv: list[str]) -> int:
    """引数を読んで回す。"""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=ROOT, help="作り直す木（既定は、この道具のあるリポジトリ）")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true", help="書き換えずに、作り直すと違う所を出す（違えば 1）")
    mode.add_argument("--annotate", action="store_true", help="印の無い答えに印を付ける（値は変えない）")
    args = parser.parse_args(argv)
    return run(args.root.resolve(), "check" if args.check else "annotate" if args.annotate else "write")


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
