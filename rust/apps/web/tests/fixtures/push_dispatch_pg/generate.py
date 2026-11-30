"""日次の Web Push の配信と起動時のテストの基準（expected.json）を、空の Postgres・偽物の Push サービス・本物の
webapp/app.py から作る（W3-8）。Rust の src/webpush/dispatch.rs・store.rs を、tests/push_dispatch_pg_golden.rs が
同じ表・同じ偽物で突き合わせる。

対象は dispatch_top_delta_notification（日次の配信。前日差の上位・配る時刻・枠の取り合い・届かない購読の削除・
書き込みが落ちたときの後始末）と _run_startup_test_jobs（起動時のテスト。STARTUP_TEST_* とコンテナの中か）。

鍵はどれもテスト用（cases.json の test_keys。VAPID は RFC 6979 の A.2.5 の鍵、購読の鍵は RFC 8291 の 5. の例の
受け手の鍵。本番では使わない）。送り先は道具の中に立てた偽物の Push サービスだけ（../fake_push_service.py）。

手順:

1. 本物の webapp.db.init_db で表を作る（Alembic の移行を head まで）。notification_dispatch の形を書く
2. 例ごとに: reset の文で表を空にし、setup の文で値段と購読を入れる（$server は偽物の口の URL、$p256dh と
   $auth は購読のテスト用の鍵）。例の env（STARTUP_TEST_*・PUSH_NOTIFY_*）を入れて webapp.app を読み直し、VAPID の
   設定（enabled・disabled・broken）・時計（now）・コンテナの中か（in_container）・0 時の仕事（呼び出しを控える
   記録係）を差し替える
3. steps を順に回す: dispatch（enforce）・startup_tests・sql（文を流し、最新の値段のキャッシュを空にする）
4. step ごとに、答え（例外の型）・偽物に届いた要求（場所・TTL・Content-Encoding・受け手の鍵で戻した本文）・0 時の
   仕事の呼び出し・そのあとの notification_dispatch と push_subscription を書く（$server に戻して）

作り直すとき（本番と同じ依存 requirements.txt と、空の Postgres。CI の「基準」が tools/fixtures/regen.py から回す。
regen.py が USER_STATE_POSTGRES_DSN に新しいデータベースを入れる。ここでは、それを POSTGRES_DSN として Web に渡す）:

    USER_STATE_POSTGRES_DSN=postgresql+asyncpg://… python rust/apps/web/tests/fixtures/push_dispatch_pg/generate.py
"""

import asyncio
import importlib
import json
import os
import sys
from datetime import datetime
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import fake_push_service as fake  # noqa: E402
import vapid_test_keys as vapid_keys  # noqa: E402
import web_harness as harness  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/web/tests/fixtures/push_dispatch_pg/generate.py"
# 例の始めに流す文（Rust のテストも同じ文を流す）。
RESET_SQL = [
    "DROP TRIGGER IF EXISTS fixture_refuse_update ON notification_dispatch",
    "TRUNCATE metal_price_daily, push_subscription, notification_dispatch RESTART IDENTITY",
]
# 表の形（Rust のテストも同じ文で、自分の作った表を読む）。
COLUMNS_SQL = (
    "SELECT column_name::text, data_type::text, character_maximum_length::int, numeric_precision::int, "
    "numeric_scale::int, is_nullable::text FROM information_schema.columns "
    "WHERE table_schema = current_schema() AND table_name = 'notification_dispatch' ORDER BY ordinal_position"
)
# step のあとに読む表（Rust のテストも同じ文）。
DISPATCH_SQL = (
    "SELECT id::int8, notification_type::text, to_char(snapshot_date, 'YYYY-MM-DD'), detail::text "
    "FROM notification_dispatch ORDER BY id"
)
SUBSCRIPTION_SQL = "SELECT id::int8, endpoint::text FROM push_subscription ORDER BY id"
# step の種類と、例の env に書いてよい環境変数の頭。
KINDS = ("dispatch", "startup_tests", "sql")
ENV_PREFIXES = ("STARTUP_TEST_", "PUSH_NOTIFY_")
VAPID_SPECS = ("enabled", "disabled", "broken")
# broken の秘密鍵（base64 として読めない文字。どの購読への送信も「想定外」で失敗する）。
BROKEN_PRIVATE_KEY = "not-a-key"


def database_url() -> str:
    """基準を作る Postgres の接続先（regen.py が USER_STATE_POSTGRES_DSN に空のデータベースを入れる）。"""
    url = os.environ.get("USER_STATE_POSTGRES_DSN")
    if not url:
        raise SystemExit("USER_STATE_POSTGRES_DSN が無い（空の Postgres が要る。tools/fixtures/regen.py が入れる）")
    return url


