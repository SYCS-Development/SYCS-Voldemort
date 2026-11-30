"""開発者パネルのうち外へ出るもの（A9）の基準（expected.json）を、本物の Python と 1 つの偽物で作る。

Rust の管理画面（rust/apps/admin）の tests/dev_remote_golden.rs が読む。本物の管理画面（webapp_admin/app.py の app）を
starlette の TestClient で回す（層は全部本物。apps_read/generate.py と同じ）。

経路: GET /admin/api/dev/earthquakes・/channels・/user、POST /send-message・/forward-message・/news-send
（とその 303・403・404・405・422・429・400・502・500）。

外のものは、どれも ../fake_discord.py の偽物 1 つへ向ける（届いた要求は 1 つの並びに控える）:

- Discord の API（webapp_admin/api/dev.py の _DISCORD_API と webapp_admin/auth.py の _API）。Bot のトークン
  （dev.DISCORD_BOT_TOKEN・auth.DISCORD_BOT_TOKEN）は例の bot_token（無ければ文書の discord.bot_token。空なら無い）
- P2P地震情報（dev._P2PQUAKE_API）は偽物の /v2/history
- ニュースの RSS（services.news_service._RSS_BASE）は偽物の /rss/search?q=…
- Groq は本物の groq SDK を GROQ_BASE_URL で偽物へ向ける（/openai/v1/chat/completions）。鍵
  （news_service.GROQ_API_KEY・groq_client.GROQ_API_KEY）は例の groq_key（無ければ文書の groq_key。null なら無い）。
  再試行と送る間隔は import の前に 0 にする（GROQ_ENV。Rust のテストも同じ値で Groq の口を作る）

例（cases.json）に書けるもの: bot_token・groq_key・dev_user_id・fake（偽物の答え方。鍵は「メソッド パス 認証の種類」か
「メソッド パス」。パスは書いたままでよく、aiohttp〔yarl〕が実際に送る形〔全角の数字は %XX〕に直してから使う）・
rss（検索の語 → 答え方。鍵は本物の _RSS_BASE.format(query=quote(語)) を yarl に通した形にする）・steps。
答え方の中では {"$repeat": 文字, "times": 回数}・{"$concat": [文字…]}・$ref（library）が使える。
要求（steps）は method・target・session・csrf（真ならセッションの印を X-CSRFToken に）・headers・
json（同じ印が使える）・body・at（文書の now からの秒）・fake・rss・repeat（同じ要求を何回送るか）・
expect_status（道具の確かめ）。

2 回作ってバイトまで同じにするために決めてあること（apps_read と同じものに加えて）:

- 時刻（auth・metrics の time.time と、署名の時計）は要求ごとに now + at に止める。チャンネルの一覧の使い回しと
  429 の待ち・要約の使い回し（news_service._summary_cache）・slowapi の数・数え口は例ごとに空にする
- 要求ごとに、別のイベントループに結び付いたものを空にする（チャンネルの錠・groq_client の _clients〔httpx の口〕と
  _semaphores）。TestClient は要求ごとに別のループで回すため。本番は 1 つのループなので、空にしても同じ
- P2P地震情報の答えは "body"（JSON の文字そのもの）で書く。Rust のテストは expected.json を serde_json で読むので、
  64 ビットを超える整数や 2 進で割り切れない小数を "json" で書くと、偽物が返すバイトが Python と変わるため
- 偽物に届いた要求は中身で並べる（Groq とニュースと Discord に順に出るが、並べて比べる）

作り直すとき（本番と同じ依存 requirements.txt で。CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/admin/tests/fixtures/dev_remote/generate.py

**`from __future__ import annotations` を書かないこと**（FastAPI が注釈を引けなくなる。errors/generate.py の説明）。
"""

import json
import os
import secrets
import sys
import time
import types
from contextlib import ExitStack
from pathlib import Path
from typing import Any
from unittest.mock import patch
from urllib.parse import quote

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import admin_harness as harness  # noqa: E402
import fake_discord  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/admin/tests/fixtures/dev_remote/generate.py"
TOKEN_BASE = 0xA9000000
ID_BASE = 0x1A900000
STATIC_ROOT = Path("/nonexistent-admin-fixture-static")
# 本物の _RSS_BASE の、場所より後ろ（偽物の口の後ろに付ける）。
RSS_PATH = "/rss/search?q={query}&hl=ja&gl=JP&ceid=JP:ja"
QUAKE_PATH = "/v2/history"
# Groq の再試行と送る間隔（services/groq_client.py が import のときに読む）。再試行で偽物に同じ要求が何度も届かないよう
# 0 にする。Rust のテストも同じ値で Groq の口を作る。
GROQ_ENV = {"GROQ_MAX_RETRIES": "0", "GROQ_MIN_REQUEST_INTERVAL_SECONDS": "0"}
# import の前に消す環境変数（CI や手元に残っていても基準が変わらないように）。
CLEARED_ENV = (
    "GROQ_API_KEY",
    "GROQ_BASE_URL",
    "GROQ_MAX_CONCURRENT_REQUESTS",
    "GROQ_MAX_RETRY_AFTER_SECONDS",
    "GROQ_RETRY_BASE_DELAY_SECONDS",
    "GROQ_RETRY_MAX_DELAY_SECONDS",
    "NEWS_SUMMARY_MODEL",
)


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


