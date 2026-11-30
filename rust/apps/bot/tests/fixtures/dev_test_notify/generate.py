"""Bot の開発者パネルの「通知テスト」（B13-signals）の基準（expected.json）を、本物の Python で作る。

Rust の Bot（rust/apps/bot）の tests/dev_test_notify_golden.rs が読む。例は cases.json に書く。1 例ごとに、本物の
events.background_tasks._signal_test_notify（→ services.dev_test_notify.run_test）へ依頼の中身を渡し、次を書く:

- outcome: 送った（送り先と結果の文）・送り先が決まらなかった（理由の文）・例外（error）。送った・決まらなかったは、
  run_test がログに残す文の引数から取る
- effects: Discord と合成の API にしたこと（送ったメッセージの本文と Embed・消したメッセージ・付けたリアクション・
  合成に渡した文と声と速さ）を、した順に
- after: 終わったあとの、そのサーバーの設定（スティッキーは貼ったメッセージの ID を書き戻す。_updated_at は除く）

サーバー・チャンネル・ロール・メンバーは偽物（例の guild・guild_name・member_count・members で変える）。設定の置き場は
本物の settings_store のファイル版を一時ディレクトリで使う。設定の鍵の並びは Postgres の jsonb と同じ（短い鍵が先、
同じ長さはバイトの順）に並べ直して書く（Rust の Bot は Postgres から読むので、「最初のチャンネル」の並びがそろう）。
ログ出力のテストの時刻は、例の文書の now に止める。合成の API は呼ばずに、渡されたものを記録して失敗を返す
（キューには積まない）。送ったメッセージの形は本物の discord.py（handle_message_parameters・Embed.to_dict・
convert_emoji_reaction）に作らせる。

2 回作るとバイトまで同じになる（時刻・乱数・置き場の名前は答えに出ない）。

作り直すとき（本番と同じ依存 requirements.txt で。CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/bot/tests/fixtures/dev_test_notify/generate.py [cases.json] [expected.json]
"""

import asyncio
import json
import os
import sys
import tempfile
from datetime import datetime
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import MagicMock, patch

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]
CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/bot/tests/fixtures/dev_test_notify/generate.py"

GUILD = 1399617700363370556
BOT = 1350672236612288633
HUMAN = 3001
ROLE = 2001
# Bot が送ったメッセージの ID（Rust の偽物の Discord も同じ ID を返す）。
SENT_MESSAGE = 900
# もう無いメッセージ（取りに行くと 404）。
MISSING_MESSAGE = 4040
# 送ると断られるチャンネル（403）。
FAILING_CHANNEL = 1004
# チャンネル ID → 種類。Rust のテストのサーバーと同じ。
CHANNELS = {1001: "text", 1002: "news", 1003: "voice", 1004: "text", 1005: "category", 1006: "text", 1007: "voice"}
# 人が居る VC（1007 は空）。
OCCUPIED_VC = 1003
KINDS = ("welcome", "goodbye", "vc", "logging", "sticky", "reaction_roles", "tts")
CASE_KEYS = {
    "name",
    "note",
    "kind",
    "settings",
    "channel",
    "payload",
    "payload_text",
    "guild",
    "guild_name",
    "member_count",
    "members",
    "temp_vc",
}
# 依頼の中身の既定（管理画面が書く形。created_at は Bot が読まない）。
CREATED_AT = "2026-11-30T03:34:56+00:00"


def prepare_environment() -> None:
    """リポジトリの Python を読めるようにし、設定の置き場（ファイル版）と書き出す置き場を一時ディレクトリに向ける。

    events.background_tasks を読み込むと config.py も読み込まれ、ffmpeg を探しに行く。基準には関係ないので、
    取りに行かせない（DJAUDIO_AUTO_INSTALL_FFMPEG=0）。
    """
    sys.path.insert(0, str(ROOT))
    os.environ["SETTINGS_BACKEND"] = "file"
    os.environ["SETTINGS_DIR"] = tempfile.mkdtemp(prefix="bot-dev-test-notify-")
    os.environ.setdefault("DJAUDIO_CACHE_DIR", tempfile.mkdtemp(prefix="bot-dev-test-notify-cache-"))
    os.environ.setdefault("TTS_BASE_URL", "http://127.0.0.1:9")
    os.environ.setdefault("DJAUDIO_AUTO_INSTALL_FFMPEG", "0")