def expand_case(case: dict[str, Any], library: dict[str, str]) -> dict[str, Any]:
    """setup と sql の {"$ref": 名前} を library の文に開く（基準には開いた文を書く）。"""

    def opened(item: Any) -> str:
        """文か $ref の文。"""
        if isinstance(item, dict) and set(item) == {"$ref"}:
            return library[item["$ref"]]
        return str(item)

    steps = []
    for step in case["steps"]:
        steps.append({**step, "sql": opened(step["sql"])} if "sql" in step else dict(step))
    return {**case, "setup": [opened(item) for item in case.get("setup", [])], "steps": steps}


def check_document(document: dict[str, Any]) -> None:
    """例の名前が重ならず、env・vapid・step の形が決まりどおりであること。"""
    names = [case["name"] for case in document["cases"]]
    duplicated = sorted({name for name in names if names.count(name) > 1})
    if duplicated:
        raise SystemExit(f"例の名前が重なっている: {', '.join(duplicated)}")
    for case in document["cases"]:
        name = case["name"]
        if case.get("vapid", "enabled") not in VAPID_SPECS:
            raise SystemExit(f"{name}: vapid は {VAPID_SPECS} のどれか")
        for key in case.get("env", {}):
            if not key.startswith(ENV_PREFIXES):
                raise SystemExit(f"{name}: env に書けるのは {ENV_PREFIXES} で始まる名前だけ（{key}）")
        if not case["steps"]:
            raise SystemExit(f"{name}: steps が無い")
        for step in case["steps"]:
            kinds = [kind for kind in KINDS if kind in step]
            if len(kinds) != 1:
                raise SystemExit(f"{name}: step は {KINDS} のどれか 1 つを書く（{kinds}）")


def load_keys(test_keys: dict[str, str]) -> SimpleNamespace:
    """テスト用の鍵を読む（受け手の秘密鍵と公開鍵が合っていなければ止まる）。"""
    vapid = vapid_keys.private_key(test_keys["vapid"])
    receiver = fake.scalar_key(fake.b64url_decode(test_keys["receiver_private"]))
    if fake.b64url_encode(vapid_keys.public_point(receiver)) != test_keys["receiver_public"]:
        raise SystemExit("test_keys の receiver_private と receiver_public が合っていない")
    return SimpleNamespace(
        vapid_raw=vapid_keys.b64url(vapid_keys.raw_scalar(vapid)),
        vapid_public=vapid_keys.b64url(vapid_keys.public_point(vapid)),
        receiver=receiver,
        receiver_public=test_keys["receiver_public"],
        auth=test_keys["auth"],
    )


def with_marks(sql: str, service: fake.FakePushService, keys: SimpleNamespace) -> str:
    """文の印（$server・$p256dh・$auth）を、いまの値に置き換える。"""
    marked = sql.replace("$server", service.base).replace("$p256dh", keys.receiver_public)
    return marked.replace("$auth", keys.auth)


async def execute_all(engine: Any, statements: list[str]) -> None:
    """文を順に流して commit する。"""
    from sqlalchemy import text

    async with engine.begin() as conn:
        for statement in statements:
            await conn.execute(text(statement))


async def read_tables(engine: Any, service: fake.FakePushService) -> dict[str, Any]:
    """2 つの表の中身（送り先は $server に戻す）。"""
    from sqlalchemy import text

    async with engine.connect() as conn:
        dispatches = [list(row) for row in (await conn.execute(text(DISPATCH_SQL))).all()]
        subscriptions = [
            [row[0], str(row[1]).replace(service.base, "$server")]
            for row in (await conn.execute(text(SUBSCRIPTION_SQL))).all()
        ]
    return {"dispatches": dispatches, "subscriptions": subscriptions}


def record_request(request: dict[str, Any], keys: SimpleNamespace) -> dict[str, Any]:
    """偽物に届いた要求を、基準に書く形にする（本文は受け手の鍵で平文に戻す）。"""
    import http_ece

    headers = dict(request["headers"])
    body: bytes = request["body"]
    payload = ""
    if body:
        auth = fake.pywebpush_key_bytes(keys.auth)
        payload = http_ece.decrypt(body, private_key=keys.receiver, auth_secret=auth, version="aes128gcm").decode()
    return {
        "target": request["target"],
        "ttl": headers.get("ttl"),
        "content_encoding": headers.get("content-encoding"),
        "payload": payload,
    }


