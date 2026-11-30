"""開発者パネルのうち中で済むもの（A8）の基準（expected.json）を、本物の Python と偽物の Discord で作る。

Rust の管理画面（rust/apps/admin）の tests/dev_local_golden.rs が読む。本物の管理画面（webapp_admin/app.py の app）を
starlette の TestClient で回す（層は全部本物。apps_read/generate.py と同じ）。

経路: GET /admin/api/dev/overview・/logs・/settings/{guild_id}、POST /settings/{guild_id}/import・/signal/{task}・
/test-notify/{kind}・/earthquake-replay・/cache/purge、DELETE /cache/{token}（とその 303・403・404・405・307・400・
413・422・429・500・503）。

置き場（どれも本物を使い捨ての場所に向ける）:

- Discord の API（webapp_admin/api/dev.py の _DISCORD_API）は ../fake_discord.py の偽物。Bot のトークン
  （dev.DISCORD_BOT_TOKEN）は例の bot_token（null なら無い）
- Bot への依頼（services.dev_signals）は本物のモジュールを使い捨ての SQLite に向ける（tests/sqlite_session.py。
  tests/test_dev_signals.py と同じ）。用途ごとに畳む・サーバーごとに分ける・待っている用途の並べ方が本物のまま回る。
  要求ごとに表の行（id・task・dedupe_key・payload）を書く。例の signals に {"write": "fail"}・{"pending": "fail"}
  と書くと、その関数がデータベースの失敗（sqlalchemy の OperationalError）を投げる
- 設定は本物の services.settings_pg.PostgresSettings を SQLite に向けて使う（apps_write/generate.py と同じ。取り込みの
  書き換えの規則・触られた時刻〔文書の stamp に止める〕・版番号が本物のまま回る）。要求ごとに、書いたあとの設定・
  版番号・その要求で書き換えを呼んだ回数ぶんの「書いたあとの版番号」を書く
- ログの置き場（dev._LOG_DIR）と DJAudio のキャッシュの置き場（DJAUDIO_CACHE_DIR）は、決まった場所（FIXED_ROOT の下）に
  例ごとに作り直す。答えにログのパスが出るので、Rust のテストもログは同じ場所を使う。キャッシュは要求ごとに、
  置き場に残った名前を書く
- 環境変数の一覧（_env_rows）が読む環境変数は、import の前に全部消して、文書の import_env だけを入れる（CI の
  環境変数が基準に混ざらないように）。例の env は要求のあいだだけ入れる（null は消す）。config.py の値は import の
  ときの import_env から決まる（Rust のテストも同じ分け方で作る）

例（cases.json）に書けるもの: settings（$ref が使える。{"$raise": …} なら読み込めない置き場）・signals・cache・
logs（ファイルの並び）・env・bot_token・dev_user_id・discord（偽物の答え方）・steps。ファイルは
{"name", "chunks": [{"text": 文字 | "json": 値 | "hex": 16 進, "times": 回数}…] | "size": 大きさ | "dir": true,
"mtime": いまからの秒}。要求（steps）は method・target・session・csrf（真ならセッションの印を X-CSRFToken に）・
headers・json（{"$repeat": 文字, "times": 回数}・{"$concat": [文字…]} が使える）・body・at（文書の now からの秒）・
discord・repeat（同じ要求を何回送るか）・expect_status（道具の確かめ）。

2 回作ってバイトまで同じにするために決めてあること（apps_read・apps_write と同じものに加えて）:

- dev と services.djaudio_cache の datetime.now は、その要求の時刻（now + at）に止める（依頼の created_at・キャッシュの
  期限切れ）
- ファイルの更新時刻は例の mtime（整数の秒）に決める。同じ時刻のファイルは置かない（Python の並びはディレクトリを
  読んだ順になるため）
- 本文の大きい要求（上限を超える設定の取り込み）は、同じバイトの長い並びを [16 進, 回数] にまとめて書く

作り直すとき（本番と同じ依存 requirements.txt で。CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/admin/tests/fixtures/dev_local/generate.py

**`from __future__ import annotations` を書かないこと**（FastAPI が注釈を引けなくなる。errors/generate.py の説明）。
"""

