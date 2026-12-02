"""画面のスクリーンショット（tools/ui/screens.py）が使う、偽物の答えと、撮る場面の一覧。

標準ライブラリだけで動く（ブラウザもテンプレートの道具も要らない）。ここにあるのは「何を返すか・何を撮るか」で、
ブラウザを動かすところは screens.py にある。tests/test_ui_tools.py が、ここを確かめる。

■ 貴金属サイト（webapp/static）の API

本物の Web（rust/apps/web）と同じ形の答えを、決めた相場から作る。相場は乱数を使わずに作る（毎回同じ絵になる）。

■ 貴金属サイトの、無い URL の案内（docker/nginx/web-not-found.html）

nginx が返すファイルをそのまま返す（本番と同じく 404 で）。

■ 管理画面（webapp_admin）の API

Rust の管理画面のテストの基準（rust/apps/admin/tests/fixtures/*/expected.json）に入っている答えをそのまま返す。
基準は「本物のアプリが、その要求に返した答え」なので、画面は本番と同じ形のデータで描かれる。同じ道すじの答えが
いくつもあるときは、いちばん中身の多い 200 の答えを使う（設定が全部入った例を選ぶため）。

それだと「値を読み取れませんでした」の誤りつきの例（誤りの文のぶん長い）を選ぶ設定のパネルがあるので、そのパネルは
誤りの無い答えでも撮る（admin-app-<ID>-loaded）。場面の "answers" に、その場面だけ差し替える答えを書く。書き込みの
検証の誤り（422）を撮る場面は、基準（apps_write）の 422 の答えを "answers" に入れる。

■ 配信（/dlaudio）の案内のページ

配信は Rust が HTML を組み立てる（rust/apps/cdn/src/page.rs）ので、ここでは動かせない。Rust のテストの基準
（rust/apps/cdn/tests/fixtures/dlaudio/expected.json）に入っている答え（見出しと本文）をそのまま返す。基準は Rust の
テストが「本物の答えと同じ」と確かめているので、撮れる絵は本物のページと同じになる。
"""

from __future__ import annotations

import datetime
import json
import math
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

# 画面の「いま」（ブラウザの時計もこれに合わせる）。日本時間の 2026-11-30 12:00。
NOW = datetime.datetime(2026, 11, 30, 3, 0, 0, tzinfo=datetime.timezone.utc)
TODAY = datetime.date(2026, 11, 30)
# 相場の最後の日（その日の 0 時〔日本時間〕に取った値、という決まり）。
LAST_SNAPSHOT = datetime.date(2026, 11, 29)

# 本番と同じ https にする（ブラウザは https のページにだけ、通知・クリップボードなどの機能を出す）。要求は全部こちらで
# 答えるので、証明書も名前の解決も要らない。
WEB_ORIGIN = "https://web.test"
ADMIN_ORIGIN = "https://admin.test"

# 貴金属の、1 グラムの値段の中心・ゆれの幅・1 年の伸び。
METALS = {
    "gold": {"display_name": "金", "base": 21000.0, "swing": 620.0, "drift": 1900.0},
    "silver": {"display_name": "銀", "base": 262.0, "swing": 14.0, "drift": 31.0},
    "platinum": {"display_name": "プラチナ", "base": 7050.0, "swing": 260.0, "drift": -340.0},
}
PURITY = {
    "gold": [("24K", 1.0), ("22K", 0.9167), ("18K", 0.75), ("14K", 0.5833)],
    "silver": [("Sv1000", 1.0), ("Sv950", 0.95), ("Sv925", 0.925), ("Sv900", 0.9)],
    "platinum": [("Pt1000", 1.0), ("Pt950", 0.95), ("Pt900", 0.9), ("Pt850", 0.85)],
}
HISTORY_DAYS = 730


def price_on(metal: str, day: datetime.date) -> float:
    """その日の値段（決めた式から。乱数は使わない）。波を 3 つ重ねて、相場らしいゆれにする。"""
    spec = METALS[metal]
    offset = (LAST_SNAPSHOT - day).days
    phase = sum(ord(letter) for letter in metal) % 17
    wave = (
        math.sin((offset + phase) / 9.0)
        + 0.6 * math.sin((offset + 2 * phase) / 31.0)
        + 0.35 * math.sin((offset + 3 * phase) / 3.7)
    )
    trend = -spec["drift"] * offset / 365.0
    return round(spec["base"] + trend + spec["swing"] * wave / 1.95, 4)


def price_rows(metal: str, start: datetime.date, end: datetime.date) -> list[dict]:
    """start から end まで（両端を含む）の日ごとの値段。前の日との差つき。"""
    rows: list[dict] = []
    previous: float | None = None
    day = start
    while day <= end:
        price = price_on(metal, day)
        delta = None if previous is None else round(price - previous, 4)
        rows.append({"date": day.isoformat(), "price_per_gram": price, "delta_from_previous": delta})
        previous = price
        day += datetime.timedelta(days=1)
    return rows