def vapid_config(spec: str, keys: SimpleNamespace, document: dict[str, Any]) -> Any:
    """例の vapid（enabled・disabled・broken）の VapidConfig（鍵はテスト用）。"""
    from webapp.vapid_service import DEFAULT_VAPID_SUBJECT, VapidConfig

    if spec == "disabled":
        return VapidConfig(public_key=None, private_key=None, subject=DEFAULT_VAPID_SUBJECT)
    private = keys.vapid_raw if spec == "enabled" else BROKEN_PRIVATE_KEY
    return VapidConfig(public_key=keys.vapid_public, private_key=private, subject=document["subject"])


async def run_steps(
    web: Any,
    db: Any,
    case: dict[str, Any],
    service: fake.FakePushService,
    keys: SimpleNamespace,
    calls: list[list[bool]],
) -> list[dict[str, Any]]:
    """例の steps を順に回し、step ごとの答え・要求・呼び出し・表を返す。"""
    results = []
    for step in case["steps"]:
        recorded = dict(step)
        if "sql" in step:
            await execute_all(db.engine, [with_marks(step["sql"], service, keys)])
            web.latest_prices_cache._data.clear()
        else:
            try:
                if "dispatch" in step:
                    enforce = bool(step["dispatch"].get("enforce", False))
                    await web.dispatch_top_delta_notification(enforce_schedule_time=enforce)
                else:
                    await web._run_startup_test_jobs()
                recorded["result"] = {"ok": True}
            except Exception as error:
                recorded["result"] = {"raised": type(error).__name__}
        recorded["requests"] = [record_request(request, keys) for request in service.take()]
        recorded["calls"] = list(calls)
        calls.clear()
        recorded.update(await read_tables(db.engine, service))
        results.append(recorded)
    return results


async def run_case(
    document: dict[str, Any], case: dict[str, Any], service: fake.FakePushService, keys: SimpleNamespace
) -> dict[str, Any]:
    """例を 1 つ回す（env を入れて webapp.app を読み直し、差し替えてから steps を回す）。"""
    from webapp import db, push_service

    env = case.get("env", {})
    previous = {name: os.environ.get(name) for name in env}
    os.environ.update(env)
    try:
        web = importlib.reload(sys.modules[harness.WEB_MODULE])
        await execute_all(db.engine, RESET_SQL + [with_marks(sql, service, keys) for sql in case["setup"]])
        service.take()
        service.replies = dict(case.get("replies", {}))
        push_service._cached_config = vapid_config(case.get("vapid", "enabled"), keys, document)
        calls: list[list[bool]] = []

        async def collect_daily_data(
            *, force_snapshot_refresh: bool = False, force_forecast_refresh: bool = False
        ) -> None:
            """0 時の仕事の記録係（呼ばれた引数を控える）。"""
            calls.append([force_snapshot_refresh, force_forecast_refresh])

        in_container = bool(case.get("in_container", False))
        now = datetime.fromisoformat(case.get("now", document["now"]))
        with (
            harness.frozen_clock(now, (harness.WEB_MODULE,)),
            patch.object(web, "collect_daily_data", collect_daily_data),
            patch.object(web, "_running_in_container", lambda: in_container),
        ):
            steps = await run_steps(web, db, case, service, keys, calls)
    finally:
        for name, value in previous.items():
            if value is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = value
    recorded = {key: case[key] for key in case if key != "steps"}
    recorded["steps"] = steps
    return recorded


async def run(document: dict[str, Any], keys: SimpleNamespace) -> dict[str, Any]:
    """表を作り、形を読み、偽物の Push サービスを立てて、例を順に回す。"""
    from sqlalchemy import text
    from webapp import db

    importlib.import_module(harness.WEB_MODULE)
    await db.init_db()
    async with db.engine.connect() as conn:
        columns = [list(row) for row in (await conn.execute(text(COLUMNS_SQL))).all()]
    service = fake.FakePushService()
    await service.start()
    cases = []
    for case in document["cases"]:
        cases.append(await run_case(document, case, service, keys))
    await service.stop()
    await db.close_db()
    return {"columns": columns, "cases": cases}


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る（webapp は import のときに環境変数を読むので、先に入れる）。"""
    url = database_url()
    check_document(document)
    library = document.get("library", {})
    opened = {**document, "cases": [expand_case(case, library) for case in document["cases"]]}
    env = harness.prepare_environment({})
    os.environ["POSTGRES_DSN"] = url
    keys = load_keys(document["test_keys"])
    data = asyncio.run(run(opened, keys))
    return {
        "generated_by": GENERATED_BY,
        "note": document["note"],
        "env": dict(sorted(env.items())),
        "now": document["now"],
        "subject": document["subject"],
        "test_keys": document["test_keys"],
        "reset": RESET_SQL,
        **data,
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