import ast
import copy
import json
import os
import secrets
import shutil
import sys
import time
import types
from contextlib import ExitStack, contextmanager
from datetime import datetime
from pathlib import Path
from typing import Any, Iterator
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import admin_harness as harness  # noqa: E402
import fake_discord  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/admin/tests/fixtures/dev_local/generate.py"
TOKEN_BASE = 0xA8000000
ID_BASE = 0xA8100000
STATIC_ROOT = Path("/nonexistent-admin-fixture-static")
# 決まった置き場（モジュールの説明）。作り直すたびに消して作る（前の心拍が残っていると停止のインシデントが出る）。
FIXED_ROOT = Path("/tmp/sycs-admin-a8-dev-local")
SETTINGS_DIR = FIXED_ROOT / "settings"
CACHE_DIR = FIXED_ROOT / "cache"
LOG_DIR = FIXED_ROOT / "logs"
# 本文をまとめて書く、同じバイトの並びの長さの下限（これより短い並びは 16 進のまま書く）。
RUN_MIN = 64


class Sequence:
    """例ごとに決まる CSRF の印・インシデントの ID の並び。"""

    def __init__(self) -> None:
        """1 つ目から数える。"""
        self.tokens = 0
        self.ids = 0

    def token_hex(self, nbytes: int = 32) -> str:
        """secrets.token_hex の代わり（長さは見ない）。"""
        self.tokens += 1
        return f"{TOKEN_BASE + self.tokens:064x}"

    def uuid4(self) -> Any:
        """uuid.uuid4 の代わり（hex だけ使う）。"""
        self.ids += 1
        return types.SimpleNamespace(hex=f"{ID_BASE + self.ids:032x}")


class Clock:
    """time モジュールの代わり（time() は決めた時刻。sleep は本物）。"""

    def __init__(self, now: float) -> None:
        """いまの時刻を決める。"""
        self.now = now

    def time(self) -> float:
        """time.time の代わり。"""
        return self.now

    def sleep(self, seconds: float) -> None:
        """time.sleep（監視の巡回のスレッドが使う）。"""
        time.sleep(seconds)


def clock_datetime(clock: Clock) -> Any:
    """dev・djaudio_cache の datetime の代わり（now だけを、その要求の時刻にする）。"""

    class ClockDatetime(datetime):
        """datetime.now(timezone.utc) が、その要求の時刻を返す。"""

        @classmethod
        def now(cls, tz: Any = None) -> Any:
            """要求の時刻（clock.now）。"""
            return datetime.fromtimestamp(clock.now, tz)

    return ClockDatetime


def frozen_datetime(stamp: str) -> Any:
    """settings_store.datetime の代わり（now だけ。触られた時刻を stamp に止める）。"""
    fixed = datetime.fromisoformat(stamp)

    class FrozenDatetime:
        """datetime.now(timezone.utc) がいつも同じ時刻を返す。"""

        @staticmethod
        def now(tz: Any = None) -> datetime:
            """決めた時刻。"""
            return fixed

    return FrozenDatetime


class FailingStore:
    """読み込めない置き場（読むたび・書くたびに SettingsNotLoaded）。"""

    def __init__(self, message: str) -> None:
        """投げる文を決める。"""
        self.message = message

    def snapshot(self) -> Any:
        """読む（いつも失敗）。"""
        from services.settings_pg import SettingsNotLoaded

        raise SettingsNotLoaded(self.message)

    def transact(self, fn: Any) -> Any:
        """書く（いつも失敗）。"""
        from services.settings_pg import SettingsNotLoaded

        raise SettingsNotLoaded(self.message)

    def version(self) -> int:
        """版番号（読めないので 0）。"""
        return 0

    def close(self) -> None:
        """止めるものは無い。"""


