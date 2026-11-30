"""Rust のテストが読む基準（fixtures）を、本番と同じ Python で作り直す。

CI の Fixtures（.github/workflows/fixtures.yml）が回す。作り直したあとに git の差分が出たら、
基準がリポジトリの Python と食い違っている（Python を直したのに基準を作り直していない、など）。
作り直したものは、CI の Autofix がそのままブランチに積む（docs/CI.ja.md の 3.）。

**手元の PC では回さない**（重いので。本人の指示 2026-11-28）。CI の中では、リポジトリの直下が
/app にある前提で動く（生成の道具が sys.path に /app を足すため。CI はリンクを張る）。

使い方（CI の中）:
    python tools/fixtures/regen.py               # 全部
    python tools/fixtures/regen.py chat user_state   # 名前で絞る

空の Postgres が要るものは、PG_ADMIN_DSN（postgresql://…/postgres）で、作り直すたびに新しい
データベースを作って渡す（前の作り直しの行が残ると、基準が変わる）。

ここに無い基準（地震・DJAudio・読み上げ など）は、まだ CI で作り直していない。作り方は各 fixtures の
generate*.py の先頭の説明にある。足すときは GENERATORS に 1 行足す。
"""

import asyncio
import os
import subprocess
import sys
from pathlib import Path
from urllib.parse import urlsplit, urlunsplit

ROOT = Path(__file__).resolve().parents[2]
F = "rust/apps/bot/tests/fixtures"