def history(query: dict[str, list[str]]) -> dict:
    """GET /api/prices/history の答え（days・all・start と end のどれか）。"""
    end = LAST_SNAPSHOT
    earliest = end - datetime.timedelta(days=HISTORY_DAYS - 1)
    all_time = query.get("all", [""])[0] == "true"
    custom = "start" in query and "end" in query
    if all_time:
        start = earliest
    elif custom:
        start = max(datetime.date.fromisoformat(query["start"][0]), earliest)
        end = min(datetime.date.fromisoformat(query["end"][0]), end)
    else:
        days = int(query.get("days", ["30"])[0])
        start = max(end - datetime.timedelta(days=days - 1), earliest)
    metals = {metal: price_rows(metal, start, end) for metal in METALS}
    return {
        "timezone": "Asia/Tokyo",
        "snapshot_policy": "daily_at_jst_midnight",
        "range_start": start.isoformat(),
        "range_end": end.isoformat(),
        "days": (end - start).days + 1,
        "all_time": all_time,
        "custom_range": custom,
        "metals": metals,
        "latest": {metal: rows[-1] for metal, rows in metals.items() if rows},
    }


def forecast() -> dict:
    """GET /api/prices/forecast-weekly の答え（7 日ぶん）。"""
    result: dict = {}
    for metal, spec in METALS.items():
        start_price = price_on(metal, LAST_SNAPSHOT)
        step = spec["swing"] * 0.012
        daily = []
        previous = start_price
        for ahead in range(1, 8):
            day = TODAY + datetime.timedelta(days=ahead - 1)
            price = round(start_price + step * ahead, 2)
            spread = round(spec["swing"] * 0.11 * math.sqrt(ahead), 2)
            daily.append(
                {
                    "date": day.isoformat(),
                    "price_per_gram": price,
                    "delta_from_previous": round(price - previous, 2),
                    "lower_price_per_gram": round(price - spread, 2),
                    "upper_price_per_gram": round(price + spread, 2),
                }
            )
            previous = price
        last = daily[-1]
        result[metal] = {
            "start_price_per_gram": start_price,
            "projected_price_per_gram": last["price_per_gram"],
            "projected_change_pct_7d": round((last["price_per_gram"] / start_price - 1) * 100, 3),
            "confidence": 0.58,
            "implied_daily_return_pct": 0.031,
            "projected_lower_per_gram": last["lower_price_per_gram"],
            "projected_upper_per_gram": last["upper_price_per_gram"],
            "projected_lower_change_pct": round((last["lower_price_per_gram"] / start_price - 1) * 100, 3),
            "projected_upper_change_pct": round((last["upper_price_per_gram"] / start_price - 1) * 100, 3),
            "interval_prob": 0.8,
            "daily": daily,
            "drivers": ["現在価格(レンジの中心): 直近の終値", "為替(USD/JPY): 円安方向", "ニュース: やや強気"],
            "summary": "大きな変化はなさそうです。",
            "driver_breakdown": [
                {
                    "label": "現在価格(レンジの中心)",
                    "value_pct_per_day": None,
                    "role": "primary",
                    "detail": "直近の終値",
                },
                {"label": "為替(USD/JPY)", "value_pct_per_day": 0.02, "role": "tilt", "detail": "円安方向"},
                {"label": "ニュース", "value_pct_per_day": 0.011, "role": "tilt", "detail": "やや強気"},
            ],
        }
    return {
        "timezone": "Asia/Tokyo",
        "as_of_date": TODAY.isoformat(),
        "generated_at": "2026-11-29T21:05:00.250000+00:00",
        "horizon_days": 7,
        "model": {
            "name": "interval_rw_v1",
            "description": "現在価格を中心に、過去の7日変動分布から求めた80%予測区間を示すモデル。",
        },
        "signals": {
            "usd_jpy": {"available": True, "source": "Frankfurter (ECB)", "latest": 153.12, "weekly_change_pct": 1.07},
            "news": {
                "available": True,
                "source": "Google News RSS",
                "sentiment": {"gold": 0.2913, "silver": -0.3466, "platinum": 0.0},
                "article_counts": {"gold": 3, "silver": 1, "platinum": 0},
                "sample_headlines": {
                    "gold": ["Gold prices rise as dollar weakens", "金が続伸、円安を受けて"],
                    "silver": [],
                    "platinum": [],
                },
            },
            "llm": {
                "available": True,
                "source": "Groq",
                "model": "openai/gpt-oss-120b",
                "scores": {"gold": 0.4, "silver": -0.2, "platinum": 0.0},
                "confidences": {"gold": 0.6, "silver": 0.3, "platinum": 0.1},
                "rationales": {"gold": "安全資産への需要", "silver": "", "platinum": ""},
                "global_comment": "円安",
            },
            "interval": {"prob": 0.8, "tilt_max_pct_per_day": 0.15},
            "accuracy": {"available": True, "lookback_days": 14, "mean_abs_error_pct": {"gold": 1.25}},
        },
        "forecast": result,
    }