class Store:
    """例の設定の置き場（本物の PostgresSettings を SQLite に向けたもの）と、書き換えを呼んだ回数の控え。"""

    def __init__(self, spec: Any, library: dict[str, Any]) -> None:
        """置き場を作り、例の設定を取り込んで読み込みが済むまで待つ（読み込めない例は FailingStore）。"""
        self.engine: Any = None
        self.writes: list[int] = []
        legacy = harness.decode(spec, library)
        if isinstance(legacy, dict) and "$raise" in legacy:
            self.inner: Any = FailingStore(str(legacy.get("message", "")))
            return
        from sqlalchemy.orm import sessionmaker

        from services import settings_pg
        from tests.sqlite_session import FakeAsyncSession, sqlite_engine

        engine = sqlite_engine()
        maker = sessionmaker(bind=engine, expire_on_commit=False)

        async def create_tables() -> None:
            """本番と同じく checkfirst で表を作る。"""
            settings_pg.metadata.create_all(engine, checkfirst=True)

        def load_legacy() -> tuple[dict[str, Any], str]:
            """取り込み元（例の設定の写し）。"""
            return copy.deepcopy(legacy), "fixture"

        def session_factory() -> Any:
            """SQLite の同期の Session に await できる皮を被せたもの。"""
            return FakeAsyncSession(maker())

        self.engine = engine
        self.inner = settings_pg.PostgresSettings(
            session_factory=session_factory,
            create_tables=create_tables,
            load_legacy=load_legacy,
            dialect="sqlite",
            listen_dsn=None,
            poll_seconds=3600.0,
            write_timeout=10.0,
            load_timeout=30.0,
        )
        self.inner.snapshot()

    def snapshot(self) -> Any:
        """読む（settings_store._load_all が呼ぶ。本物の snapshot）。"""
        return self.inner.snapshot()

    def version(self) -> int:
        """手元の版番号。"""
        return int(self.inner.version())

    def transact(self, fn: Any) -> Any:
        """書く（本物の transact）。書いたあとの版番号を控える（失敗しても控える）。"""
        try:
            return self.inner.transact(fn)
        finally:
            self.writes.append(self.inner.version())

    def take_writes(self) -> list[int]:
        """控えた版番号（控えは空にする）。"""
        writes, self.writes = self.writes, []
        return writes

    def guilds(self) -> Any:
        """いまの手元の設定のギルド（鍵の順。中は鍵の並びのまま）。読み込めなければ None。"""
        if isinstance(self.inner, FailingStore):
            return None
        guilds = self.inner.snapshot()["guilds"]
        return harness.encode({key: guilds[key] for key in sorted(guilds)})

    def close(self) -> None:
        """置き場と SQLite を止める。"""
        self.inner.close()
        if self.engine is not None:
            self.engine.dispose()


def failing_signal(name: str) -> Any:
    """services.dev_signals の write・pending の代わり（データベースに届かない。sqlalchemy の OperationalError）。"""

    async def fail(*args: Any, **kwargs: Any) -> Any:
        """いつも OperationalError を投げる。"""
        from sqlalchemy.exc import OperationalError

        raise OperationalError(f"dev_signals.{name}", {}, ConnectionRefusedError("偽物: つながらない"))

    return fail


class Signals:
    """例の Bot への依頼の置き場（本物の services.dev_signals を使い捨ての SQLite に向けたもの）。"""

    def __init__(self, spec: dict[str, Any]) -> None:
        """空の SQLite を作り、差し替えを用意する（表は作らない。本番と同じく最初に使ったときに作る）。"""
        from sqlalchemy.orm import sessionmaker

        from services import dev_signals
        from tests.sqlite_session import FakeAsyncSession, sqlite_engine

        engine = sqlite_engine()
        maker = sessionmaker(bind=engine, expire_on_commit=False)

        async def create_table() -> None:
            """本番の _create_table と同じく、checkfirst で表を作る。"""
            dev_signals.metadata.create_all(engine, checkfirst=True)

        def session() -> Any:
            """SQLite の同期の Session に await できる皮を被せたもの。"""
            return FakeAsyncSession(maker())

        self.engine = engine
        self.patches: list[Any] = [
            patch.object(dev_signals, "_session", session),
            patch.object(dev_signals, "_create_table", create_table),
            patch.object(dev_signals, "_initialized", False),
            patch.object(dev_signals, "_init_lock", None),
        ]
        for name in ("write", "pending"):
            if spec.get(name) == "fail":
                self.patches.append(patch.object(dev_signals, name, failing_signal(name)))

    def rows(self) -> list[list[Any]]:
        """表のいまの行（id の順。表がまだ無ければ空）。"""
        from sqlalchemy import inspect, text

        if not inspect(self.engine).has_table("dev_signal"):
            return []
        with self.engine.connect() as conn:
            found = conn.execute(text("SELECT id, task, dedupe_key, payload FROM dev_signal ORDER BY id"))
            return [[int(row[0]), str(row[1]), row[2], str(row[3])] for row in found]

    def close(self) -> None:
        """SQLite を止める。"""
        self.engine.dispose()


