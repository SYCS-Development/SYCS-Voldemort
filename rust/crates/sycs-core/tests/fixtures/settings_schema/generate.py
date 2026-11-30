"""ギルドごとの設定の 2 つの表（bot_settings_guild・bot_settings_state）の基準（expected.json）を作る。

R2-schema。Python を破棄するので、設定の表を作る役を Rust（rust/crates/sycs-core/src/settings.rs の
ensure_tables。SettingsCache の始めに呼ぶ）へ移した。Rust が空の DB に作る表と、空の表から始めたときの
最初の行・読み書きが、本物の Python（services/settings_store.py の _postgres が組む
services/settings_pg.PostgresSettings。表を作る〔metadata.create_all〕→ 空なら取り込む〔settings.json が
無いので空から始める〕→ 読む）と同じことを、rust/crates/sycs-core/tests/settings_schema_golden.rs が比べる。

手順:

1. SETTINGS_BACKEND=postgres・SETTINGS_DIR=空の一時ディレクトリ（settings.json が無い）で settings_store を
   読み込み、本物の置き場の snapshot を待つ（Bot と管理画面の起動と同じ: 表を作る → 空から始める → 読む）
2. 例の文書（cases.json）の queries（表・列・索引・制約・シーケンス。どの列も ::text）と rows（版の行・
   ギルドの行）を流して書く。手元の設定（版番号・guilds 以外の鍵・guilds）も書く
3. 例の write を、本物の update_guild_settings で書き、もう一度 rows と版番号を書く（ギルドの行は、押された
   「最後に触られた時刻」を除いて書く。時刻が押されたかどうかは書く）
4. 取り込み元の記録（Python は「<SETTINGS_DIR>/settings.json（無かったので空から始めた）」）は、一時
   ディレクトリを <SETTINGS_DIR> に置き換えて、参考に書く（Rust は settings.json を読まないので文が違う。比べない）

作り直すとき（本番と同じ依存 requirements.txt と、空の Postgres。CI の「基準」が tools/fixtures/regen.py
から回す。regen.py が USER_STATE_POSTGRES_DSN に新しいデータベース〔postgresql+asyncpg://…〕を入れる）:

    python rust/crates/sycs-core/tests/fixtures/settings_schema/generate.py
"""

import asyncio
import copy
import json
import os
import sys
import tempfile
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]
CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/crates/sycs-core/tests/fixtures/settings_schema/generate.py"
# 例の文書の queries に書く文の名前（表の形。どれも 1 列目が表の名前）と、rows に書く文の名前（表の中身）。
QUERY_KINDS = ("tables", "columns", "indexes", "constraints", "sequences")
ROW_KINDS = ("state", "guilds")
# 取り込み元の記録の中の一時ディレクトリを置き換える印。
SETTINGS_DIR_MARK = "<SETTINGS_DIR>"
# 取り込み元の記録（Python が書いた文。参考に残す）。
LABEL_SQL = "SELECT imported_from FROM bot_settings_state WHERE id = 1"


def database_url() -> str:
    """基準を作る Postgres の接続先（regen.py が USER_STATE_POSTGRES_DSN に空のデータベースを入れる）。"""
    url = os.environ.get("USER_STATE_POSTGRES_DSN")
    if not url:
        raise SystemExit("USER_STATE_POSTGRES_DSN が無い（空の Postgres が要る。tools/fixtures/regen.py が入れる）")
    return url


def has_null(value: Any) -> bool:
    """入れ子のどこかに None があるか（設定は null を保存しないので、書く値に入れると比べられない）。"""
    if value is None:
        return True
    if isinstance(value, dict):
        return any(has_null(item) for item in value.values())
    if isinstance(value, list):
        return any(has_null(item) for item in value)
    return False


