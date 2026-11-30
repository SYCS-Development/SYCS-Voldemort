"""プッシュ通知の API（/api/push/*）の基準（expected.json）を、本物の Python の Web から作る（W3-7）。

対象は webapp/app.py の push_public_key・push_subscribe・push_unsubscribe と、その前後で効くもの:

- VAPID の設定（webapp/vapid_service.py の load_vapid_config。環境変数・鍵のファイル・自動で作る）。例ごとに読み直す
  （push_service._cached_config を空にする。計画の 9. の W3-7 の行）
- 本文の読み方と検証（FastAPI 0.165 の JSON の読み方〔Content-Type・誤りの位置・文字の読み方〕と pydantic の言葉）
- 送り先の確かめ（本物の services/url_safety.py。名前を引くところ〔loop.getaddrinfo〕だけを、例の dns に差し替える）
- 購読の表（API は SQLAlchemy のセッションに直に触るので、表の偽物のセッションを差す。下の「表の偽物」）
- 例ごとに変える設定（PUSH_*・VAPID_*）: webapp/app.py は import のときに PUSH_* を読むので、例ごとに環境変数を
  入れ直して webapp.app を読み込み直す（importlib.reload）

例（cases.json）に書けるもの（web_harness.py の書き方に足したもの）:

    env            例だけの環境変数（文書の env に重ねる）。基準にも書く
    vapid_files    鍵の置き場（VAPID_KEYS_DIR）に先に置くファイル（名前 → 中身。印は下）。権限は 0644 にして置く
    generate_with  鍵を作るときに使うテスト用の鍵の名前（書かなければ、作ろうとしたら止める。乱数の鍵は基準にしない）
    table          購読の表の始めの行（endpoint・p256dh_key・auth_key・user_agent。id は 1 から）
    extra_count    数えるときに足す行の数（上限の 429 を、行を何万も書かずに確かめる）
    race           最初に endpoint を探した直後に、別の要求が入れた行（同時の登録。足すときに IntegrityError）
    fail           表の操作の名前 → {"$raise": 型, "message": 文}（その操作で例外。500）
    dns            名前 → アドレスの並びか {"$gaierror": [番号, 文]}（文書の dns に重ねる。無い名前は [Errno -2]）

ファイルの中身の印: {"$pkcs8_pem": 鍵} は vapid_service と同じ書き方の PEM、{"$sec1_pem": 鍵} は SEC1 の PEM、
{"$public_key": 鍵} は公開鍵（base64url）と改行。要求の json と content の {"$repeat": [[文字, 回数], …]} は、
つないだ文字にしてから送る（長い本文を例に書かないため）。要求の content_parts（["text"・"hex"・"utf16le", 値] の
並び）は、つないだバイトを content_base64 にして送る（UTF-8 でない本文・BOM つきの本文）。

表の偽物は、SQLAlchemy の文を読み分けて、Rust の口（src/push/store.rs の PushStore）と同じ名前の操作として呼び出しを
控える（名前を引いたもの〔getaddrinfo〕も同じ並びに）:

    find_subscription [endpoint] / count_subscriptions [] / update_subscription [id, p256dh, auth, ua]
    insert_subscription [endpoint, p256dh, auth, ua] / delete_subscription [endpoint] / getaddrinfo [host]

書き換えは commit のときに、読んだ行の値が変わっていたときだけ控える（SQLAlchemy は変わっていない行に UPDATE を
出さない）。基準には、例の終わりの表（table_after）と鍵の置き場のファイル（vapid_files_after。中身と権限）も書く。

作り直すとき（本番と同じ依存 requirements.txt で。CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/web/tests/fixtures/push_api/generate.py
"""