def expanded(value: Any) -> Any:
    """印を開く（{"$repeat": 文字, "times": 回数}・{"$concat": [文字…]}。並びと辞書の中も）。"""
    if isinstance(value, dict):
        if set(value) == {"$repeat", "times"}:
            return str(value["$repeat"]) * int(value["times"])
        if set(value) == {"$concat"}:
            return "".join(str(expanded(part)) for part in value["$concat"])
        return {key: expanded(item) for key, item in value.items()}
    if isinstance(value, list):
        return [expanded(item) for item in value]
    return value


def fake_root(fake: Any) -> str:
    """偽物の口（http://127.0.0.1:口。/api/v10 は付けない）。"""
    return str(fake.api_base)[: -len(fake_discord.API_PREFIX)]


def sent_path(url: str) -> str:
    """aiohttp が実際に送るパスと問い合わせ（ClientSession は URL を yarl の URL にしてから raw_path_qs を送る）。"""
    from yarl import URL

    return str(URL(url).raw_path_qs)


def answer_key(key: str) -> str:
    """答え方の鍵のパスを、送る形に直す（「メソッド パス [認証の種類]」）。"""
    method, path, *rest = key.split(" ")
    return " ".join([method, sent_path("http://fake" + path), *rest])


def rss_key(root: str, query: str) -> str:
    """その検索の語で本物の _fetch_articles が送る要求の鍵（quote してから yarl に通す）。"""
    return "GET " + sent_path(root + RSS_PATH.format(query=quote(query)))


def _answers(case: dict[str, Any], step: dict[str, Any], library: dict[str, Any], root: str) -> dict[str, Any]:
    """偽物の答え方（例のものに、要求のものを上書き。鍵は送る形に直し、印は開く）。"""
    answers: dict[str, Any] = {}
    for source in (case, step):
        for key, spec in harness.decode(source.get("fake") or {}, library).items():
            answers[answer_key(key)] = expanded(spec)
        for query, spec in harness.decode(source.get("rss") or {}, library).items():
            answers[rss_key(root, str(expanded(query)))] = expanded(spec)
    return answers


def _patches(case: dict[str, Any], document: dict[str, Any], fake: Any, state: dict[str, Any]) -> list[Any]:
    """例のあいだ差し替えるもの（行き先・鍵・時刻・乱数・使い回しの入れ物・static・DEV_USER_ID）。"""
    from itsdangerous import TimestampSigner

    import services.groq_client as groq_client
    import services.news_service as news_service
    from services.ttl_cache import TTLCache
    from webapp_admin import auth, metrics, security, templating
    from webapp_admin.api import dev

    clock: Clock = state["clock"]
    sequence: Sequence = state["sequence"]

    def signer_time(self: Any) -> int:
        """署名の時計（その要求の時刻の整数部）。"""
        return int(clock.now)

    root = fake_root(fake)
    token = case.get("bot_token", document["discord"]["bot_token"])
    key = case.get("groq_key", document["groq_key"])
    summaries = TTLCache(ttl=news_service._NEWS_SUMMARY_CACHE_TTL_SEC, max_entries=1000)
    security_secrets = types.SimpleNamespace(token_hex=sequence.token_hex, compare_digest=secrets.compare_digest)
    targets = [
        (dev, "_DISCORD_API", fake.api_base),
        (dev, "DISCORD_BOT_TOKEN", token),
        (dev, "_P2PQUAKE_API", root + QUAKE_PATH),
        (auth, "_API", fake.api_base),
        (auth, "DISCORD_BOT_TOKEN", token),
        (auth, "_guild_channels_cache", {}),
        (auth, "_guild_channels_locks", state["locks"]),
        (auth, "_guild_channels_cooldown", {}),
        (auth, "time", clock),
        (metrics, "time", clock),
        (metrics, "uuid", types.SimpleNamespace(uuid4=sequence.uuid4)),
        (security, "secrets", security_secrets),
        (templating, "_static_root", STATIC_ROOT),
        (TimestampSigner, "get_timestamp", signer_time),
        (news_service, "_RSS_BASE", root + RSS_PATH),
        (news_service, "GROQ_API_KEY", key),
        (news_service, "_summary_cache", summaries),
        (groq_client, "GROQ_API_KEY", key),
        (groq_client, "_clients", state["groq_clients"]),
        (groq_client, "_semaphores", state["groq_semaphores"]),
    ]
    patches: list[Any] = [patch.object(target, name, value) for target, name, value in targets]
    dev_user = str(case.get("dev_user_id", document["dev_user_id"]))
    patches.append(patch.dict(os.environ, {"DEV_USER_ID": dev_user}))
    return patches


def _send(client: Any, step: dict[str, Any], cookie: Any, csrf: Any, library: dict[str, Any]) -> Any:
    """1 つの要求を送り、応答を返す（TestClient の Cookie は毎回空にする。本文の印は開く）。"""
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
        "body_hex": request.content.hex(),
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