def check_document(document: dict[str, Any]) -> None:
    """例の文書の形を確かめる（queries は 5 つ・rows は 2 つの SELECT、write はギルドと null の無い書く値）。"""
    queries = document.get("queries")
    if not isinstance(queries, dict) or sorted(queries) != sorted(QUERY_KINDS):
        raise SystemExit(f"queries には {', '.join(QUERY_KINDS)} の 5 つを書く")
    rows = document.get("rows")
    if not isinstance(rows, dict) or sorted(rows) != sorted(ROW_KINDS):
        raise SystemExit(f"rows には {', '.join(ROW_KINDS)} の 2 つを書く")
    for name, sql in [*queries.items(), *rows.items()]:
        if not isinstance(sql, str) or not sql.startswith("SELECT "):
            raise SystemExit(f"{name} は SELECT の文にする")
    write = document.get("write")
    if not isinstance(write, dict) or not str(write.get("guild_id", "")).isdigit():
        raise SystemExit("write.guild_id は数字の文字列にする")
    updates = write.get("updates")
    if not isinstance(updates, dict) or not updates or has_null(updates):
        raise SystemExit("write.updates は、null の無い空でない辞書にする")


def normalize_label(label: Any, settings_dir: str) -> Any:
    """取り込み元の記録の中の一時ディレクトリを印に置き換える（無ければ None のまま）。"""
    return None if label is None else str(label).replace(settings_dir, SETTINGS_DIR_MARK)


def snapshot_of(data: dict[str, Any], version: int) -> dict[str, Any]:
    """Python の置き場の手元（版番号・guilds 以外の鍵・guilds）を、比べる形に写す。"""
    return {
        "version": version,
        "root": {key: copy.deepcopy(value) for key, value in data.items() if key != "guilds"},
        "guilds": copy.deepcopy(data.get("guilds", {})),
    }


async def read_rows(conn: Any, sql: str) -> list[list[Any]]:
    """文を流し、行をリストで返す（どの列も文字か None）。"""
    return [list(row) for row in (await conn.exec_driver_sql(sql)).all()]


async def _collect(document: dict[str, Any], store_module: Any, engine: Any, settings_dir: str) -> dict[str, Any]:
    """表の形と空から始めた行を読み、例の write を本物の update_guild_settings で書いて、もう一度読む。"""
    async with engine.connect() as conn:
        shape = {name: await read_rows(conn, sql) for name, sql in document["queries"].items()}
        started = {name: await read_rows(conn, sql) for name, sql in document["rows"].items()}
        label = (await conn.exec_driver_sql(LABEL_SQL)).scalar()
    write = document["write"]
    # 同期の書き込みは、設定の専用ループの外のスレッドから呼ぶ決まり（settings_store.awrite と同じ）。
    updates = copy.deepcopy(write["updates"])
    await asyncio.to_thread(store_module.update_guild_settings, int(write["guild_id"]), updates)
    async with engine.connect() as conn:
        written = {name: await read_rows(conn, sql) for name, sql in document["rows"].items()}
    await engine.dispose()
    return {
        "shape": shape,
        "started": started,
        "written": written,
        "python_imported_from": normalize_label(label, settings_dir),
    }


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書から基準の中身を作る（環境変数は、モジュールを読み込む前に入れる）。"""
    url = database_url()
    check_document(document)
    with tempfile.TemporaryDirectory(prefix="settings-schema-") as settings_dir:
        # settings_store と user_state_db は、import のときに環境変数を読む。
        os.environ.update(
            {"USER_STATE_POSTGRES_DSN": url, "SETTINGS_BACKEND": "postgres", "SETTINGS_DIR": settings_dir}
        )
        if str(ROOT) not in sys.path:
            sys.path.insert(0, str(ROOT))
        from services import settings_store, user_state_db

        store = settings_store._postgres()
        try:
            started_snapshot = snapshot_of(store.snapshot(), store.version())
            collected = asyncio.run(_collect(document, settings_store, user_state_db.engine, settings_dir))
            written_version = store.version()
        finally:
            store.close()
    return {
        "generated_by": GENERATED_BY,
        "queries": document["queries"],
        "rows": document["rows"],
        "write": document["write"],
        "started_snapshot": started_snapshot,
        "written_version": written_version,
        **collected,
    }


def write_json(path: Path, data: Any) -> None:
    """基準を書き出す（UTF-8・LF・字下げ 1・末尾に改行。Web の道具の web_harness.write_json と同じ書き方）。"""
    path.write_text(json.dumps(data, ensure_ascii=False, indent=1) + "\n", encoding="utf-8", newline="\n")


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    document = json.loads(source.read_text(encoding="utf-8"))
    write_json(target, build(document))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