def check_cases(document: dict[str, Any]) -> None:
    """例の文書の形を確かめる（名前が重ならない・知らない鍵が無い・種類がある・時刻が読める）。崩れていれば止める。"""
    datetime.fromisoformat(document["now"])
    names = [case["name"] for case in document["cases"]]
    if len(names) != len(set(names)):
        raise SystemExit("例の名前が重なっている")
    for case in document["cases"]:
        unknown = set(case) - CASE_KEYS
        if unknown:
            raise SystemExit(f"{case['name']}: 知らない鍵 {sorted(unknown)}")
        if case["kind"] not in KINDS:
            raise SystemExit(f"{case['name']}: 知らない種類 {case['kind']}")
        if "payload" in case and "payload_text" in case:
            raise SystemExit(f"{case['name']}: payload と payload_text は片方だけ")


def payload_text_of(case: dict[str, Any]) -> str:
    """依頼の中身の文字（payload_text があればそのまま、payload があれば JSON に、無ければ管理画面が書く形）。"""
    if "payload_text" in case:
        return case["payload_text"]
    payload = case.get("payload", {"guild_id": GUILD, "channel_id": case.get("channel"), "created_at": CREATED_AT})
    return json.dumps(payload, ensure_ascii=False)


def jsonb_order(value: Any) -> Any:
    """辞書の鍵を Postgres の jsonb と同じ並び（短い鍵が先、同じ長さはバイトの順）にする。"""
    if isinstance(value, dict):
        items = sorted(value.items(), key=lambda item: (len(item[0].encode()), item[0].encode()))
        return {key: jsonb_order(inner) for key, inner in items}
    if isinstance(value, list):
        return [jsonb_order(inner) for inner in value]
    return value


def write_settings(guild_settings: dict[str, Any]) -> None:
    """設定のファイルを書き直し、読み込み済みの控えを捨てる。"""
    from services import settings_store

    path = Path(os.environ["SETTINGS_DIR"]) / "settings.json"
    document = {"guilds": {str(GUILD): jsonb_order(guild_settings)}}
    path.write_text(json.dumps(document, ensure_ascii=False), encoding="utf-8")
    settings_store._cache = None
    settings_store._cache_sig = None


def stored_settings() -> dict[str, Any]:
    """いまのそのサーバーの設定。書き換えの時刻は比べない（Rust では保存のときに押す）。"""
    from services import settings_store

    settings_store._cache = None
    settings_store._cache_sig = None
    current = settings_store.get_guild_settings(GUILD)
    current.pop("_updated_at", None)
    return current


def embed_json(data: dict[str, Any]) -> dict[str, Any]:
    """Embed（to_dict の形）から、比べるもの（題・本文・色・項目・足・作者）を取り出す。"""
    footer = data.get("footer") or {}
    author = data.get("author") or {}
    return {
        "title": data.get("title"),
        "description": data.get("description"),
        "color": data.get("color"),
        "fields": [[f["name"], f["value"], bool(f.get("inline", False))] for f in data.get("fields", [])],
        "footer": footer.get("text"),
        "author": author.get("name"),
    }


def message_json(content: Any, embed: Any) -> dict[str, Any]:
    """discord.py が送る本文（本物の handle_message_parameters）から、比べるもの（本文と Embed）を取り出す。"""
    from discord.http import handle_message_parameters
    from discord.utils import MISSING

    with handle_message_parameters(
        content=None if content is None else str(content),
        embed=MISSING if embed is None else embed,
    ) as params:
        payload = params.payload
    return {"content": payload.get("content"), "embeds": [embed_json(e) for e in payload.get("embeds", [])]}


