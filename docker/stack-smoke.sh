#!/bin/sh
# 本番と同じ docker-compose.yml で、Bot のほかの全部を一緒に立てて、nginx を通して届くことを確かめる。
# CI（.github/workflows/rust.yml の stack）が、同じ run で作ったばかりのイメージで回す。**手元の PC では回さない。**
#
#   sh docker/stack-smoke.sh
#
# なぜ要るか: イメージごとの確かめ（*-smoke.sh）は、1 つずつ別々に起こしている。本番は、compose のファイル 1 つで
# 全部を一緒に起こす（サービスどうしの名前・口・ボリューム・環境変数・起きる順）。そこが噛み合っていないと、
# イメージが 1 つずつ正しくても、本番で上げた瞬間に画面が出ない。**本番と同じ compose のファイルそのもの**を使って、
# 一緒に起こして確かめる。
#
# 見ること:
#
#   - 初期化のコンテナ（パスワード・利用者の状態の DB）が終わり、ほかが全部起きたままでいる
#   - 管理画面: nginx を通して、ログイン画面と静的ファイルが返る
#   - Web: nginx を通して、画面（index.html）・静的ファイル・/health・API・通知の公開鍵が返る。/docs は出さない
#   - 配信: 置き場のファイルが、nginx を通して落とせる（Rust の配信がリンクを確かめ、nginx が送る）
#   - /metrics: サーバーの中（Netdata の立場）からは読めて、全部のプロセスの死活が 1。**外から来た要求
#     （X-Forwarded-For に外の IP）は 403**（内部の数を外に出さない）
#   - バックアップ: 同じ Postgres・同じパスワードのファイルで、1 本取れている
#   - 空の DB から立てても、表ができている（相場の DB は Rust の Web が、設定の表は Rust の管理画面が作る。Python は
#     無い）。DB を読む API が答える
#
# Bot は立てない（Discord のトークンが要る）。外のサービスへは出ない（定期の仕事を止め、鍵は空）。
# イメージは、同じ run で作ったもの（`*_IMAGE` と `*_PULL_POLICY=never`。GHCR へは取りに行かない）。
set -eu

PROJECT=sycs-stack-smoke
ADMIN=http://127.0.0.1:5001
WEB=http://127.0.0.1:8001
TOKEN=0123456789abcdef0123456789abcdef
SERVICES="postgres valkey postgres-backup sycs-voldemort-admin sycs-voldemort-web sycs-voldemort-cdn sycs-voldemort-nginx"
RUNNING="sycs-voldemort-postgres sycs-voldemort-valkey sycs-voldemort-postgres-backup sycs-voldemort-admin sycs-voldemort-web sycs-voldemort-cdn sycs-voldemort-nginx"

export ADMIN_IMAGE=sycs-admin-rs:final ADMIN_PULL_POLICY=never
export WEB_IMAGE=sycs-web-rs:final WEB_PULL_POLICY=never
export CDN_IMAGE=sycs-cdn-rs:final CDN_PULL_POLICY=never
export NGINX_IMAGE=sycs-nginx:final NGINX_PULL_POLICY=never
export BACKUP_IMAGE=sycs-postgres-backup:final BACKUP_PULL_POLICY=never
# 鍵の類は確かめ用の値か空（外へは出ない）。空のものも書いておく（compose の「未設定」の警告を出さない）。
export DISCORD_BOT_TOKEN="" DISCORD_CLIENT_ID=0 DISCORD_CLIENT_SECRET=smoke-only ADMIN_FLASK_SECRET_KEY=""
export METALPRICE_API_KEY="" GROQ_API_KEY="" VIRUSTOTAL_API_KEY="" OPENAI_API_KEY=""
export VAPID_PUBLIC_KEY="" VAPID_PRIVATE_KEY=""
# 定期の仕事（取り込み・予測・通知。外の API へ出る）は動かさない。
export WEB_SCHEDULER_ENABLED=false
# 死活を早く確かめられるように、報告の間隔を短くする。バックアップは、起動のときに必ず 1 本取らせる。
export METRICS_REPORT_INTERVAL_SECONDS=5
export BACKUP_RUN_ON_START=always

work=$(mktemp -d)

compose() {
    docker compose -p "$PROJECT" -f docker-compose.yml "$@"
}

cleanup() {
    compose down -v --remove-orphans >/dev/null 2>&1 || true
    rm -rf "$work" 2>/dev/null || true
}
trap cleanup EXIT

fail() {
    echo "NG: $*"
    echo "--- docker ps"
    docker ps -a --format '{{.Names}}\t{{.Status}}' || true
    for name in sycs-voldemort-nginx sycs-voldemort-admin sycs-voldemort-web sycs-voldemort-cdn sycs-voldemort-postgres-backup; do
        echo "--- $name の出力"
        docker logs "$name" 2>&1 | tail -n 30 || true
    done
    exit 1
}