def purity_options() -> dict:
    """GET /api/purity/options の答え。"""
    return {
        "metals": {
            metal: {
                "display_name": METALS[metal]["display_name"],
                "purity": [{"grade": grade, "ratio": ratio} for grade, ratio in grades],
            }
            for metal, grades in PURITY.items()
        }
    }


def calculate(query: dict[str, list[str]]) -> tuple[int, dict]:
    """GET /api/prices/calculate の答え（状態, 中身）。知らない金属と、読めないグラム数は 422。"""
    metal = query.get("metal", [""])[0]
    try:
        grams = float(query.get("grams", [""])[0])
    except ValueError:
        return 422, {"detail": "グラム数を数字で入力してください。"}
    if metal not in METALS or not grams > 0:
        return 422, {"detail": "金属とグラム数を確かめてください。"}
    price = price_on(metal, LAST_SNAPSHOT)
    return 200, {
        "metal": metal,
        "display_name": METALS[metal]["display_name"],
        "snapshot_date": LAST_SNAPSHOT.isoformat(),
        "price_per_gram": price,
        "grams": grams,
        "pure_value": round(price * grams),
        "by_purity": {grade: round(price * grams * ratio) for grade, ratio in PURITY[metal]},
    }


def web_api(target: str) -> tuple[int, dict] | None:
    """貴金属サイトの API の答え（状態, 中身）。知らない道すじは None。"""
    parts = urlsplit(target)
    query = parse_qs(parts.query)
    if parts.path == "/api/prices/history":
        return 200, history(query)
    if parts.path == "/api/prices/forecast-weekly":
        return 200, forecast()
    if parts.path == "/api/purity/options":
        return 200, purity_options()
    if parts.path == "/api/prices/calculate":
        return calculate(query)
    if parts.path == "/api/push/public-key":
        return 200, {
            "enabled": False,
            "public_key": None,
            "notify_time_jst": "11:00",
            "reason": "画面の確かめ用の答えです（通知は使えません）。",
        }
    if parts.path == "/api/push/turnstile":
        # ボット除け（Turnstile）は確かめない（公開のキーを渡さない。画面は Turnstile を読まない）。
        return 200, {"site_key": None}
    return None


# 貴金属サイトの、無い URL の案内のページ（nginx が 404 で返すファイル）。
WEB_NOT_FOUND = Path("docker") / "nginx" / "web-not-found.html"
# 無い URL でも JSON の 404 を返す、予約の先頭（docker/nginx/sycs.conf.template と同じ並び）。
WEB_RESERVED = ("api", "docs", "redoc", "openapi.json", "health", "static", "manifest.webmanifest", "sw.js")


# ── 管理画面 ─────────────────────────────────────────────────────────

# 管理画面の API の答えを取り出す基準（rust/apps/admin/tests/fixtures/ の下の名前）。
ADMIN_GOLDENS = ("apps_read", "monitor", "users_state", "dev_local", "dev_remote", "sql_api")
ADMIN_FIXTURES = Path("rust") / "apps" / "admin" / "tests" / "fixtures"

SESSION = {
    "user": {"id": "111111111111111111", "username": "voldemort", "global_name": "ヴォルデモート卿", "avatar": None},
    "guild_id": 900000000000000001,
    "guild_name": "ホグワーツ魔法魔術学校",
    "guild_icon": None,
}
CSRF_TOKEN = "5c0ffee55c0ffee55c0ffee55c0ffee55c0ffee55c0ffee55c0ffee55c0ffee5"
INVITE_URL = "https://discord.com/api/oauth2/authorize?client_id=1&permissions=8&scope=bot+applications.commands"
GUILDS = [
    {"id": "900000000000000001", "name": "ホグワーツ魔法魔術学校", "icon": None},
    {"id": "900000000000000002", "name": "Slytherin & Co", "icon": None},
    {"id": "900000000000000003", "name": "😀 絵文字の部屋", "icon": None},
]

# 管理画面のページ（道すじ → テンプレートと、描くときに渡す値）。
# 値の形は、テンプレートの基準（rust/apps/admin/tests/fixtures/templates）の ctx と同じ。
ADMIN_PAGES: dict[str, dict] = {
    "/": {"template": "landing.html", "ctx": {"invite_url": INVITE_URL, "guild_count": 7}},
    "/guide": {"template": "guide.html", "ctx": {"invite_url": INVITE_URL}},
    "/privacy": {"template": "privacy.html", "ctx": {"invite_url": INVITE_URL}},
    "/terms": {"template": "terms.html", "ctx": {"invite_url": INVITE_URL}},
    "/admin/login": {"template": "login.html", "ctx": {"invite_url": INVITE_URL, "messages": []}},
    "/admin/login-with-messages": {
        "template": "login.html",
        "ctx": {
            "invite_url": None,
            "messages": [
                ["danger", "Discord 認証がキャンセルされました。"],
                ["warning", "管理者権限を持つサーバーが見つかりませんでした。"],
                ["info", "ログアウトしました。"],
                ["success", "保存しました"],
            ],
        },
    },
    "/admin/logout": {"template": "logout_confirm.html", "ctx": {}},
    "/admin/guilds": {"template": "guild_select.html", "ctx": {"guilds": GUILDS, "messages": []}},
    "/admin/guilds-empty": {
        "template": "guild_select.html",
        "ctx": {"guilds": [], "messages": [["warning", "管理者権限を持つサーバーが見つかりませんでした。"]]},
    },
    "/admin/overview": {"template": "shell.html", "ctx": {}},
    "/admin/no-such-page": {
        "template": "error.html",
        "status": 404,
        "ctx": {"code": 404, "message": "ページが見つかりません。", "description": None},
    },
    "/admin/error-500": {
        "template": "error.html",
        "status": 500,
        "ctx": {
            "code": 500,
            "message": "サーバーエラーが発生しました。",
            "description": "しばらく待ってから再試行してください。",
        },
    },
}