# (名前, 作業ディレクトリ, 引数, 標準出力の書き先〔None なら道具が自分で書く〕, 空の Postgres が要るか)
GENERATORS = [
    ("url_safety", ".", ["rust/crates/sycs-core/tests/fixtures/url_safety/generate.py"], None, False),
    ("message_security", f"{F}/message_security", ["generate.py", "cases.json"], "expected.jsonl", False),
    # スパムの「同じ内容」の比べ方に使う casefold の表（Rust の src に置く。rust-09 の S3）。
    ("casefold", ".", [f"{F}/message_security/generate_casefold.py"], "rust/apps/bot/src/security_casefold.tsv", False),
    ("chat", f"{F}/chat", ["generate.py", "cases.json"], "expected.jsonl", False),
    (
        "user_state",
        ".",
        [f"{F}/user_state/generate.py", f"{F}/user_state/cases.json"],
        f"{F}/user_state/expected.json",
        True,
    ),
    (
        "user_state_sync",
        ".",
        [f"{F}/user_state_sync/generate.py", f"{F}/user_state_sync/cases.json"],
        f"{F}/user_state_sync/expected.json",
        True,
    ),
    # Bot のステータス欄（B12）: 本物の _format_status_text と、discord.py が送る op 3 の文字と、本物の psutil に偽物の
    # /proc を読ませた CPU とメモリの割合の並び（引数なしの cpu_percent() の差の起点）。道具が自分の隣に書き出す。
    ("bot_status_text", ".", [f"{F}/status_text/generate.py"], None, False),
    # 開発者パネルの通知テスト（B13-signals）: 本物の services/dev_test_notify.py に偽物のサーバーと
    # 合成の API を渡し、送ったもの・理由と結果の文・書き戻した設定を書く。道具が自分の隣に書き出す。
    ("bot_dev_test_notify", ".", [f"{F}/dev_test_notify/generate.py"], None, False),
    # 管理画面（rust/apps/admin）: 設定パネルの定義の書き出し（schema.json）と、API の基準（expected.json）。
    # どちらも道具が自分の隣に書き出す（標準出力は使わない）。
    ("admin_schema", ".", ["rust/apps/admin/tests/fixtures/schema/generate.py"], None, False),
    ("admin_users_state", ".", ["rust/apps/admin/tests/fixtures/users_state/generate.py"], None, False),
    # 管理画面の骨組み（A1）: セッションの Cookie と秘密鍵、エラーの答え・経路・確かめ・回数の制限・数とインシデント。
    ("admin_session", ".", ["rust/apps/admin/tests/fixtures/session/generate.py"], None, False),
    ("admin_errors", ".", ["rust/apps/admin/tests/fixtures/errors/generate.py"], None, False),
    # 信頼するプロキシの読み方（uvicorn の ProxyHeadersMiddleware。Rust の web の土台 sycs-web。W0）。
    ("web_proxy", ".", ["rust/crates/sycs-web/tests/fixtures/proxy/generate.py"], None, False),
    # 配信（/dlaudio/。管理画面のアプリに入っている dlaudio_router。Rust の apps/cdn。W1・rust-07）。
    ("cdn_dlaudio", ".", ["rust/apps/cdn/tests/fixtures/dlaudio/generate.py"], None, False),
    # Web（rust/apps/web）: API の基準（expected.json）。道具が自分の隣に書き出す（W3 の下ごしらえ）。
    ("web_prices_calculate", ".", ["rust/apps/web/tests/fixtures/prices_calculate/generate.py"], None, False),
    # Web の純度の一覧と /health、それを通して見る層（経路・許すホスト・レート制限の数える相手。W3-1）。
    ("web_purity_options", ".", ["rust/apps/web/tests/fixtures/purity_options/generate.py"], None, False),
    # Web の nginx が自分で返すもの（W3-2。/static/…・書き換えた index.html と sw.js・受け皿など）。
    # 読むのは docker/nginx/web_golden.py（smoke.sh が、作ったばかりの nginx のイメージに当てる）。
    ("web_static_files", ".", ["rust/apps/web/tests/fixtures/static_files/generate.py"], None, False),
    ("web_shell", ".", ["rust/apps/web/tests/fixtures/web_shell/generate.py"], None, False),
    # Web の値段の履歴（/api/prices/history。偽物の置き場。W3-3）と、値段の置き場の Postgres の読み方
    # （空の Postgres に Alembic で表を作り、行を入れて snapshot_service の 3 つを呼ぶ。W3-3）。
    # どちらも道具が自分の隣に書き出す。
    ("web_prices_history", ".", ["rust/apps/web/tests/fixtures/prices_history/generate.py"], None, False),
    ("web_store_pg", ".", ["rust/apps/web/tests/fixtures/store_pg/generate.py"], None, True),
    # Web のプッシュ通知（W3-7）: /api/push/* の 3 本（偽物の購読の表と名前の引き方）、VAPID の鍵の読み方・作り方・
    # subject と py_vapid の秘密鍵の読み方（テスト用の鍵）、購読の表の Postgres の読み書き（空の Postgres）。
    ("web_push_api", ".", ["rust/apps/web/tests/fixtures/push_api/generate.py"], None, False),
    ("web_vapid_keys", ".", ["rust/apps/web/tests/fixtures/vapid_keys/generate.py"], None, False),
    ("web_push_store_pg", ".", ["rust/apps/web/tests/fixtures/push_store_pg/generate.py"], None, True),
    # Web の予測の計算（純粋な関数。W3-4）: forecast_for_metal・部品・Python の数の振る舞い・libm の控え。
    ("web_forecast_pure", ".", ["rust/apps/web/tests/fixtures/forecast_pure/generate.py"], None, False),
    # W3-5: 値段のまとめ取り（偽物の MetalpriceAPI に本物の metal_service を当てる）と、定期の仕事の時刻
    # （本物の APScheduler と webapp/app.py の _build_scheduler）。どちらも道具が自分の隣に書き出す。
    ("core_metalprice", ".", ["rust/crates/sycs-core/tests/fixtures/metalprice/generate.py"], None, False),
    ("web_scheduler", ".", ["rust/apps/web/tests/fixtures/scheduler/generate.py"], None, False),
    # W3-6: 予測の材料の読み方とプロンプト（偽の Frankfurter・Google News と差し替えた Groq）・予測の API（偽物の
    # 置き場）・保存と答え合わせ（空の Postgres）・通し（空の Postgres と偽物）。道具が自分の隣に書き出す。
    ("web_forecast_signals", ".", ["rust/apps/web/tests/fixtures/forecast_signals/generate.py"], None, False),
    ("web_forecast_weekly_api", ".", ["rust/apps/web/tests/fixtures/forecast_weekly_api/generate.py"], None, False),
    ("web_forecast_store_pg", ".", ["rust/apps/web/tests/fixtures/forecast_store_pg/generate.py"], None, True),
    ("web_forecast_e2e", ".", ["rust/apps/web/tests/fixtures/forecast_e2e/generate.py"], None, True),
    # W3-8: Web Push の送り方（偽物の Push サービスに本物の pywebpush を当てる。テスト用の鍵と決めた乱数）と、
    # 日次の配信と起動時のテスト（空の Postgres と偽物の Push サービス）。どちらも道具が自分の隣に書き出す。
    ("web_webpush", ".", ["rust/apps/web/tests/fixtures/webpush/generate.py"], None, False),
    ("web_push_dispatch_pg", ".", ["rust/apps/web/tests/fixtures/push_dispatch_pg/generate.py"], None, True),
    # 管理画面のテンプレート（minijinja が Jinja2・markupsafe と同じ HTML を書くか。A2）。道具が自分の隣に書き出す。
    ("admin_templates", ".", ["rust/apps/admin/tests/fixtures/templates/generate.py"], None, False),
    # 管理画面の利用者の状態の読み出し（A4）。空の Postgres に行を入れて作る。道具が自分の隣に書き出す。
    ("admin_users_state_db", ".", ["rust/apps/admin/tests/fixtures/users_state_db/generate.py"], None, True),
    # 管理画面のログインとサーバー選択（偽物の Discord に当てる。A3）と、user_still_admin の権限の組み立て。
    ("admin_auth", ".", ["rust/apps/admin/tests/fixtures/auth/generate.py"], None, False),
    ("admin_check", ".", ["rust/apps/admin/tests/fixtures/admin_check/generate.py"], None, False),
    # 管理画面の設定パネルの読む側（偽物の Discord・TTS に当てる。A5）と、値を読む関数（設定の JSON → 答え）。
    ("admin_apps_read", ".", ["rust/apps/admin/tests/fixtures/apps_read/generate.py"], None, False),
    ("admin_getters", ".", ["rust/apps/admin/tests/fixtures/getters/generate.py"], None, False),
    # 管理画面の設定パネルの書く側（A6）: 入力の検証の表と、書く要求の答え・書いたあとの設定（SQLite に向けた本物の
    # settings_pg の置き場と偽物の Discord・TTS）。どちらも道具が自分の隣に書き出す。
    ("admin_validation", ".", ["rust/apps/admin/tests/fixtures/validation/generate.py"], None, False),
    ("admin_apps_write", ".", ["rust/apps/admin/tests/fixtures/apps_write/generate.py"], None, False),
    # 管理画面の監視（A7）: /admin/api/metrics・incidents と整形の関数・/proc の読み方・監視の巡回（monitor）、
    # Netdata が読む /metrics の接続元の判定と本文（prometheus）。どちらも道具が自分の隣に書き出す。
    ("admin_monitor", ".", ["rust/apps/admin/tests/fixtures/monitor/generate.py"], None, False),
    ("admin_prometheus", ".", ["rust/apps/admin/tests/fixtures/prometheus/generate.py"], None, False),
    # 管理画面の開発者パネルのうち中で済むもの（A8）: 概要・ログ・設定の書き出しと取り込み・DJAudio のキャッシュ・
    # Bot への依頼（偽物の Discord と、SQLite に向けた本物の dev_signals・settings_pg）。道具が自分の隣に書き出す。
    ("admin_dev_local", ".", ["rust/apps/admin/tests/fixtures/dev_local/generate.py"], None, False),
    # 管理画面の SQL エディタ（A10）: 純粋な関数（sql_split）、5 本の経路を偽物の接続で（sql_api）、型ごとのセルと
    # 読み取り専用・打ち切り・止めるを本物の Postgres で（sql_cells。空の Postgres が要る）。
    ("admin_sql_split", ".", ["rust/apps/admin/tests/fixtures/sql_split/generate.py"], None, False),
    ("admin_sql_api", ".", ["rust/apps/admin/tests/fixtures/sql_api/generate.py"], None, False),
    ("admin_sql_cells", ".", ["rust/apps/admin/tests/fixtures/sql_cells/generate.py"], None, True),
    # 管理画面の開発者パネルのうち外へ出るもの（A9）: P2P地震情報・Discord への送信と転記・ニュースの即時送信・
    # チャンネルと利用者の参照（Discord・P2P地震情報・RSS・Groq は 1 つの偽物が兼ねる）。
    # 道具が自分の隣に書き出す。
    ("admin_dev_remote", ".", ["rust/apps/admin/tests/fixtures/dev_remote/generate.py"], None, False),
    # R2-schema（表を作る役を Rust へ）: 相場の DB の表の形（空の Postgres に本物の Alembic で作る）と、
    # 設定の 2 つの表の形と空から始めた行・読み書き（空の Postgres に本物の settings_pg で作る）。
    # どちらも道具が自分の隣に書き出す。
    ("web_schema", ".", ["rust/apps/web/tests/fixtures/schema/generate.py"], None, True),
    ("core_settings_schema", ".", ["rust/crates/sycs-core/tests/fixtures/settings_schema/generate.py"], None, True),
]