# fetch <URL> [curl の引数...]: 状態を $work/status、見出しを $work/headers、本文を $work/body に置く。
fetch() {
    url=$1
    shift
    curl -sS -o "$work/body" -D "$work/headers" -w '%{http_code}' "$@" "$url" > "$work/status" || fail "$url に届かない"
}

status_is() {
    [ "$(cat "$work/status")" = "$1" ] || fail "$2: 状態が $(cat "$work/status")（$1 のはず）: $(head -c 300 "$work/body")"
}

compose up -d $SERVICES || fail "compose up が失敗した"

# 起きるのを待つ（nginx を通して、管理画面のログイン画面と Web の /health が返るまで。90 秒まで）。
tries=0
until curl -fsS -o /dev/null "$ADMIN/admin/login" 2>/dev/null && curl -fsS -o /dev/null "$WEB/health" 2>/dev/null; do
    tries=$((tries + 1))
    [ "$tries" -lt 90 ] || fail "90 秒待っても、nginx を通して管理画面と Web に届かない"
    sleep 1
done

# 1. 初期化のコンテナは終わり（終了コード 0）、ほかは全部起きたまま。
for name in sycs-voldemort-postgres-secret-init sycs-voldemort-postgres-user-state-init; do
    code=$(docker inspect -f '{{.State.ExitCode}}' "$name" 2>/dev/null || echo missing)
    [ "$code" = "0" ] || fail "$name の終了コードが $code（0 のはず）"
done
for name in $RUNNING; do
    [ "$(docker inspect -f '{{.State.Running}}' "$name" 2>/dev/null)" = "true" ] || fail "$name が起きていない"
    # ホストに口を出しているのは nginx だけ（`docker port` は、出している口が無ければ何も書かない）。
    ports=$(docker port "$name" 2>/dev/null || true)
    if [ "$name" = "sycs-voldemort-nginx" ]; then
        echo "$ports" | grep -q '^5001/tcp -> .*:5001$' || fail "nginx がホストの 5001 を持っていない: $ports"
        echo "$ports" | grep -q '^8000/tcp -> .*:8001$' || fail "nginx がホストの 8001 を持っていない: $ports"
    else
        [ -z "$ports" ] || fail "$name がホストに口を出している: $ports"
    fi
done
echo "1. 全部起きた（ホストに口を出しているのは nginx だけ）"

# 2. 管理画面（nginx → Rust の管理画面）。静的ファイルは nginx が返す。
fetch "$ADMIN/admin/login"
status_is 200 "/admin/login"
grep -q '<title>ログイン - SYCS Voldemort</title>' "$work/body" || fail "/admin/login: ログイン画面の題が無い"
fetch "$ADMIN/static/css/base.css"
status_is 200 "管理画面の /static/css/base.css"
fetch "$ADMIN/admin/users/state"
status_is 303 "/admin/users/state（ログインしていない）"
echo "2. 管理画面: ログイン画面と静的ファイルが返り、ログインしていなければログイン画面へ送る"

# 3. Web（画面と静的ファイルは nginx、/health と /api は nginx → Rust の Web）。
fetch "$WEB/"
status_is 200 "Web の /"
grep -q -i '<!doctype html>' "$work/body" || fail "Web の /: index.html が返っていない"
fetch "$WEB/static/styles.css"
status_is 200 "Web の /static/styles.css"
fetch "$WEB/health"
status_is 200 "Web の /health"
[ "$(cat "$work/body")" = '{"status":"ok"}' ] || fail "Web の /health: 本文が $(cat "$work/body")"
fetch "$WEB/api/purity/options"
status_is 200 "/api/purity/options"
grep -q '^{"metals":{"gold":{"display_name":"金",' "$work/body" || fail "/api/purity/options: 金の行から始まっていない"
fetch "$WEB/api/push/public-key"
status_is 200 "/api/push/public-key"
grep -E -q '"enabled":true,"public_key":"[A-Za-z0-9_-]{87}"' "$work/body" \
    || fail "/api/push/public-key: 公開鍵が配られていない（$(cat "$work/body")）"
fetch "$WEB/docs"
status_is 404 "Web の /docs"
echo "3. Web: 画面・静的ファイル・/health・API・通知の公開鍵が返る（/docs は 404）"