def env_keys() -> list[str]:
    """_env_rows が読む環境変数（_ENV_DISPLAY の鍵と _ENV_ALIASES の別名）。dev.py を import せずにソースから取る。"""
    tree = ast.parse((harness.ROOT / "webapp_admin" / "api" / "dev.py").read_text(encoding="utf-8"))
    keys: list[str] = []
    for node in tree.body:
        if not (isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name) and node.value is not None):
            continue
        if node.target.id == "_ENV_DISPLAY":
            keys += [str(item[0]) for item in ast.literal_eval(node.value)]
        elif node.target.id == "_ENV_ALIASES":
            for aliases in ast.literal_eval(node.value).values():
                keys += [str(alias) for alias in aliases]
    if not keys:
        raise SystemExit("dev.py の _ENV_DISPLAY が読めない")
    return keys


def chunk_bytes(chunk: dict[str, Any]) -> bytes:
    """ファイルの中身の 1 つ（text は UTF-8、json は json.dumps(ensure_ascii=False)、hex はそのバイト）。"""
    if "hex" in chunk:
        return bytes.fromhex(str(chunk["hex"]))
    if "json" in chunk:
        return json.dumps(chunk["json"], ensure_ascii=False).encode("utf-8")
    return str(chunk["text"]).encode("utf-8")


def write_files(folder: Path, files: list[dict[str, Any]], now: float) -> list[dict[str, Any]]:
    """例のファイルを置き場に作り直し、基準に書く形（名前・[16 進, 回数] の並びか大きさ・更新時刻）を返す。"""
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir(parents=True)
    written: list[dict[str, Any]] = []
    for spec in files:
        path = folder / str(spec["name"])
        record: dict[str, Any] = {"name": spec["name"]}
        if spec.get("dir"):
            path.mkdir()
            written.append({**record, "dir": True})
            continue
        if "size" in spec:
            with path.open("wb") as handle:
                handle.truncate(int(spec["size"]))
            record["size"] = int(spec["size"])
        else:
            runs = [[chunk_bytes(chunk).hex(), int(chunk.get("times", 1))] for chunk in spec["chunks"]]
            path.write_bytes(b"".join(bytes.fromhex(piece) * times for piece, times in runs))
            record["runs"] = runs
        if "mtime" in spec:
            seconds = int(now) + int(spec["mtime"])
            os.utime(path, ns=(seconds * 10**9, seconds * 10**9))
            record["mtime"] = seconds
        written.append(record)
    return written


def listing(folder: Path) -> list[str]:
    """置き場にいまある名前（名前の順）。"""
    return sorted(path.name for path in folder.iterdir()) if folder.exists() else []


def body_runs(content: bytes) -> list[list[Any]]:
    """要求の本文を [16 進, 回数] の並びにする（同じバイトが RUN_MIN 以上続くところだけまとめる）。"""
    runs: list[list[Any]] = []
    literal = bytearray()
    i = 0
    while i < len(content):
        j = i
        while j < len(content) and content[j] == content[i]:
            j += 1
        if j - i >= RUN_MIN:
            if literal:
                runs.append([literal.hex(), 1])
                literal = bytearray()
            runs.append([content[i : i + 1].hex(), j - i])
        else:
            literal += content[i:j]
        i = j
    if literal:
        runs.append([literal.hex(), 1])
    return runs