import base64
import copy
import importlib
import ipaddress
import json
import os
import socket
import stat
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Callable
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import vapid_test_keys as test_keys  # noqa: E402
import web_harness as harness  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/web/tests/fixtures/push_api/generate.py"
# 送り先の確かめは本物を使うので、差し替える名前から外す（ほかの DB を読む関数は、呼ばれたら止まる偽物のまま）。
SERVICES = tuple(name for name in harness.WEB_SERVICES if name != "validate_public_http_url_async")
# 表の 1 行の列（この並び。Rust の StoredSubscription と同じ）。
ROW_COLUMNS = ("id", "endpoint", "p256dh_key", "auth_key", "user_agent")
# 書いていない名前を引いたときの答え（Python の socket.gaierror）。
DEFAULT_GAIERROR = [-2, "Name or service not known"]
# 鍵の置き場に先に置いたファイルの権限（Rust のテストも同じにする）。
PLACED_MODE = 0o644
# 表の偽物が読む、書き換えられる列。
WRITABLE = ("p256dh_key", "auth_key", "user_agent")


def expand(value: Any) -> Any:
    """{"$repeat": [[文字, 回数], …]} を、つないだ文字にする（ほかはそのまま。入れ子もたどる）。"""
    if isinstance(value, list):
        return [expand(item) for item in value]
    if isinstance(value, dict):
        if set(value) == {"$repeat"}:
            return "".join(str(text) * int(count) for text, count in value["$repeat"])
        return {key: expand(item) for key, item in value.items()}
    return value


def content_bytes(parts: list[list[str]]) -> bytes:
    """content_parts（["text", 文字]〔UTF-8〕・["hex", 16 進]・["utf16le", 文字] の並び）をつないだバイト。"""
    chunks = []
    for kind, value in parts:
        if kind == "text":
            chunks.append(value.encode("utf-8"))
        elif kind == "hex":
            chunks.append(bytes.fromhex(value))
        elif kind == "utf16le":
            chunks.append(value.encode("utf-16-le"))
        else:
            raise SystemExit(f"content_parts の知らない種類: {kind}")
    return b"".join(chunks)


def prepared_case(case: dict[str, Any], library: dict[str, Any]) -> dict[str, Any]:
    """要求の印（json の $ref・$repeat、content の $repeat、content_parts）を開いた例（基準にも開いたものが入る）。"""
    prepared = copy.deepcopy(case)
    for request in prepared["requests"]:
        if "json" in request:
            request["json"] = expand(harness.decode(request["json"], library))
        if "content" in request:
            request["content"] = expand(request["content"])
        if "content_parts" in request:
            raw = content_bytes(request.pop("content_parts"))
            request["content_base64"] = base64.b64encode(raw).decode("ascii")
    return prepared


def file_text(value: Any, keys: dict[str, Any]) -> str:
    """vapid_files の中身（印はモジュールの説明）。"""
    if isinstance(value, str):
        return value
    if isinstance(value, dict) and len(value) == 1:
        (mark, name), *_ = value.items()
        if mark == "$pkcs8_pem":
            return test_keys.pkcs8_pem(keys[name])
        if mark == "$sec1_pem":
            return test_keys.sec1_pem(keys[name])
        if mark == "$public_key":
            return test_keys.b64url(test_keys.public_point(keys[name])) + "\n"
    raise SystemExit(f"vapid_files の中身が読めない: {value!r}")


def place_files(directory: Path, files: dict[str, Any], keys: dict[str, Any]) -> dict[str, str]:
    """鍵の置き場にファイルを置き（権限は PLACED_MODE）、置いた中身を返す。"""
    placed: dict[str, str] = {}
    for name, value in files.items():
        text = file_text(value, keys)
        path = directory / name
        path.write_bytes(text.encode("utf-8"))
        os.chmod(path, PLACED_MODE)
        placed[name] = text
    return placed


def read_files(directory: Path) -> dict[str, dict[str, str]]:
    """鍵の置き場のファイル（名前の順。中身と権限）。"""
    files: dict[str, dict[str, str]] = {}
    for path in sorted(directory.iterdir()):
        mode = oct(stat.S_IMODE(path.stat().st_mode))
        files[path.name] = {"text": path.read_bytes().decode("utf-8"), "mode": mode}
    return files