# 4. 配信（置き場のファイルを、Rust の配信がリンクを確かめて、nginx が送る）。置き場は Bot と同じボリューム。
expires=$(($(date +%s) + 3600))
docker exec sycs-voldemort-cdn sh -c "
    set -eu
    mkdir -p /app/data/djaudio_cache
    printf 'ID3-stack-0123456789' > /app/data/djaudio_cache/$TOKEN.mp3
    printf '{\"token\": \"$TOKEN\", \"guild_id\": \"999\", \"title\": \"t\", \"filename\": \"Stack Test.mp3\", \"extension\": \".mp3\", \"expires_at\": $expires}' \
        > /app/data/djaudio_cache/$TOKEN.json
" || fail "置き場にファイルを置けない"
fetch "$ADMIN/dlaudio/files/999/$TOKEN"
status_is 200 "配信のリンク"
[ "$(cat "$work/body")" = "ID3-stack-0123456789" ] || fail "配信のリンク: 中身が違う"
fetch "$ADMIN/dlaudio/files/999/short"
status_is 404 "形の違う配信のリンク"
echo "4. 配信: 置き場のファイルが nginx を通して落とせる"

# 5. /metrics。サーバーの中から（Netdata の立場。X-Forwarded-For なし）は読めて、全部のプロセスの死活が 1。
tries=0
while :; do
    fetch "$ADMIN/metrics"
    if [ "$(cat "$work/status")" = "200" ] \
        && grep -q '^sycs_up{app="admin"} 1' "$work/body" \
        && grep -q '^sycs_up{app="cdn"} 1' "$work/body" \
        && grep -q '^sycs_up{app="web-1"} 1' "$work/body"; then
        break
    fi
    tries=$((tries + 1))
    [ "$tries" -lt 40 ] || fail "/metrics: 40 秒待っても admin・cdn・web-1 の死活が 1 にならない: $(grep '^sycs_up' "$work/body" || head -c 300 "$work/body")"
    sleep 1
done
# 外から来た要求（Cloudflare のトンネルは、見に来た人の IP を X-Forwarded-For に付ける）には見せない。
fetch "$ADMIN/metrics" -H 'X-Forwarded-For: 203.0.113.5'
status_is 403 "外からの /metrics"
echo "5. /metrics: 中からは読めて死活が全部 1、外からは 403"

# 6. バックアップ（compose の Postgres・パスワードのファイル・ボリュームで、1 本取れている）。
tries=0
until docker exec sycs-voldemort-postgres-backup sh -c 'test -s /backups/status.json' 2>/dev/null; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || fail "60 秒待っても、バックアップの status.json が書かれない"
    sleep 1
done
docker exec sycs-voldemort-postgres-backup cat /backups/status.json | grep -q '"result": "ok"' \
    || fail "バックアップの result が ok でない: $(docker exec sycs-voldemort-postgres-backup cat /backups/status.json)"
docker exec sycs-voldemort-postgres-backup sh -c 'ls /backups/user_state_audit-*.dump >/dev/null' \
    || fail "利用者の状態の DB のバックアップが無い"
echo "6. バックアップが 1 本取れている（DB 2 つ）"

# 7. 空の DB から立てても、表ができている（Python は無い。相場の DB は Rust の Web が、設定の表は Rust の管理画面が、
#    起動のときに作る）。定期の仕事を止めた Web（WEB_SCHEDULER_ENABLED=false）でも作ること。
query() {
    docker exec sycs-voldemort-postgres psql -U metal_user -d "$1" -tA -c "$2" 2>/dev/null || true
}
tries=0
until [ "$(query metal_prices 'SELECT version_num FROM alembic_version')" = "0005" ] \
    && [ "$(query user_state_audit 'SELECT version FROM bot_settings_state WHERE id = 1')" = "1" ]; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || fail "60 秒待っても、空の DB に表ができない（相場の版: $(query metal_prices 'SELECT version_num FROM alembic_version')・設定の版: $(query user_state_audit 'SELECT version FROM bot_settings_state WHERE id = 1')）"
    sleep 1
done
docker exec sycs-voldemort-web sh -c 'grep -q "空の DB だったので、表を作って版を 0005 にしました" /app/data/logs/web.log' \
    || fail "web.log に、表を作った行が無い"
# DB を読む API が答える（表が無ければ 500）。行はまだ無いので、どの金属も空。
fetch "$WEB/api/prices/history"
status_is 200 "/api/prices/history（空の表）"
grep -q '"metals":{"gold":\[\],"silver":\[\],"platinum":\[\]}' "$work/body" \
    || fail "/api/prices/history: 空の表の答えでない: $(head -c 300 "$work/body")"
echo "7. 空の DB に表ができていて（相場は 0005・設定は版 1）、DB を読む API が答える"

echo "OK: compose のファイルのとおりに全部を一緒に起こして、nginx を通して届く"