def expanded(value: Any) -> Any:
    """本文の印を開く（{"$repeat": 文字, "times": 回数}・{"$concat": [文字…]}。並びと辞書の中も）。"""
    if isinstance(value, dict):
        if set(value) == {"$repeat", "times"}:
            return str(value["$repeat"]) * int(value["times"])
        if set(value) == {"$concat"}:
            return "".join(str(expanded(part)) for part in value["$concat"])
        return {key: expanded(item) for key, item in value.items()}
    if isinstance(value, list):
        return [expanded(item) for item in value]
    return value


@contextmanager
def environment(spec: dict[str, Any]) -> Iterator[None]:
    """例の env を、そのあいだだけ入れる（null の鍵は消す）。終わったら元に戻す。"""
    saved = {key: os.environ.get(key) for key in spec}
    try:
        for key, value in spec.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = str(value)
        yield
    finally:
        for key, old in saved.items():
            if old is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = old


def wait_for_monitor_startup(timeout: float = 30.0) -> None:
    """監視のスレッドが起動のときの処理（心拍を書く）を済ませるまで待つ（例の途中で書かれないように）。"""
    heartbeat = Path(os.environ["SETTINGS_DIR"]) / "admin_monitor" / "heartbeat.json"
    deadline = time.monotonic() + timeout
    while not heartbeat.exists():
        if time.monotonic() > deadline:
            raise SystemExit("監視のスレッドが心拍を書かない")
        time.sleep(0.05)


def _patches(case: dict[str, Any], document: dict[str, Any], fakes: Any, state: dict[str, Any]) -> list[Any]:
    """例のあいだ差し替えるもの（行き先・置き場・時刻・乱数・static・DEV_USER_ID・環境変数）。"""
    from itsdangerous import TimestampSigner

    import services.djaudio_cache as djaudio_cache
    import services.settings_store as settings_store
    from webapp_admin import metrics, security, templating
    from webapp_admin.api import dev

    clock: Clock = state["clock"]
    sequence: Sequence = state["sequence"]

    def signer_time(self: Any) -> int:
        """署名の時計（その要求の時刻の整数部）。"""
        return int(clock.now)

    moments = clock_datetime(clock)
    security_secrets = types.SimpleNamespace(token_hex=sequence.token_hex, compare_digest=secrets.compare_digest)
    targets = [
        (dev, "_DISCORD_API", fakes.api_base),
        (dev, "DISCORD_BOT_TOKEN", case.get("bot_token", document["discord"]["bot_token"])),
        (dev, "_LOG_DIR", LOG_DIR),
        (dev, "datetime", moments),
        (djaudio_cache, "datetime", moments),
        (metrics, "time", clock),
        (metrics, "uuid", types.SimpleNamespace(uuid4=sequence.uuid4)),
        (security, "secrets", security_secrets),
        (settings_store, "_BACKEND", "postgres"),
        (settings_store, "_pg", state["store"]),
        (settings_store, "datetime", frozen_datetime(document["stamp"])),
        (templating, "_static_root", STATIC_ROOT),
        (TimestampSigner, "get_timestamp", signer_time),
    ]
    patches: list[Any] = [patch.object(target, name, value) for target, name, value in targets]
    patches += state["signals"].patches
    dev_user = str(case.get("dev_user_id", document["dev_user_id"]))
    patches.append(patch.dict(os.environ, {"DEV_USER_ID": dev_user}))
    patches.append(environment(case.get("env") or {}))
    return patches


def _send(client: Any, step: dict[str, Any], cookie: Any, csrf: Any, library: dict[str, Any]) -> Any:
    """1 つの要求を送り、応答を返す（TestClient の Cookie は毎回空にする。本文の $ref は library から開く）。"""
    headers = [(str(name).lower(), str(value)) for name, value in (step.get("headers") or {}).items()]
    if csrf is not None:
        headers.append(("x-csrftoken", str(csrf)))
    if cookie is not None:
        headers.append(("cookie", f"{harness.COOKIE_NAME}={cookie}"))
    client.cookies.clear()
    options: dict[str, Any] = {}
    if "json" in step:
        options["json"] = expanded(harness.decode(step["json"], library))
    elif "body" in step:
        options["content"] = str(step["body"]).encode("utf-8")
    return client.request(step["method"], step["target"], headers=headers, follow_redirects=False, **options)