def wait_for_monitor_startup(timeout: float = 30.0) -> None:
    """監視のスレッドが起動のときの処理（心拍を書く）を済ませるまで待つ（例の途中で書かれないように。A8 と同じ）。"""
    heartbeat = Path(os.environ["SETTINGS_DIR"]) / "admin_monitor" / "heartbeat.json"
    deadline = time.monotonic() + timeout
    while not heartbeat.exists():
        if time.monotonic() > deadline:
            raise SystemExit("監視のスレッドが心拍を書かない")
        time.sleep(0.05)


class Runner:
    """1 つの例を回す（要求を順に送り、偽物に届いたものと答えを控える）。"""

    def __init__(self, app: Any, document: dict[str, Any], sessions: dict[str, Any], fake: Any) -> None:
        """app・文書・名前のセッション・偽物を受け取る。"""
        self.app = app
        self.document = document
        self.sessions = sessions
        self.fake = fake
        self.library = document.get("library") or {}

    def _step(self, client: Any, case: dict[str, Any], step: dict[str, Any], state: dict[str, Any]) -> dict[str, Any]:
        """1 つの要求を送り、控えを作る。"""
        clock: Clock = state["clock"]
        clock.now = float(self.document["now"]) + float(step.get("at", 0))
        for name in ("locks", "groq_clients", "groq_semaphores"):
            state[name].clear()
        answers = _answers(case, step, self.library, fake_root(self.fake))
        self.fake.script(answers)
        cookie = None
        csrf = None
        if "session" in step:
            session = self.sessions[step["session"]]
            cookie = harness.session_cookie(session, self.document["secret"], signed_at=int(clock.now))
            if step.get("csrf"):
                csrf = session.get("_csrf_token", "")
        response = _send(client, step, cookie, csrf, self.library)
        seen = self.fake.take()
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
            "fake_responses": answers,
            "fake": seen,
            "response": harness.record_response(response),
        }

    def run(self, case: dict[str, Any]) -> dict[str, Any]:
        """例を回し、要求ごとの控えと、例で足した数とインシデントの行を返す。"""
        from starlette.testclient import TestClient

        from webapp_admin.extensions import limiter

        limiter.reset()
        _counters()
        before = _incident_bytes()
        state: dict[str, Any] = {
            "clock": Clock(float(self.document["now"])),
            "sequence": Sequence(),
            "locks": {},
            "groq_clients": {},
            "groq_semaphores": {},
        }
        steps: list[dict[str, Any]] = []
        with ExitStack() as stack:
            for patcher in _patches(case, self.document, self.fake, state):
                stack.enter_context(patcher)
            client = TestClient(self.app, base_url=harness.BASE_URL, raise_server_exceptions=False)
            try:
                for step in case["steps"]:
                    for _ in range(int(step.get("repeat", 1))):
                        steps.append(self._step(client, case, step, state))
            finally:
                client.close()
        added = _incident_bytes()[len(before) :].decode("utf-8")
        return {
            "name": case["name"],
            "dev_user_id": str(case.get("dev_user_id", self.document["dev_user_id"])),
            "bot_token": case.get("bot_token", self.document["discord"]["bot_token"]) or "",
            "groq_key": case.get("groq_key", self.document["groq_key"]),
            "steps": steps,
            "counters": _counters(),
            "incidents": added.split("\n")[:-1] if added else [],
        }


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る。"""
    names = [case["name"] for case in document["cases"]]
    duplicated = sorted({name for name in names if names.count(name) > 1})
    if duplicated:
        raise SystemExit(f"例の名前が重なっている: {', '.join(duplicated)}")
    fake = fake_discord.FakeDiscord()
    try:
        for name in CLEARED_ENV:
            os.environ.pop(name, None)
        extra = {
            "DISCORD_CLIENT_ID": document["discord"]["client_id"],
            "ADMIN_MONITOR_INTERVAL_SECONDS": "86400",
            **GROQ_ENV,
            # AsyncGroq は作るときに GROQ_BASE_URL を読む（要求ごとに作り直す。_step）。
            "GROQ_BASE_URL": fake_root(fake),
        }
        harness.prepare_environment(document["secret"], extra)
        import services.groq_client  # noqa: F401  （差し替える前に読み込んでおく。GROQ_ENV もここで読む）
        import services.news_service as news_service
        from webapp_admin.app import app

        wait_for_monitor_startup()
        library = document.get("library") or {}
        sessions = {name: harness.decode(value, library) for name, value in document["sessions"].items()}
        runner = Runner(app, document, sessions, fake)
        cases = [runner.run(case) for case in document["cases"]]
    finally:
        fake.close()
    return {
        "generated_by": GENERATED_BY,
        "base_url": harness.BASE_URL,
        "cookie_name": harness.COOKIE_NAME,
        "secret": document["secret"],
        "now": document["now"],
        "token_base": TOKEN_BASE,
        "id_base": ID_BASE,
        "discord": document["discord"],
        "groq_env": GROQ_ENV,
        "summary_model": news_service._NEWS_SUMMARY_MODEL,
        "quake_path": QUAKE_PATH,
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