def new_row(row_id: int, spec: dict[str, Any]) -> dict[str, Any]:
    """表の 1 行（知らない列・足りない列があれば止める）。"""
    unknown = sorted(set(spec) - set(ROW_COLUMNS[1:]))
    missing = [column for column in ("endpoint", "p256dh_key", "auth_key") if column not in spec]
    if unknown or missing:
        raise SystemExit(f"表の行 {spec}: 知らない列 {unknown}・足りない列 {missing}")
    return {"id": row_id, **{column: spec.get(column) for column in ROW_COLUMNS[1:]}}


class PushTable:
    """購読の表の偽物（例の 1 つの間、要求をまたいで持つ）。操作ごとに呼び出しを控え、fail の操作では例外を投げる。"""

    def __init__(self, case: dict[str, Any], calls: list[dict[str, Any]]) -> None:
        """例の table・race・extra_count・fail から作る（race の行の形も、ここで確かめる）。"""
        self.rows = [new_row(index, spec) for index, spec in enumerate(case.get("table") or [], start=1)]
        self.race = list(case.get("race") or [])
        for spec in self.race:
            new_row(0, spec)
        self.raced = False
        self.extra = int(case.get("extra_count", 0))
        self.fail = case.get("fail") or {}
        self.calls = calls

    def _record(self, name: str, args: list[Any]) -> None:
        """呼び出しを控え、fail に書いた操作なら例外を投げる。"""
        self.calls.append({"fn": name, "args": args})
        spec = self.fail.get(name)
        if spec is not None:
            raise harness._exception(spec)

    def _next_id(self) -> int:
        """次の id（いまの最大 + 1。SERIAL のつもり）。"""
        return max((row["id"] for row in self.rows), default=0) + 1

    def find(self, endpoint: str) -> dict[str, Any] | None:
        """その endpoint の行の写し。最初の 1 回のあとに race の行を入れる。"""
        self._record("find_subscription", [endpoint])
        found = next((dict(row) for row in self.rows if row["endpoint"] == endpoint), None)
        if self.race and not self.raced:
            self.raced = True
            for spec in self.race:
                self.rows.append(new_row(self._next_id(), spec))
        return found

    def count(self) -> int:
        """行の数（extra_count を足す）。"""
        self._record("count_subscriptions", [])
        return len(self.rows) + self.extra

    def update(self, row_id: int, values: dict[str, Any]) -> None:
        """id の行の鍵と User-Agent を書き換える。"""
        self._record("update_subscription", [row_id, *(values[column] for column in WRITABLE)])
        for row in self.rows:
            if row["id"] == row_id:
                row.update(values)

    def insert(self, instance: Any) -> None:
        """行を足す。同じ endpoint があれば IntegrityError（SQLAlchemy の commit が投げるもの）。"""
        from sqlalchemy.exc import IntegrityError

        values = [instance.endpoint, *(getattr(instance, column) for column in WRITABLE)]
        self._record("insert_subscription", values)
        if any(row["endpoint"] == instance.endpoint for row in self.rows):
            orig = Exception('duplicate key value violates unique constraint "uq_push_subscription_endpoint"')
            raise IntegrityError("INSERT INTO push_subscription …", {}, orig)
        self.rows.append(new_row(self._next_id(), dict(zip(ROW_COLUMNS[1:], values))))

    def delete(self, endpoint: str) -> int:
        """その endpoint の行を消し、消した数を返す。"""
        self._record("delete_subscription", [endpoint])
        kept = [row for row in self.rows if row["endpoint"] != endpoint]
        deleted = len(self.rows) - len(kept)
        self.rows = kept
        return deleted


def endpoint_of(statement: Any) -> str | None:
    """push_subscription の endpoint で絞った文の、その endpoint（読み分けられない文なら None）。"""
    compiled = statement.compile()
    values = list(compiled.params.values())
    if "push_subscription" not in str(compiled) or len(values) != 1:
        return None
    return str(values[0])


