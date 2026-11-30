"""SQL エディタの純粋な関数の基準（expected.json）を、本物の Python（webapp_admin/api/sql.py）から作る。

Rust の rust/apps/admin/src/sql/ の split.rs・cell.rs・pg.rs を、tests/sql_split_golden.rs が突き合わせる。
接続はしない（Postgres も偽物も要らない）。書くもの（cases.json の節ごと）:

    statements        split_statements(script)
    comments          _COMMENTS.sub("", text)
    non_transactional _NON_TRANSACTIONAL.match(text) の真偽
    is_non_transactional  _is_non_transactional(statements, write)
    affected          _affected(status)
    clamp             _clamp(value, low, high, fallback)（例外なら {"$raise": 型の名前}）
    quote_ident       _quote_ident(name)
    cells             _cell(値) を SafeJSONResponse で書いた本文（値は ../sql_values.py の印）
    decimals          str(Decimal(文字))
    timedeltas        str(timedelta(days, seconds, microseconds))（範囲の外なら {"$raise": …}）
    sources           環境変数 → _sources()（services/user_state_db.py と webapp/db.py を読み直して）と _servers()
                      （値の "$secret_file:中身" は、その中身を書いた一時ファイルの場所に置き換える）
    servers           [ラベル, DSN] の並び → _servers()（例外なら {"$raise": …}）

ほかに、Python の re の見方の表（全部の文字について。Rust の split.rs が手で書いた見方と比べる）:

    ignorecase        英字ごとに、re.IGNORECASE でその字に当たる、英字の大文字小文字以外の文字
    space・word       re の \\s・\\w に当たる文字の範囲

作り直すとき（本番と同じ依存 requirements.txt で。CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/admin/tests/fixtures/sql_split/generate.py
"""

import importlib
import json
import os
import re
import sys
import tempfile
from datetime import timedelta
from pathlib import Path
from typing import Any
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import admin_harness as harness  # noqa: E402
import sql_values  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/admin/tests/fixtures/sql_split/generate.py"
# 接続先を組むときに読む環境変数（例ごとに全部消してから入れ直す）。
SOURCE_ENV = (
    "POSTGRES_DSN",
    "POSTGRES_USER",
    "POSTGRES_PASSWORD",
    "POSTGRES_PASSWORD_FILE",
    "POSTGRES_HOST",
    "POSTGRES_PORT",
    "POSTGRES_DB",
    "USER_STATE_POSTGRES_DSN",
    "USER_STATE_POSTGRES_USER",
    "USER_STATE_POSTGRES_PASSWORD",
    "USER_STATE_POSTGRES_PASSWORD_FILE",
    "USER_STATE_POSTGRES_HOST",
    "USER_STATE_POSTGRES_PORT",
    "USER_STATE_POSTGRES_DB",
)
SECRET_MARK = "$secret_file:"


def raised(exc: BaseException) -> dict[str, str]:
    """例外の型の名前（基準の書き方）。"""
    return {"$raise": type(exc).__name__}


def ranges(codes: list[int]) -> list[list[int]]:
    """並んだ文字の番号を [始め, 終わり] の範囲にまとめる。"""
    out: list[list[int]] = []
    for code in codes:
        if out and out[-1][1] == code - 1:
            out[-1][1] = code
        else:
            out.append([code, code])
    return out


def all_chars() -> str:
    """U+0000〜U+10FFFF の全部の文字を並べた文字（サロゲートも入れる）。"""
    return "".join(chr(code) for code in range(sys.maxunicode + 1))


def ignorecase_table(letters: str, everything: str) -> dict[str, list[int]]:
    """英字ごとに、re.IGNORECASE でその字に当たる文字（その字の大文字と小文字を除く）。"""
    table = {}
    for letter in letters:
        pattern = re.compile(re.escape(letter), re.IGNORECASE)
        found = [m.start() for m in pattern.finditer(everything)]
        table[letter] = [code for code in found if chr(code) not in (letter, letter.upper())]
    return table


def class_ranges(pattern: str, everything: str) -> list[list[int]]:
    """その正規表現（1 文字）に当たる文字の範囲。"""
    compiled = re.compile(pattern)
    return ranges([m.start() for m in compiled.finditer(everything)])