# テンプレートの url_for が引く表（rust/apps/admin/src/templates/globals.rs の ROUTE_MAP と同じ）。
ROUTE_MAP = {
    "landing": "/",
    "guide": "/guide",
    "privacy": "/privacy",
    "terms": "/terms",
    "login": "/admin/login",
    "oauth_start": "/admin/auth",
    "callback": "/admin/callback",
    "logout": "/admin/logout",
    "index": "/admin/",
    "admin_root": "/admin/",
    "guild_select": "/admin/guilds",
    "select_guild": "/admin/guilds/select",
    "overview": "/admin/overview",
    "static": "/static/{path}",
}


def url_for(name: str, **params: object) -> str:
    """テンプレートの url_for（点つきの名前は最後の部分で引く。表に無い名前は /名前）。"""
    short = name.rsplit(".", 1)[-1]
    found = ROUTE_MAP.get(short) or ROUTE_MAP.get(name.replace(".", "_")) or ROUTE_MAP.get(name) or f"/{name}"
    for key, value in params.items():
        found = found.replace("{" + key + "}", str(value))
    return found


def admin_api_answers(root: Path) -> list[tuple[str, str, str]]:
    """Rust のテストの基準に入っている、管理画面の API の GET の 200 の答え（道すじ・型・本文）。基準に書かれた順。"""
    answers: list[tuple[str, str, str]] = []
    for name in ADMIN_GOLDENS:
        path = root / ADMIN_FIXTURES / name / "expected.json"
        if not path.is_file():
            continue
        document = json.loads(path.read_text(encoding="utf-8"))
        for case in document.get("cases", []):
            steps = case.get("steps") or ([case] if "response" in case else [])
            for step in steps:
                request, response = step.get("request"), step.get("response")
                if not request or not response:
                    continue
                target = request.get("target") or ""
                body = response.get("body")
                wanted = request.get("method", "GET") == "GET" and response.get("status") == 200
                if not wanted or "/admin/api/" not in target or not isinstance(body, str):
                    continue
                kind = dict(response.get("headers", [])).get("content-type", "application/json")
                answers.append((urlsplit(target).path, kind, body))
    return answers


def admin_api_index(root: Path) -> dict[str, tuple[int, str, str]]:
    """管理画面の API の答え（道すじ → 状態・型・本文）。Rust のテストの基準から、GET の 200 を集める。"""
    index: dict[str, tuple[int, str, str]] = {}
    for route, kind, body in admin_api_answers(root):
        if route not in index or len(body) > len(index[route][2]):
            index[route] = (200, kind, body)
    return index


def admin_replies(root: Path, wanted: list[list[str]]) -> list[dict]:
    """書き込みの要求（POST）に、この順に返す答え。Rust のテストの基準の、名前を指した場合の最初の段から取る。

    wanted は [基準の名前, 場合の名前] の並び。撮る道具は、ふだん書き込みの要求に 405 を返す（同じ道すじでも、答えは
    要求の中身しだいで変わるので、道すじだけでは選べない）。押したあとの姿（結果の表・誤り）を撮る場面だけ、どの答えを
    返すかを名前で決めておく。要求に書いてある SQL（sql）も添える（撮る前に、エディタへ同じ SQL を入れるため）。
    見つからない名前は飛ばす（基準の無い木を撮るとき）。
    """
    replies: list[dict] = []
    documents: dict[str, dict] = {}
    for golden, name in wanted:
        if golden not in documents:
            path = root / ADMIN_FIXTURES / golden / "expected.json"
            documents[golden] = json.loads(path.read_text(encoding="utf-8")) if path.is_file() else {}
        case = next((case for case in documents[golden].get("cases", []) if case.get("name") == name), None)
        if case is None:
            continue
        step = (case.get("steps") or [case])[0]
        request, response = step.get("request") or {}, step.get("response") or {}
        if not isinstance(response.get("body"), str):
            continue
        try:
            sql = json.loads(request.get("body") or "{}").get("sql")
        except (ValueError, AttributeError):
            sql = None
        replies.append(
            {
                "method": request.get("method", "GET"),
                "path": urlsplit(request.get("target") or "").path,
                "status": response.get("status", 200),
                "kind": dict(response.get("headers", [])).get("content-type", "application/json"),
                "body": response["body"],
                "sql": sql if isinstance(sql, str) else None,
            }
        )
    return replies