def _record_request(response: Any) -> dict[str, Any]:
    """実際に送った要求（httpx が整えたあとのパス・見出し・本文）。"""
    request = response.request
    return {
        "method": request.method,
        "target": request.url.raw_path.decode("ascii"),
        "headers": [[name.lower(), value] for name, value in request.headers.multi_items()],
        "body_runs": body_runs(request.content),
    }


def _counters() -> list[list[Any]]:
    """数え口に溜まった数（名前とラベルの順）。"""
    from services.metrics_registry import counters

    drained = counters().drain()
    return sorted(
        ([name, dict(sorted(labels.items())), amount] for name, labels, amount in drained),
        key=lambda item: (item[0], sorted(item[1].items())),
    )


def _incident_bytes() -> bytes:
    """incidents.jsonl のいまの中身（無ければ空）。"""
    path = Path(os.environ["SETTINGS_DIR"]) / "admin_monitor" / "incidents.jsonl"
    return path.read_bytes() if path.exists() else b""


def _answers(case: dict[str, Any], step: dict[str, Any], library: dict[str, Any]) -> dict[str, Any]:
    """偽物の Discord の答え方（例のものに、要求のものを上書き）。"""
    return {**harness.decode(case.get("discord") or {}, library), **harness.decode(step.get("discord") or {}, library)}


class Runner:
    """1 つの例を回す（要求を順に送り、偽物に届いたもの・答え・置き場の中身を控える）。"""

    def __init__(self, app: Any, document: dict[str, Any], sessions: dict[str, Any], fakes: Any) -> None:
        """app・文書・名前のセッション・偽物の Discord を受け取る。"""
        self.app = app
        self.document = document
        self.sessions = sessions
        self.fakes = fakes
        self.library = document.get("library") or {}

    def _step(self, client: Any, case: dict[str, Any], step: dict[str, Any], state: dict[str, Any]) -> dict[str, Any]:
        """1 つの要求を送り、控えを作る。"""
        clock: Clock = state["clock"]
        store: Store = state["store"]
        clock.now = float(self.document["now"]) + float(step.get("at", 0))
        answers = _answers(case, step, self.library)
        self.fakes.script(answers)
        cookie = None
        csrf = None
        if "session" in step:
            session = self.sessions[step["session"]]
            cookie = harness.session_cookie(session, self.document["secret"], signed_at=int(clock.now))
            if step.get("csrf"):
                csrf = session.get("_csrf_token", "")
        response = _send(client, step, cookie, csrf, self.library)
        seen = self.fakes.take()
        unexpected = fake_discord.unexpected(seen)
        if unexpected:
            raise SystemExit(f"{case['name']}: 例に書いていない要求: {', '.join(unexpected)}")
        expected_status = step.get("expect_status")
        if expected_status is not None and response.status_code != expected_status:
            raise SystemExit(
                f"{case['name']}: {step['target']} の状態が {response.status_code}（確かめでは {expected_status}）"
                f": {response.text[:300]}"
            )
        return {
            "at": step.get("at", 0),
            "now": clock.now,
            "request": _record_request(response),
            "discord_responses": answers,
            "discord": seen,
            "response": harness.record_response(response),
            "signals": state["signals"].rows(),
            "settings": store.guilds(),
            "version": store.version(),
            "writes": store.take_writes(),
            "cache": listing(CACHE_DIR),
        }

    def run(self, case: dict[str, Any]) -> dict[str, Any]:
        """例を回し、要求ごとの控えと、例で足した数とインシデントの行を返す。"""
        from starlette.testclient import TestClient

        from webapp_admin.extensions import limiter

        limiter.reset()
        _counters()
        before = _incident_bytes()
        now = float(self.document["now"])
        cache_files = write_files(CACHE_DIR, harness.decode(case.get("cache") or [], self.library), now)
        log_files = write_files(LOG_DIR, harness.decode(case.get("logs") or [], self.library), now)
        store = Store(case.get("settings", {"guilds": {}}), self.library)
        signals = Signals(case.get("signals") or {})
        state: dict[str, Any] = {
            "clock": Clock(now),
            "sequence": Sequence(),
            "store": store,
            "signals": signals,
        }
        initial_version = store.version()
        steps: list[dict[str, Any]] = []
        try:
            with ExitStack() as stack:
                for patcher in _patches(case, self.document, self.fakes, state):
                    stack.enter_context(patcher)
                client = TestClient(self.app, base_url=harness.BASE_URL, raise_server_exceptions=False)
                try:
                    for step in case["steps"]:
                        for _ in range(int(step.get("repeat", 1))):
                            steps.append(self._step(client, case, step, state))
                finally:
                    client.close()
        finally:
            store.close()
            signals.close()
        added = _incident_bytes()[len(before) :].decode("utf-8")
        token = case.get("bot_token", self.document["discord"]["bot_token"])
        return {
            "name": case["name"],
            "settings": harness.encode(harness.decode(case.get("settings", {"guilds": {}}), self.library)),
            "initial_version": initial_version,
            "bot_token": token or "",
            "dev_user_id": str(case.get("dev_user_id", self.document["dev_user_id"])),
            "env": case.get("env") or {},
            "signals": case.get("signals") or {},
            "cache_files": cache_files,
            "log_files": log_files,
            "steps": steps,
            "counters": _counters(),
            "incidents": added.split("\n")[:-1] if added else [],
        }