class FakeDiscord:
    """偽物の Discord（チャンネルとメッセージ）。したことを、した順に effects に残す。"""

    def __init__(self, effects: list[Any]) -> None:
        """したことを残す並びを受け取る。"""
        self.effects = effects

    def channel(self, channel_id: int, kind: str) -> Any:
        """種類どおりの discord.py のクラスに見えるチャンネル（isinstance が本物と同じに答える）。"""
        import discord

        classes = {
            "text": discord.TextChannel,
            "news": discord.TextChannel,
            "voice": discord.VoiceChannel,
            "category": discord.CategoryChannel,
        }
        channel = MagicMock(spec=classes[kind])
        channel.id = channel_id
        if kind == "voice":
            human = SimpleNamespace(id=HUMAN, display_name="表示名", bot=False)
            channel.members = [human] if channel_id == OCCUPIED_VC else []
        else:
            channel.send = self.sender(channel_id)
            channel.fetch_message = self.fetcher(channel_id)
        return channel

    def sender(self, channel_id: int) -> Any:
        """チャンネルの send（送ったものを残す。断られるチャンネルなら、残してから例外を投げる）。"""
        import discord

        async def send(content: Any = None, *, embed: Any = None) -> Any:
            """送ったものを残し、Bot が送ったメッセージを返す。"""
            self.effects.append(["send", channel_id, message_json(content, embed)])
            if channel_id == FAILING_CHANNEL:
                raise discord.Forbidden(MagicMock(status=403, reason="Forbidden"), "Missing Permissions")
            return SimpleNamespace(id=SENT_MESSAGE, add_reaction=self.reactor(channel_id, SENT_MESSAGE))

        return send

    def reactor(self, channel_id: int, message_id: int) -> Any:
        """メッセージの add_reaction（道すじに入れる形は本物の convert_emoji_reaction。nope を含むものは断る）。"""
        import discord
        from discord.message import convert_emoji_reaction

        async def add_reaction(emoji: Any) -> None:
            """付けようとしたものを残す。"""
            converted = convert_emoji_reaction(emoji)
            self.effects.append(["react", channel_id, message_id, converted])
            if "nope" in converted:
                raise discord.HTTPException(MagicMock(status=400, reason="Bad Request"), "Unknown Emoji")

        return add_reaction

    def fetcher(self, channel_id: int) -> Any:
        """チャンネルの fetch_message（4040 はもう無い）。消したメッセージを残す。"""
        import discord

        async def fetch_message(message_id: Any) -> Any:
            """メッセージを取りに行く。"""
            if message_id == MISSING_MESSAGE:
                raise discord.NotFound(MagicMock(status=404, reason="Not Found"), "Unknown Message")

            async def delete() -> None:
                """消したことを残す。"""
                self.effects.append(["delete", channel_id, message_id])

            return SimpleNamespace(id=message_id, delete=delete)

        return fetch_message


def real_role(role_id: int) -> Any:
    """本物の discord.Role（メンションの書き方を本物に決めさせる）。"""
    import discord

    data = {"id": str(role_id), "name": f"r{role_id}", "permissions": "0", "position": 1, "color": 0}
    data.update({"hoist": False, "managed": False, "mentionable": False})
    return discord.Role(guild=SimpleNamespace(id=GUILD), state=MagicMock(), data=data)


def members_of(case: dict[str, Any]) -> list[Any]:
    """サーバーのメンバー（default は Bot と人、no_bot は人だけ、none は誰も居ない）。"""
    bot = SimpleNamespace(id=BOT, display_name="読み上げ係", bot=True)
    human = SimpleNamespace(id=HUMAN, display_name="表示名", bot=False)
    return {"default": [bot, human], "no_bot": [human], "none": []}[case.get("members", "default")]


def fake_guild(case: dict[str, Any], fake: FakeDiscord) -> Any:
    """例のサーバー。チャンネルとロールは本物と同じく ID（整数）で引く。"""
    channels = {channel_id: fake.channel(channel_id, kind) for channel_id, kind in CHANNELS.items()}
    roles = {ROLE: real_role(ROLE)}
    members = members_of(case)
    return SimpleNamespace(
        id=GUILD,
        name=case.get("guild_name", "Media Server"),
        member_count=case.get("member_count", 2),
        me=next((member for member in members if member.id == BOT), None),
        members=members,
        get_channel=channels.get,
        get_role=roles.get,
    )