def panel_errors(body: str) -> dict:
    """設定のパネルの答えの「値を読み取れなかった項目」（errors）。パネルの答えでなければ空。"""
    try:
        document = json.loads(body)
    except ValueError:
        return {}
    errors = document.get("errors") if isinstance(document, dict) else None
    return errors if isinstance(errors, dict) else {}


def admin_api_loaded(root: Path) -> dict[str, tuple[int, str, str]]:
    """値がふつうに入った、設定のパネルの答え（道すじ → 状態・型・本文）。

    admin_api_index はいちばん中身の多い答えを選ぶので、「値を読み取れませんでした」の誤りつきの例（誤りの文のぶん
    長い）を選ぶ道すじがある。その道すじだけ、誤りの無い答えのうち、いちばん中身の多いものを返す（値が入った姿も
    撮るため）。
    """
    index = admin_api_index(root)
    loaded: dict[str, tuple[int, str, str]] = {}
    for route, kind, body in admin_api_answers(root):
        if not panel_errors(index[route][2]) or panel_errors(body):
            continue
        if route not in loaded or len(body) > len(loaded[route][2]):
            loaded[route] = (200, kind, body)
    return loaded


# 書き込みの答え（検証の誤りの 422）を取り出す基準。撮る道具は書き込みを受けないので、ふだんは使わない。
ADMIN_WRITE_GOLDEN = "apps_write"


def admin_api_rejection(root: Path, case_name: str) -> tuple[int, str, str] | None:
    """Rust のテストの基準（apps_write）の、名前の付いた例が返した 422 の答え（状態・型・本文）。無ければ None。"""
    path = root / ADMIN_FIXTURES / ADMIN_WRITE_GOLDEN / "expected.json"
    if not path.is_file():
        return None
    for case in json.loads(path.read_text(encoding="utf-8")).get("cases", []):
        if case.get("name") != case_name:
            continue
        for step in case.get("steps") or [case]:
            response = step.get("response") or {}
            if response.get("status") == 422 and isinstance(response.get("body"), str):
                kind = dict(response.get("headers", [])).get("content-type", "application/json")
                return (422, kind, response["body"])
    return None


def app_ids(index: dict[str, tuple[int, str, str]]) -> list[str]:
    """スタートメニューに並ぶアプリの ID（/admin/api/apps の答えの順）。"""
    listing = index.get("/admin/api/apps")
    if listing is None:
        return []
    groups = json.loads(listing[2]).get("groups", [])
    return [app["id"] for group in groups for app in group.get("apps", [])]


# ── 配信の案内のページ ───────────────────────────────────────────────

CDN_GOLDEN = Path("rust") / "apps" / "cdn" / "tests" / "fixtures" / "dlaudio" / "expected.json"
# 撮る案内のページ（状態）。5 種類あるが、作りは同じなので 2 つだけ撮る。
CDN_STATUSES = (410, 404)
# 案内のページが読む CSS とスクリプト（URL → 管理画面の静的ファイルの置き場からの道すじ）。nginx が、管理画面の
# /static/ と同じファイルを /dlaudio/static/ の下からも返す（docker/nginx/sycs.conf.template と同じ並び）。
CDN_ASSETS = {
    "/dlaudio/static/app.css": "css/app.css",
    "/dlaudio/static/browser-check.js": "js/browser-check.js",
}


def cdn_pages(root: Path) -> dict[int, tuple[list[list[str]], str]]:
    """配信の案内のページ（状態 → 見出しと本文）。Rust のテストの基準から、状態ごとに最初の HTML の答えを取る。"""
    path = root / CDN_GOLDEN
    pages: dict[int, tuple[list[list[str]], str]] = {}
    if not path.is_file():
        return pages
    document = json.loads(path.read_text(encoding="utf-8"))
    for case in document.get("cases", []):
        for step in case.get("steps", []):
            response = step.get("response") or {}
            body = response.get("body")
            status = response.get("status")
            if not isinstance(body, str) or not body.lstrip().lower().startswith("<!doctype html>"):
                continue
            if isinstance(status, int) and status not in pages:
                pages[status] = (response.get("headers", []), body)
    return pages


# ── 上流に届かないときの案内のページ ─────────────────────────────────

# アプリ（管理画面・配信・Web）に届かないときに、nginx が自分で返す 502・503・504 の案内
# （docker/nginx/sycs.conf.template の error_page）。置き場ごとに 1 枚ずつある（読み込む CSS の場所が違う）。
GATEWAY_PAGES = {
    "admin": Path("docker") / "nginx" / "gateway-error-admin.html",
    "cdn": Path("docker") / "nginx" / "gateway-error-dlaudio.html",
    "web": Path("docker") / "nginx" / "gateway-error-web.html",
}
# ページの中の番号。本番では nginx の SSI が、実際の状態に置き換える。
GATEWAY_ECHO = '<!--# echo var="status" default="502" -->'
# 撮る道具には上流も nginx も無いので、決めた道すじ（…/__gateway/<番号>）で、同じ置き換えをして返す。
GATEWAY_ROUTE = "/__gateway/"
# 撮る場面（置き場 → 開くホスト・道すじの頭・番号）。
GATEWAY_SCENES = {
    "admin": (ADMIN_ORIGIN, "", 502),
    "cdn": (ADMIN_ORIGIN, "/dlaudio", 503),
    "web": (WEB_ORIGIN, "", 504),
}