def prepare(document: dict[str, Any]) -> dict[str, str]:
    """置き場と環境変数を決めて管理画面を読み込む。import のときの環境変数（_env_rows が読むもの）を返す。"""
    keys = env_keys()
    for key in keys:
        os.environ.pop(key, None)
    shutil.rmtree(FIXED_ROOT, ignore_errors=True)
    for folder in (SETTINGS_DIR, CACHE_DIR, LOG_DIR):
        folder.mkdir(parents=True)
    extra = {
        "DISCORD_CLIENT_ID": document["discord"]["client_id"],
        "ADMIN_MONITOR_INTERVAL_SECONDS": "86400",
        **document["import_env"],
        "SETTINGS_DIR": str(SETTINGS_DIR),
        "DJAUDIO_CACHE_DIR": str(CACHE_DIR),
    }
    harness.prepare_environment(document["secret"], extra)
    import webapp_admin.app  # noqa: F401  （ログの設置と監視の巡回が始まる）
    import services.dev_signals  # noqa: F401  （差し替える前に読み込んでおく）
    import services.djaudio_cache  # noqa: F401

    wait_for_monitor_startup()
    return {key: os.environ[key] for key in keys if key in os.environ}


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る。"""
    import_env = prepare(document)
    from webapp_admin.app import app

    names = [case["name"] for case in document["cases"]]
    duplicated = sorted({name for name in names if names.count(name) > 1})
    if duplicated:
        raise SystemExit(f"例の名前が重なっている: {', '.join(duplicated)}")
    library = document.get("library") or {}
    sessions = {name: harness.decode(value, library) for name, value in document["sessions"].items()}
    fakes = fake_discord.FakeDiscord()
    try:
        runner = Runner(app, document, sessions, fakes)
        cases = [runner.run(case) for case in document["cases"]]
    finally:
        fakes.close()
    return {
        "generated_by": GENERATED_BY,
        "base_url": harness.BASE_URL,
        "cookie_name": harness.COOKIE_NAME,
        "secret": document["secret"],
        "now": document["now"],
        "stamp": document["stamp"],
        "token_base": TOKEN_BASE,
        "id_base": ID_BASE,
        "discord": document["discord"],
        "import_env": import_env,
        "log_dir": str(LOG_DIR),
        "sessions": sessions,
        "cases": cases,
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