async def _create_database(admin_dsn: str, name: str) -> None:
    """空のデータベースを作る（同じ名前があれば消してから）。"""
    import asyncpg

    conn = await asyncpg.connect(admin_dsn)
    try:
        await conn.execute(f'DROP DATABASE IF EXISTS "{name}"')
        await conn.execute(f'CREATE DATABASE "{name}"')
    finally:
        await conn.close()


def _fresh_dsn(name: str) -> str:
    """その基準のための空のデータベースを作り、SQLAlchemy（asyncpg）の接続先を返す。"""
    admin = os.environ.get("PG_ADMIN_DSN")
    if not admin:
        raise SystemExit("PG_ADMIN_DSN が無い（空の Postgres が要る基準を作り直せない）")
    database = f"regen_{name}"
    asyncio.run(_create_database(admin, database))
    parts = urlsplit(admin)
    return urlunsplit(("postgresql+asyncpg", parts.netloc, f"/{database}", "", ""))


def run(name: str, cwd: str, args: list[str], stdout: str | None, needs_pg: bool) -> bool:
    """1 つの基準を作り直す。うまくいけば True。"""
    env = dict(os.environ)
    if needs_pg:
        env["USER_STATE_POSTGRES_DSN"] = _fresh_dsn(name)
    where = ROOT / cwd
    print(f"== {name}", flush=True)
    if stdout is None:
        done = subprocess.run([sys.executable, *args], cwd=where, env=env)
    else:
        with open(where / stdout, "wb") as out:
            done = subprocess.run([sys.executable, *args], cwd=where, env=env, stdout=out)
    if done.returncode != 0:
        print(f"{name}: 作り直しに失敗した（終了コード {done.returncode}）", flush=True)
        return False
    return True


def main(names: list[str]) -> int:
    """名前で絞った基準（無ければ全部）を作り直す。1 つでも失敗したら 1 を返す。"""
    known = {g[0] for g in GENERATORS}
    unknown = [n for n in names if n not in known]
    if unknown:
        print(f"知らない名前: {', '.join(unknown)}（あるのは {', '.join(sorted(known))}）")
        return 2
    ok = True
    for name, cwd, args, stdout, needs_pg in GENERATORS:
        if names and name not in names:
            continue
        ok = run(name, cwd, args, stdout, needs_pg) and ok
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