class PushSession(harness.FakeSession):
    """表の偽物を読み書きするセッション（API が使う 6 つだけ。ほかに触られたら、親と同じく控えて止める）。

    読み分けられない文が来たら、書いていない操作と同じく控えて例外を投げる（要求の途中で道具を止めると、TestClient の
    裏の糸が止まりきらないことがあるので、止めるのは要求が返ったあとの web_harness._check に任せる）。
    """

    def __init__(self, table: PushTable, calls: list[dict[str, Any]]) -> None:
        """要求ごとに作る（表は例の間で同じもの）。"""
        super().__init__(calls)
        self._table = table
        self._loaded: list[tuple[Any, dict[str, Any]]] = []
        self._pending: list[Any] = []

    def _unreadable(self, where: str, statement: Any) -> RuntimeError:
        """読み分けられない文を控え、投げる例外を返す。"""
        self._calls.append({"fn": f"session.{where}", "unexpected": True})
        return RuntimeError(f"{where}: 表の偽物が読み分けられない文 {statement}")

    async def scalars(self, statement: Any) -> Any:
        """select(PushSubscription).where(endpoint == …) の答え（.first() で行か None）。"""
        endpoint = endpoint_of(statement)
        if endpoint is None:
            raise self._unreadable("scalars", statement)
        row = self._table.find(endpoint)
        found = None if row is None else SimpleNamespace(**row)
        if found is not None and row is not None:
            self._loaded.append((found, row))
        return SimpleNamespace(first=lambda: found)

    async def scalar(self, statement: Any) -> int:
        """select(func.count(PushSubscription.id)) の答え。"""
        text = str(statement.compile()).lower()
        if "count(" not in text or "push_subscription" not in text:
            raise self._unreadable("scalar", statement)
        return self._table.count()

    def add(self, instance: Any) -> None:
        """足す行を覚える（commit で足す）。"""
        self._pending.append(instance)

    async def commit(self) -> None:
        """読んだ行の変わったものを書き換え、覚えた行を足す（SQLAlchemy の flush の順）。"""
        loaded, self._loaded = self._loaded, []
        pending, self._pending = self._pending, []
        for found, before in loaded:
            after = {column: getattr(found, column) for column in WRITABLE}
            if any(after[column] != before[column] for column in WRITABLE):
                self._table.update(before["id"], after)
        for instance in pending:
            self._table.insert(instance)

    async def rollback(self) -> None:
        """覚えたものを捨てる。"""
        self._loaded = []
        self._pending = []

    async def execute(self, statement: Any) -> Any:
        """delete(PushSubscription).where(endpoint == …) の答え（rowcount）。"""
        endpoint = endpoint_of(statement)
        if endpoint is None or "delete" not in str(statement.compile()).lower():
            raise self._unreadable("execute", statement)
        return SimpleNamespace(rowcount=self._table.delete(endpoint))


class FakeLoop:
    """url_safety が使う asyncio.get_running_loop() の代わり（getaddrinfo だけ）。引いた名前を控える。"""

    def __init__(self, dns: dict[str, Any], calls: list[dict[str, Any]]) -> None:
        """例の dns から作る。"""
        self.dns = dns
        self.calls = calls

    async def getaddrinfo(self, host: str, port: Any, **kwargs: Any) -> list[tuple[Any, ...]]:
        """例の答え（アドレスの並び）か socket.gaierror。"""
        self.calls.append({"fn": "getaddrinfo", "args": [host]})
        answer = self.dns.get(host, {"$gaierror": DEFAULT_GAIERROR})
        if isinstance(answer, dict):
            code, message = answer["$gaierror"]
            raise socket.gaierror(int(code), str(message))
        infos: list[tuple[Any, ...]] = []
        for text in answer:
            if ipaddress.ip_address(text).version == 4:
                infos.append((socket.AF_INET, socket.SOCK_STREAM, 6, "", (text, 0)))
            else:
                infos.append((socket.AF_INET6, socket.SOCK_STREAM, 6, "", (text, 0, 0, 0)))
        return infos