def gateway_page(root: Path, kind: str, status: str) -> str | None:
    """上流に届かないときの案内のページ（番号を入れたもの）。ページが無い・番号でないなら None。"""
    path = root / GATEWAY_PAGES[kind]
    if not status.isdigit() or not path.is_file():
        return None
    return path.read_text(encoding="utf-8").replace(GATEWAY_ECHO, status)


# ── 撮る場面 ─────────────────────────────────────────────────────────

VIEWPORTS = {"desktop": (1440, 900), "mobile": (390, 844)}
# ウィンドウが開いたことの目印（閉じるボタン）。class は見た目の都合で変わるので、役割を書いた属性で探す。
WINDOW_READY = 'button[aria-label="閉じる"]'
SCHEMES = ("light", "dark")
# ウィンドウの中のタブ。1 つずつ押して、そのたびに撮る（タブの中身も絵に残すため）。
TABS = '[role="tab"]'
# 対応していないブラウザのふり（CSS の機能を聞かれたら「無い」と答える）。ページのスクリプトより先に入れる。
# browser-check.js が、画面の代わりに「使用できません」の案内を出すことを撮る。
OLD_BROWSER = "Object.defineProperty(window.CSS, 'supports', { value: function () { return false; } });"
# SQL エディタを操作したあとの姿（名前・すること・実行に返す答え〔sql_api の基準の場合の名前を、押す順に〕）。
#   result   … 値の種類がそろった結果の表（NULL・数・長い文字・JSON・配列）。窓は最大化して撮る
#   error    … SQL の誤り（状態・位置・詳細・ヒントが全部ある）
#   confirm  … 書き込みに切り替える前の、確かめのダイアログ
#   history  … 書き込みに切り替えて、コミットした文と、途中で誤った文を流したあとの履歴（成功と失敗の印）
#   tree     … 木で表を開いて列を出し、その表の定義（DDL）を出したところ（木はスマホ幅では畳むので、そこは押さない）
#   suggest  … エディタで打ちかけた名前の、入力補完の候補（Ctrl+Space）
SQL_SCENES = (
    # 列が多いので、窓を最大化してから流す（スマホ幅は、もとから画面いっぱい）
    ("admin-app-sql-result", ["maximize_window", "sql_run"], ["query_cells"]),
    ("admin-app-sql-error", ["sql_run"], ["query_error_all_fields"]),
    ("admin-app-sql-confirm", ["sql_write_mode"], []),
    (
        "admin-app-sql-history",
        ["sql_write_mode", "sql_confirm_write", "sql_run", "sql_run", "sql_history"],
        ["query_write_commit", "query_error_mid_batch"],
    ),
    ("admin-app-sql-tree", ["sql_open_table"], []),
    ("admin-app-sql-suggest", ["sql_suggest"], []),
)
# 設定のパネル（forms/panel.js）の、押したあとの姿（名前・アプリ・すること・書き込みに返す 422 の例の名前）。
#   dirty    … 値を書き換えて、保存していない（帯の文と、窓の題の印）
#   invalid  … 保存・追加に、検証の誤り（422）が返った（欄の下の赤い文・帯の文・知らせ）。422 の答えは、ブラウザの
#              コンソールに「Failed to load resource: … 422」と出る（わざと失敗させる場面なので、出てよい）
#   confirm  … 一覧の行を消す前の、確かめのダイアログ
PANEL_ACTION_SCENES = (
    ("admin-app-djaudio-dirty", "djaudio", ["edit_first_field"], None),
    ("admin-app-djaudio-invalid", "djaudio", ["edit_first_field", "save_panel"], ("PUT", "", "djaudio_out_of_range")),
    (
        "admin-app-news-feeds-invalid",
        "news-feeds",
        ["add_to_collection"],
        ("POST", "/collections/feeds", "news_add_invalid"),
    ),
    ("admin-app-reaction-roles-confirm", "reaction-roles", ["open_remove_confirm"], None),
)