def cell_body(sql: Any, value: Any) -> str:
    """[_cell(value)] を SafeJSONResponse で書いた本文（書けなければ例外の型の名前）。"""
    from webapp_admin.api.jsonsafe import SafeJSONResponse

    try:
        return SafeJSONResponse([sql._cell(sql_values.py_value(value))]).body.decode("utf-8")
    except Exception as exc:
        return json.dumps(raised(exc))


def timedelta_text(parts: list[int]) -> Any:
    """str(timedelta(days, seconds, microseconds))。"""
    try:
        return str(timedelta(days=parts[0], seconds=parts[1], microseconds=parts[2]))
    except OverflowError as exc:
        return raised(exc)


def call_or_raise(function: Any, *args: Any) -> Any:
    """呼んだ答え（例外なら型の名前）。"""
    try:
        return function(*args)
    except Exception as exc:
        return raised(exc)


def servers_json(servers: dict[str, dict[str, Any]]) -> list[dict[str, Any]]:
    """_servers() の答えを並びにする（作った順）。"""
    return [dict(server) for server in servers.values()]


def with_secret_files(env: dict[str, str], folder: Path) -> dict[str, str]:
    """値が $secret_file: で始まる鍵を、その後ろの中身を書いた一時ファイルの場所にする。"""
    out = {}
    for index, (key, value) in enumerate(env.items()):
        if value.startswith(SECRET_MARK):
            path = folder / f"secret-{index}"
            path.write_text(value[len(SECRET_MARK) :], encoding="utf-8")
            value = str(path)
        out[key] = value
    return out


def sources_case(sql: Any, env: dict[str, str]) -> dict[str, Any]:
    """環境変数を入れ直し、DSN を組む 2 つのモジュールを読み直して _sources() と _servers() を呼ぶ。"""
    import services.user_state_db
    import webapp.db

    with tempfile.TemporaryDirectory(prefix="admin-sql-sources-") as tmp:
        values = with_secret_files(env, Path(tmp))
        saved = {key: os.environ.pop(key, None) for key in SOURCE_ENV}
        os.environ.update(values)
        try:
            importlib.reload(services.user_state_db)
            importlib.reload(webapp.db)
            sources = [list(pair) for pair in sql._sources()]
            servers = servers_json(sql._servers())
        finally:
            for key in SOURCE_ENV:
                os.environ.pop(key, None)
            os.environ.update({key: value for key, value in saved.items() if value is not None})
    return {"env": env, "sources": sources, "servers": servers}


def servers_case(sql: Any, sources: list[list[str]]) -> Any:
    """[ラベル, DSN] の並びで _servers() を呼ぶ。"""
    with patch.object(sql, "_sources", return_value=[tuple(pair) for pair in sources]):
        answer = call_or_raise(sql._servers)
    if isinstance(answer, dict) and "$raise" not in answer:
        return servers_json(answer)
    return answer


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る。"""
    harness.prepare_environment("x" * 64)
    import webapp_admin.api.sql as sql

    everything = all_chars()
    return {
        "generated_by": GENERATED_BY,
        "statements": [[script, sql.split_statements(script)] for script in document["statements"]],
        "comments": [[text, sql._COMMENTS.sub("", text)] for text in document["comments"]],
        "non_transactional": [
            [text, bool(sql._NON_TRANSACTIONAL.match(text))] for text in document["non_transactional"]
        ],
        "is_non_transactional": [
            [case["statements"], case["write"], sql._is_non_transactional(case["statements"], case["write"])]
            for case in document["is_non_transactional"]
        ],
        "affected": [[status, sql._affected(status)] for status in document["affected"]],
        "clamp": [[args, call_or_raise(sql._clamp, *args)] for args in document["clamp"]],
        "quote_ident": [[name, sql._quote_ident(name)] for name in document["quote_ident"]],
        "cells": [[value, cell_body(sql, value)] for value in document["cells"]],
        "decimals": [[text, str(sql_values.py_value({"$decimal": text}))] for text in document["decimals"]],
        "timedeltas": [[parts, timedelta_text(parts)] for parts in document["timedeltas"]],
        "sources": [sources_case(sql, env) for env in document["sources"]],
        "servers": [[sources, servers_case(sql, sources)] for sources in document["servers"]],
        "ignorecase": ignorecase_table(document["ignorecase_letters"], everything),
        "space": class_ranges(r"\s", everything),
        "word": class_ranges(r"\w", everything),
    }


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    document = json.loads(source.read_text(encoding="utf-8"))
    harness.write_json(target, build(document))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