def load_web(env: dict[str, str]) -> Any:
    """環境変数を入れ直してから webapp.app を読み込む（2 回目からは読み込み直す。PUSH_* は import のときに読む）。"""
    harness.prepare_environment(env)
    module = sys.modules.get(harness.WEB_MODULE)
    if module is None:
        return importlib.import_module(harness.WEB_MODULE)
    return importlib.reload(module)


def key_generator(case: dict[str, Any], keys: dict[str, Any], calls: list[dict[str, Any]]) -> Callable[..., Any]:
    """ec.generate_private_key の代わり（generate_with のテスト用の鍵）。

    書いていなければ、書いていない関数と同じく控えて例外を投げる（要求が返ったあとに web_harness._check が止める。
    乱数の鍵を黙って基準にしない）。
    """
    name = case.get("generate_with")

    def generate(*args: Any, **kwargs: Any) -> Any:
        """決め打ちの鍵を返す。"""
        if name is None:
            calls.append({"fn": "generate_private_key", "unexpected": True})
            raise RuntimeError(f"{case['name']}: 例に書いていない鍵の生成（generate_with を書く）")
        return keys[name]

    return generate


def run_case(document: dict[str, Any], case: dict[str, Any], keys: dict[str, Any]) -> dict[str, Any]:
    """1 つの例を回し、harness の記録に、例の設定と終わりの表・鍵のファイルを足して返す。"""
    library = document.get("library") or {}
    case_env = dict(case.get("env") or {})
    web = load_web({**(document.get("env") or {}), **case_env})
    from webapp import push_service, vapid_service

    push_service._cached_config = None
    keys_dir = Path(os.environ["VAPID_KEYS_DIR"])
    placed = place_files(keys_dir, case.get("vapid_files") or {}, keys)
    dns = {**(document.get("dns") or {}), **(case.get("dns") or {})}
    holder: dict[str, PushTable] = {}

    def patches(service: dict[str, Any], calls: list[dict[str, Any]], lib: dict[str, Any]) -> list[Any]:
        """表の偽物を作り、名前の引き方と鍵の作り方を差し替える patch を足す。"""
        holder["table"] = PushTable(case, calls)
        loop = FakeLoop(dns, calls)
        return [
            *harness.service_patches(SERVICES, service, calls, lib),
            patch("services.url_safety.asyncio", SimpleNamespace(get_running_loop=lambda: loop)),
            patch.object(vapid_service.ec, "generate_private_key", key_generator(case, keys, calls)),
        ]

    def session(calls: list[dict[str, Any]]) -> PushSession:
        """要求ごとのセッション（表は例の間で同じ）。"""
        return PushSession(holder["table"], calls)

    initial = PushTable(case, [])
    result = harness.run_case(web, prepared_case(case, library), document, patches, session_factory=session)
    result["env"] = dict(sorted(case_env.items()))
    result["vapid_files"] = placed
    result["generate_with"] = case.get("generate_with")
    result["table"] = initial.rows
    result["extra_count"] = initial.extra
    result["race"] = initial.race
    result["fail"] = initial.fail
    result["dns"] = dns
    result["table_after"] = holder["table"].rows
    result["vapid_files_after"] = read_files(keys_dir)
    return result


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る。"""
    names = [case["name"] for case in document["cases"]]
    duplicated = sorted({name for name in names if names.count(name) > 1})
    if duplicated:
        raise SystemExit(f"例の名前が重なっている: {', '.join(duplicated)}")
    keys = {name: test_keys.private_key(value) for name, value in document["test_keys"].items()}
    cases = [run_case(document, case, keys) for case in document["cases"]]
    env = {**harness.FIXTURE_ENV, **(document.get("env") or {})}
    header = harness.header(document, env, GENERATED_BY)
    return {**header, "test_keys": document["test_keys"], "cases": cases}


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    document = json.loads(source.read_text(encoding="utf-8"))
    harness.write_json(target, build(document))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