def web_scenes(root: Path) -> list[dict]:
    """貴金属サイトと、案内のページ（無い URL・配信）と、対応していないブラウザの場面。"""
    listing: list[dict] = [
        {"name": "web-home", "url": f"{WEB_ORIGIN}/", "full_page": True},
        {"name": "web-index-html", "url": f"{WEB_ORIGIN}/index.html", "full_page": False},
        {"name": "web-faq-open", "url": f"{WEB_ORIGIN}/", "full_page": True, "actions": ["open_first_faq"]},
        {"name": "web-calculator", "url": f"{WEB_ORIGIN}/", "full_page": True, "actions": ["calculate_gold"]},
        # 開いたときにしか見えないもの（メニュー・全画面のグラフ・切り替えたあと・開いた節）。
        {"name": "web-range-menu", "url": f"{WEB_ORIGIN}/", "full_page": False, "actions": ["open_range_menu"]},
        {"name": "web-notify-menu", "url": f"{WEB_ORIGIN}/", "full_page": False, "actions": ["open_notify_menu"]},
        {"name": "web-chart-maximize", "url": f"{WEB_ORIGIN}/", "full_page": False, "actions": ["maximize_gold_chart"]},
        # 拡大表示から戻したあと・画面を狭めて戻したあと（グラフが元の幅に戻り、カードに収まっていることを、操作の中で
        # 測って確かめる。絵は、開いた直後と同じになるはず）。
        {"name": "web-chart-restored", "url": f"{WEB_ORIGIN}/", "full_page": False, "actions": ["restore_gold_chart"]},
        {"name": "web-window-narrowed", "url": f"{WEB_ORIGIN}/", "full_page": False, "actions": ["narrow_window"]},
        {"name": "web-summary-view", "url": f"{WEB_ORIGIN}/", "full_page": True, "actions": ["show_summary_view"]},
        # 配色の切り替えボタンを押したあと（OS の配色の逆になる。グラフの色も付け直る）。
        {"name": "web-theme-toggle", "url": f"{WEB_ORIGIN}/", "full_page": False, "actions": ["toggle_theme"]},
        {
            "name": "web-forecast-details",
            "url": f"{WEB_ORIGIN}/",
            "full_page": True,
            "actions": ["open_forecast_details"],
        },
    ]
    if (root / "webapp" / "static" / "browser-check.js").is_file():
        listing.append({"name": "web-unsupported", "url": f"{WEB_ORIGIN}/", "full_page": False, "init": OLD_BROWSER})
        listing.append(
            {"name": "admin-unsupported", "url": f"{ADMIN_ORIGIN}/admin/login", "full_page": False, "init": OLD_BROWSER}
        )
    if (root / WEB_NOT_FOUND).is_file():
        listing.append({"name": "web-not-found", "url": f"{WEB_ORIGIN}/no-such-page", "full_page": True})
    pages = cdn_pages(root)
    for status in CDN_STATUSES:
        if status in pages:
            listing.append({"name": f"cdn-{status}", "url": f"{ADMIN_ORIGIN}/dlaudio/ui/{status}", "full_page": True})
    # 上流に届かないときの案内（nginx が自分で返す 502・503・504）。置き場ごとに 1 つずつ、番号を替えて撮る。
    for kind, (origin, prefix, status) in GATEWAY_SCENES.items():
        if (root / GATEWAY_PAGES[kind]).is_file():
            url = f"{origin}{prefix}{GATEWAY_ROUTE}{status}"
            listing.append({"name": f"{kind}-gateway-error", "url": url, "full_page": True})
    return listing


def page_scenes() -> list[dict]:
    """管理画面の、テンプレート 1 枚で成り立つページ（公開ページ・ログインまわり・エラー）の場面。"""
    listing: list[dict] = []
    for route, page in ADMIN_PAGES.items():
        if page["template"] == "shell.html":
            continue
        name = "admin-" + (route.strip("/").replace("/", "-") or "landing")
        listing.append({"name": name, "url": f"{ADMIN_ORIGIN}{route}", "full_page": True})
    # ランディングの、スマホ用のナビを開いた状態（開いたナビは上の帯の下に重なるので、画面の分だけ撮る）。
    # パソコンの幅には開閉のボタンが無い（ナビが帯に並んでいる）ので、開かずにそのまま撮る。
    listing.append(
        {
            "name": "admin-landing-menu-open",
            "url": f"{ADMIN_ORIGIN}/",
            "full_page": False,
            "actions": ["open_landing_menu"],
        }
    )
    return listing


def wallpaper_scenes() -> list[dict]:
    """壁紙の場面（利用者ごとに選ぶ壁紙。操作は screens.py の「壁紙」の塊）。

    - admin-shell-wallpaper         壊れた値を覚えさせて開き直し（捨てて既定になる）、選ぶダイアログを開いた姿
    - admin-shell-wallpaper-picked  用意した壁紙（夕焼け）を選んで閉じ、開き直した姿（覚えた値が起動で敷かれる）
    - admin-shell-wallpaper-image   画像でないファイルで知らせが出るのを見てから、画像を選んで閉じ、開き直した姿
    """
    url = f"{ADMIN_ORIGIN}/admin/overview"
    return [
        {
            "name": "admin-shell-wallpaper",
            "url": url,
            "full_page": False,
            "actions": ["seed_broken_wallpaper", "open_wallpaper"],
        },
        {"name": "admin-shell-wallpaper-picked", "url": url, "full_page": False, "actions": ["pick_wallpaper"]},
        {"name": "admin-shell-wallpaper-image", "url": url, "full_page": False, "actions": ["pick_wallpaper_image"]},
    ]