class LogRecorder:
    """services.dev_test_notify の logger の代わり（run_test が残す文と引数を、そのまま覚える）。"""

    def __init__(self) -> None:
        """空で始める。"""
        self.lines: list[tuple[str, str, tuple[Any, ...]]] = []

    def warning(self, message: str, *args: Any) -> None:
        """警告を覚える。"""
        self.lines.append(("warning", message, args))

    def info(self, message: str, *args: Any) -> None:
        """情報を覚える。"""
        self.lines.append(("info", message, args))


def outcome_of(lines: list[tuple[str, str, tuple[Any, ...]]]) -> dict[str, Any]:
    """run_test が残した 1 行から、どうなったかを取り出す（送った: 送り先と結果の文。送れなかった: 理由の文）。"""
    if len(lines) != 1:
        raise SystemExit(f"run_test のログが 1 行でない: {lines!r}")
    level, message, args = lines[0]
    if level == "info" and " ch=%s " in message:
        return {"outcome": "sent", "channel": args[2], "result": args[3]}
    if level == "warning" and "へ送れませんでした" in message:
        return {"outcome": "skipped", "reason": args[2]}
    raise SystemExit(f"知らないログ: {lines!r}")


def frozen_clock(now: datetime) -> Any:
    """datetime の代わり（now() が例の時刻を返す）。"""

    class Frozen(datetime):
        """now() だけを止めた datetime。"""

        @classmethod
        def now(cls, tz: Any = None) -> Any:
            """例の時刻（tz があれば、その時刻帯に直す）。"""
            return now if tz is None else now.astimezone(tz)

    return Frozen


async def run_case(case: dict[str, Any], now: datetime) -> dict[str, Any]:
    """1 例を回し、どうなったか・したこと・終わったあとの設定を返す。"""
    from events import background_tasks
    from services import dev_test_notify, logging_service, sticky_service, tts_service

    write_settings(case.get("settings", {}))
    effects: list[Any] = []
    guild = fake_guild(case, FakeDiscord(effects))
    cached = case.get("guild", "cached") == "cached"
    bot = SimpleNamespace(get_guild=lambda guild_id: guild if cached and guild_id == GUILD else None)
    recorder = LogRecorder()

    async def synthesize(text: str, voice: str, rate: int) -> tuple[None, int]:
        """合成の API の代わり（渡されたものを残し、失敗を返す。キューには積まれない）。"""
        effects.append(["synth", text, voice, rate])
        return None, 0

    overrides = {GUILD: {"vc_channel_id": case["temp_vc"]}} if "temp_vc" in case else {}
    payload_text = payload_text_of(case)
    with (
        patch.object(dev_test_notify, "logger", recorder),
        patch.object(tts_service, "_synthesize", synthesize),
        patch.dict(tts_service._temp_overrides, overrides, clear=True),
        patch.object(logging_service, "datetime", frozen_clock(now)),
        patch.object(sticky_service, "logger", MagicMock()),
        patch.object(tts_service, "logger", MagicMock()),
    ):
        try:
            await background_tasks._signal_test_notify(bot, f"test_{case['kind']}", payload_text)
            outcome = outcome_of(recorder.lines)
        except Exception:  # noqa: BLE001 - 例外になることも基準に書く（Rust の Failed）
            outcome = {"outcome": "error"}
    return {
        "name": case["name"],
        "payload_text": payload_text,
        "outcome": outcome,
        "effects": effects,
        "after": stored_settings(),
    }


async def run_all(document: dict[str, Any]) -> list[dict[str, Any]]:
    """例を並びのまま 1 つずつ回す（スティッキーの排他は同じイベントループの上で作られる）。"""
    now = datetime.fromisoformat(document["now"])
    return [await run_case(case, now) for case in document["cases"]]


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る。"""
    check_cases(document)
    return {"generated_by": GENERATED_BY, "now": document["now"], "cases": asyncio.run(run_all(document))}


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    prepare_environment()
    document = json.loads(source.read_text(encoding="utf-8"))
    text = json.dumps(build(document), ensure_ascii=False, indent=1) + "\n"
    target.write_bytes(text.encode("utf-8"))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