def desktop_scenes(root: Path) -> list[dict]:
    """管理画面のデスクトップ（スタート・ウィンドウ・タスクバー）と、アプリごとのウィンドウの場面。"""
    overview = f"{ADMIN_ORIGIN}/admin/overview"
    listing: list[dict] = [
        {"name": "admin-shell-start", "url": overview, "full_page": False},
        {"name": "admin-shell-user-menu", "url": overview, "full_page": False, "actions": ["open_user_menu"]},
    ]
    ids = app_ids(admin_api_index(root))
    # デスクトップの操作のあとの姿（窓を最大化した・窓の上でスタートを開いた・動かす／開く／最小化／閉じるを
    # ひととおりした・小さな部品の見本）。中身が動かない（定期的に描き直さない）設定のパネルの窓を使う。
    if {"logging", "welcome", "vc-notify"} <= set(ids):
        for name, action in (
            ("admin-shell-maximized", "maximize_window"),
            ("admin-shell-window-start", "open_start_menu"),
            ("admin-shell-operate", "operate_windows"),
            ("admin-shell-parts", "show_parts"),
        ):
            listing.append(
                {
                    "name": name,
                    "url": f"{overview}#logging",
                    "full_page": False,
                    "wait_for": WINDOW_READY,
                    "actions": [action],
                }
            )
    for app_id in ids:
        listing.append(
            {
                "name": f"admin-app-{app_id}",
                "url": f"{overview}#{app_id}",
                "full_page": False,
                "wait_for": WINDOW_READY,
                "each": TABS,
            }
        )
    return listing + app_state_scenes(ids) + panel_scenes(root, ids, overview)


def app_state_scenes(ids: list[str]) -> list[dict]:
    """アプリの中で押したあとの姿の場面（書き込みの手前まで。消すボタンや実行のボタンの先は撮らない）。"""
    overview = f"{ADMIN_ORIGIN}/admin/overview"
    listing: list[dict] = []
    # 利用者 1 人の詳細を開いた・消す前の確かめのサーバー ID を打った。
    for app_id, name, action in (
        ("user-state", "admin-app-user-state-detail", "open_user_detail"),
        ("guild-data", "admin-app-guild-data-confirm", "type_guild_id"),
    ):
        if app_id in ids:
            listing.append(
                {
                    "name": name,
                    "url": f"{overview}#{app_id}",
                    "full_page": False,
                    "wait_for": WINDOW_READY,
                    "actions": [action],
                }
            )
    # 開発者パネルの、押したあとの姿（ギルドを選んだ・地震の一覧から選んだ・設定を表示した・ユーザーを調べた・
    # ログがテキストへ倒れた・書き込みが 405 で断られた）と、誤りと空の姿。どちらもタブを 1 つずつ押して撮る。
    if "dev" in ids:
        for name, action in (("admin-app-dev-operated", "operate_dev"), ("admin-app-dev-errors", "dev_errors")):
            listing.append(
                {
                    "name": name,
                    "url": f"{overview}#dev",
                    "full_page": False,
                    "wait_for": WINDOW_READY,
                    "actions": [action],
                    "each": TABS,
                }
            )
    if "sql" in ids:
        for name, actions, cases in SQL_SCENES:
            listing.append(
                {
                    "name": name,
                    "url": f"{overview}#sql",
                    "full_page": False,
                    "wait_for": WINDOW_READY,
                    "actions": actions,
                    "replies": [["sql_api", case] for case in cases],
                }
            )
    return listing


def panel_scenes(root: Path, ids: list[str], overview: str) -> list[dict]:
    """設定のパネル（forms/panel.js）の、値がふつうに入った姿と、押したあとの姿の場面。

    "answers" は、その場面だけ差し替える答え（「方法 道すじ」→ 状態・型・本文）。
    """
    listing: list[dict] = []
    # アプリの場面で「値を読み取れませんでした」の誤りつきの答えを選んだパネルは、値がふつうに入った答えでも撮る
    loaded = admin_api_loaded(root)
    for app_id in ids:
        route = f"/admin/api/apps/{app_id}"
        if route in loaded:
            listing.append(
                {
                    "name": f"admin-app-{app_id}-loaded",
                    "url": f"{overview}#{app_id}",
                    "full_page": False,
                    "wait_for": WINDOW_READY,
                    "each": TABS,
                    "answers": {f"GET {route}": loaded[route]},
                }
            )
    for name, app_id, actions, rejection in PANEL_ACTION_SCENES:
        if app_id not in ids:
            continue
        scene = {
            "name": name,
            "url": f"{overview}#{app_id}",
            "full_page": False,
            "wait_for": WINDOW_READY,
            "actions": actions,
        }
        if rejection:
            method, suffix, case_name = rejection
            answer = admin_api_rejection(root, case_name)
            if answer is None:  # 基準にその例が無い（撮っても、書き込みが 405 で返るだけの絵になる）
                continue
            scene["answers"] = {f"{method} /admin/api/apps/{app_id}{suffix}": answer}
        listing.append(scene)
    return listing


def scenes(root: Path) -> list[dict]:
    """撮る場面の一覧（名前・開く URL・開いたあとにすること・ページ全体を撮るか）。"""
    return web_scenes(root) + page_scenes() + desktop_scenes(root) + wallpaper_scenes()
