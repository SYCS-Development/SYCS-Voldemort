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
#   - 初期化のコンテナ（パスワード・利用者の状態と受け渡しの DB）が終わり、ほかが全部起きたままでいる
#   - 管理画面: nginx を通して、ログイン画面と静的ファイルが返る
#   - Web: nginx を通して、画面（index.html）・静的ファイル・/health・API・通知の公開鍵が返る。/docs は出さない
#   - 配信: sycs_runtime の表（djaudio_entry・djaudio_chunk）に入れたファイルが、nginx を通して落とせる（Rust の配信が
#     表から塊ずつ流す。Range が塊の境目をまたいでも合う）。古い置き場のファイルも落とせる（配信がリンクを確かめ、
#     nginx が送る）
#   - /metrics: サーバーの中（Netdata の立場）からは読めて、全部のプロセスの死活が 1。**外から来た要求
#     （X-Forwarded-For に外の IP）は 403**（内部の数を外に出さない）
#   - 稼働状況ページへ送る係（statuspage-report）: compose の名前のまま、管理画面・Web・/metrics・Postgres に届いて
#     測れている。鍵は空なので、測るだけで Statuspage へは出ない
#   - バックアップ: 同じ Postgres・同じパスワードのファイルで、1 本取れている
#   - 空の DB から立てても、表ができている（相場の DB は Rust の Web が、設定の表は Rust の管理画面が作る。Python は
#     無い）。DB を読む API が答える
#   - **復元の通し稽古**: 印を入れてバックアップを取り、環境をボリュームごと消し、docs/BACKUP.ja.md の 3.3
#     （まっさらなホストへ全部戻す）を書いてあるとおりに通して、相場・設定・通知の鍵・管理画面の秘密鍵が元どおりに
#     なる。**手順を変えたら、文書と、ここの 8.・9. を一緒に変えること**（tests/test_compose_images.py が、同じ文を
#     流しているかを見る）
#
# Bot は立てない（Discord のトークンが要る）。外のサービスへは出ない（定期の仕事を止め、鍵は空）。
# イメージは、同じ run で作ったもの（`*_IMAGE` と `*_PULL_POLICY=never`。GHCR へは取りに行かない）。
set -eu

PROJECT=sycs-stack-smoke
ADMIN=http://127.0.0.1:5001
WEB=http://127.0.0.1:8001
TOKEN=0123456789abcdef0123456789abcdef
DB_TOKEN=fedcba9876543210fedcba9876543210
SERVICES="postgres valkey postgres-backup sycs-voldemort-admin sycs-voldemort-web sycs-voldemort-cdn sycs-voldemort-nginx statuspage-report"
RUNNING="sycs-voldemort-postgres sycs-voldemort-valkey sycs-voldemort-postgres-backup sycs-voldemort-admin sycs-voldemort-web sycs-voldemort-cdn sycs-voldemort-nginx sycs-voldemort-statuspage-report"

export ADMIN_IMAGE=sycs-admin-rs:final ADMIN_PULL_POLICY=never
export WEB_IMAGE=sycs-web-rs:final WEB_PULL_POLICY=never
export CDN_IMAGE=sycs-cdn-rs:final CDN_PULL_POLICY=never
export NGINX_IMAGE=sycs-nginx:final NGINX_PULL_POLICY=never
export BACKUP_IMAGE=sycs-postgres-backup:final BACKUP_PULL_POLICY=never
export STATUSPAGE_IMAGE=sycs-statuspage-report:final STATUSPAGE_PULL_POLICY=never
# 鍵の類は確かめ用の値か空（外へは出ない）。空のものも書いておく（compose の「未設定」の警告を出さない）。
export DISCORD_BOT_TOKEN="" DISCORD_CLIENT_ID=0 DISCORD_CLIENT_SECRET=smoke-only ADMIN_FLASK_SECRET_KEY=""
export METALPRICE_API_KEY="" GROQ_API_KEY="" VIRUSTOTAL_API_KEY="" OPENAI_API_KEY=""
export VAPID_PUBLIC_KEY="" VAPID_PRIVATE_KEY=""
# 定期の仕事（取り込み・予測・通知。外の API へ出る）は動かさない。
export WEB_SCHEDULER_ENABLED=false
# 死活を早く確かめられるように、報告の間隔を短くする。バックアップは、起動のときに必ず 1 本取らせる。
export METRICS_REPORT_INTERVAL_SECONDS=5
# 稼働状況ページへ送る係は、鍵を空にして測るだけにする（Statuspage へは出ない）。確かめる間隔も短くする。
export STATUSPAGE_API_KEY="" STATUSPAGE_INTERVAL_SECONDS=5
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
    for name in sycs-voldemort-nginx sycs-voldemort-admin sycs-voldemort-web sycs-voldemort-cdn sycs-voldemort-postgres-backup sycs-voldemort-statuspage-report; do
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

# 起きるのを待つ（nginx を通して、管理画面のログイン画面と Web の /health が返るまで。90 秒まで）。
wait_until_up() {
    tries=0
    until curl -fsS -o /dev/null "$ADMIN/admin/login" 2>/dev/null && curl -fsS -o /dev/null "$WEB/health" 2>/dev/null; do
        tries=$((tries + 1))
        [ "$tries" -lt 90 ] || fail "90 秒待っても、nginx を通して管理画面と Web に届かない"
        sleep 1
    done
}

compose up -d $SERVICES || fail "compose up が失敗した"
wait_until_up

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
fetch "$ADMIN/static/css/app.css"
status_is 200 "管理画面の /static/css/app.css"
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
fetch "$WEB/fdfsdfd"
status_is 404 "Web の無い URL"
grep -q 'ページが見つかりません' "$work/body" || fail "Web の無い URL: 案内のページが返っていない"
echo "3. Web: 画面・静的ファイル・/health・API・通知の公開鍵が返る（/docs と、無い URL は 404）"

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
# 表の札（Bot が入れるのと同じ形。塊は 8 バイトずつ: 「ID3-db-r」「ow-01234」「567」）。表は、上で配信が最初に
# 尋ねたときに作っている。
docker exec sycs-voldemort-postgres psql -U metal_user -d sycs_runtime -v ON_ERROR_STOP=1 -q     -c "INSERT INTO djaudio_entry (token, guild_id, title, source_url, filename, extension, size_bytes, chunk_size, expires_at) VALUES ('$DB_TOKEN', '999', 't', 'https://example.invalid/', 'DB Test.mp3', '.mp3', 19, 8, extract(epoch FROM now()) + 3600)"     -c "INSERT INTO djaudio_chunk (token, seq, data) VALUES ('$DB_TOKEN', 0, convert_to('ID3-db-r', 'UTF8')), ('$DB_TOKEN', 1, convert_to('ow-01234', 'UTF8')), ('$DB_TOKEN', 2, convert_to('567', 'UTF8'))"     >/dev/null || fail "表に DJAudio の札を入れられない（配信が表を作っていない？）"
fetch "$ADMIN/dlaudio/files/999/$DB_TOKEN"
status_is 200 "表の配信のリンク"
[ "$(cat "$work/body")" = "ID3-db-row-01234567" ] || fail "表の配信のリンク: 中身が違う: $(head -c 100 "$work/body")"
grep -qi '^accept-ranges: bytes' "$work/headers" || fail "表の配信のリンク: Accept-Ranges が無い"
grep -qi '^content-length: 19' "$work/headers" || fail "表の配信のリンク: Content-Length が 19 でない"
grep -qi '^x-accel-redirect:' "$work/headers" && fail "表の配信のリンク: X-Accel-Redirect が外に出ている"
fetch "$ADMIN/dlaudio/files/999/$DB_TOKEN" -H 'Range: bytes=6-10'
status_is 206 "表の配信のリンクの Range"
[ "$(cat "$work/body")" = "-row-" ] || fail "表の配信のリンクの Range: 中身が違う: $(cat "$work/body")"
fetch "$ADMIN/dlaudio/files/999/$DB_TOKEN" -H 'Range: bytes=19-'
status_is 416 "表の配信のリンクの範囲の外"
echo "4. 配信: 表のファイルと置き場のファイルが nginx を通して落とせる（表は Range も）"

# 5. /metrics。サーバーの中から（Netdata の立場。X-Forwarded-For なし）は読めて、全部のプロセスの死活が 1。
#    Web の心拍は hb:web:<台>（台はコンテナの HOSTNAME）で、sycs_up{app="web"} と台ごとの sycs_instance_up に出る。
tries=0
while :; do
    fetch "$ADMIN/metrics"
    if [ "$(cat "$work/status")" = "200" ] \
        && grep -q '^sycs_up{app="admin"} 1' "$work/body" \
        && grep -q '^sycs_up{app="cdn"} 1' "$work/body" \
        && grep -q '^sycs_up{app="web"} 1' "$work/body" \
        && grep -q '^sycs_instance_up{app="web",instance="[^"]*"} 1' "$work/body"; then
        break
    fi
    tries=$((tries + 1))
    [ "$tries" -lt 40 ] || fail "/metrics: 40 秒待っても admin・cdn・web の死活が 1 にならない: $(grep '^sycs_up' "$work/body" || head -c 300 "$work/body")"
    sleep 1
done
# 外から来た要求（Cloudflare のトンネルは、見に来た人の IP を X-Forwarded-For に付ける）には見せない。
fetch "$ADMIN/metrics" -H 'X-Forwarded-For: 203.0.113.5'
status_is 403 "外からの /metrics"
# 稼働状況ページへ送る係（statuspage-report）も、compose の名前のまま管理画面・Web・/metrics・Postgres に届いている。
# ここで見ているのは、その係の既定の URL・Web に名乗る Host・/metrics の許可範囲（METRICS_ALLOWED_CIDRS）・Postgres の
# つなぎ先とパスワードのファイルが、この compose と噛み合っていること。Bot は立てていないので、Bot の行は /metrics に
# 無い（unknown）。
tries=0
until docker logs sycs-voldemort-statuspage-report 2>&1 | grep -qF "見えた状態: Bot=unknown 管理画面=up Web=up 配信=up DB=up"; do
    tries=$((tries + 1))
    [ "$tries" -lt 40 ] || fail "statuspage-report: 40 秒待っても、管理画面・Web・配信・DB が up に見えない: $(docker logs sycs-voldemort-statuspage-report 2>&1 | tail -n 5)"
    sleep 1
done
docker logs sycs-voldemort-statuspage-report 2>&1 | grep -qF "STATUSPAGE_API_KEY が空なので、測るだけで Statuspage へは送らない" \
    || fail "statuspage-report: 鍵が空なのに、送らないと言っていない"
echo "5. /metrics: 中からは読めて死活が全部 1、外からは 403（稼働状況ページへ送る係にも、同じものが見えている）"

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
# 受け渡しの DB（sycs_runtime）は、init のコンテナが作っていて、3 本目のダンプになっている。
docker exec sycs-voldemort-postgres-backup sh -c 'ls /backups/sycs_runtime-*.dump >/dev/null' \
    || fail "受け渡しの DB のバックアップが無い（init が作っていない？）"
echo "6. バックアップが 1 本取れている（DB 3 つ）"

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

# 8. 復元の通し稽古の前半（docs/BACKUP.ja.md）。戻せたかを見分ける印を入れ、鍵を控え、バックアップを取り直して、
#    ホストの外へ持ち出す（同 5.）。そのあと、この環境をボリュームごと消す（ディスクが死んだ、のつもり）。
change() {
    docker exec sycs-voldemort-postgres psql -U metal_user -d "$1" -v ON_ERROR_STOP=1 -q -c "$2" >/dev/null \
        || fail "印を入れられない（$1）: $2"
}
# 相場の DB には、きのうの金の値段を 1 行。設定の DB には、サーバー 1 つぶんの設定と、進んだ版（空から始めた 1 と区別する）。
change metal_prices "INSERT INTO metal_price_daily (metal_key, metal_code, snapshot_date, price_per_gram) VALUES ('gold', 'XAU', (now() AT TIME ZONE 'Asia/Tokyo')::date - 1, 12345.6789)"
change user_state_audit "INSERT INTO bot_settings_guild (guild_key, data) VALUES ('999', '{\"drill\": true}')"
change user_state_audit "UPDATE bot_settings_state SET version = 7 WHERE id = 1"
key_before=$(curl -fsS "$WEB/api/push/public-key") || fail "通知の公開鍵を控えられない"
secret_before=$(docker exec sycs-voldemort-admin cat /app/data/.admin_session_secret) || fail "管理画面の秘密鍵を控えられない"

# バックアップを取り直す（コンテナを起こし直すと、BACKUP_RUN_ON_START=always で 1 本取る）。
backup_count() {
    docker exec sycs-voldemort-postgres-backup sh -c 'ls /backups/files-*.tar.gz 2>/dev/null | wc -l' 2>/dev/null || echo 0
}
newest_backup() {
    docker exec sycs-voldemort-postgres-backup sh -c 'ls -t /backups/files-*.tar.gz 2>/dev/null | head -n 1' 2>/dev/null || true
}
count_before=$(backup_count)
compose restart postgres-backup >/dev/null 2>&1 || fail "バックアップのコンテナを起こし直せない"
tries=0
until [ "$(backup_count)" -gt "$count_before" ] \
    && docker exec sycs-voldemort-postgres-backup grep -q "$(basename "$(newest_backup)")" /backups/status.json 2>/dev/null; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || fail "60 秒待っても、取り直したバックアップができない"
    sleep 1
done
docker exec sycs-voldemort-postgres-backup grep -q '"result": "ok"' /backups/status.json \
    || fail "取り直したバックアップの result が ok でない"
listing=$(docker exec sycs-voldemort-postgres-backup tar tzf "$(newest_backup)")
for wanted in ./secrets/private_key.pem ./secrets/public_key.txt ./data/.admin_session_secret; do
    echo "$listing" | grep -q "^$wanted\$" || fail "取り直したバックアップに $wanted が入っていない: $listing"
done
# 持ち出す（文書の 5. と同じ。ボリュームの名前の頭は、compose のプロジェクトの名前）。
docker run --rm -v "${PROJECT}_postgres_backups:/backups:ro" -v "$work:/out" alpine:3.21 \
    tar czf /out/sycs-backups.tar.gz -C /backups . || fail "バックアップを持ち出せない"
compose down -v --remove-orphans >/dev/null 2>&1 || fail "古い環境を消せない"
echo "8. 印を入れてバックアップを取り直し、持ち出して、環境をボリュームごと消した"

# 9. 復元の通し稽古の後半（docs/BACKUP.ja.md の 3.3「まっさらなホストへ全部戻す」を、書いてあるとおりに）。
# 9-1. DB とバックアップのコンテナだけを先に起こす。**起動のときのバックアップは止める**（空の DB のバックアップが
#      「いちばん新しい」ものになり、下の手順がそれを戻してしまう）。
export BACKUP_RUN_ON_START=never
compose up -d postgres postgres-backup || fail "新しい環境の Postgres を起こせない"
# 9-2. 持ち出した tar を、新しい postgres_backups のボリュームへ戻す。
docker run --rm -v "${PROJECT}_postgres_backups:/backups" -v "$work:/in:ro" alpine:3.21 \
    tar xzf /in/sycs-backups.tar.gz -C /backups || fail "持ち出した tar を戻せない"
# 9-3. ロール（足しているときだけ要る手順）。metal_user の行は落とす（流すと、新しいクラスタのパスワードが、古い環境の
#      ものに書き換わって、新しいパスワードのファイルで入れなくなる）。
compose exec -T postgres-backup sh -c '
    export PGPASSWORD="$(cat /shared/postgres_password)"
    grep -v "^ALTER ROLE metal_user " "$(ls -t /backups/globals-*.sql | head -n 1)" \
        | psql -h postgres -U metal_user -d postgres -q' >/dev/null 2>&1 || fail "ロールを戻せない"
# 9-4. 中身を戻す（新しいパスワードで、ネットワーク越しに入れること。9-3 のあとでも入れる）。
compose exec -T postgres-backup sh -c '
    set -eu
    export PGPASSWORD="$(cat /shared/postgres_password)"
    for db in metal_prices user_state_audit sycs_runtime; do
        f="$(ls -t /backups/$db-*.dump | head -n 1)"
        [ -n "$f" ] || { echo "ダンプが無いので飛ばす: $db"; continue; }
        echo "戻す: $f"
        pg_restore -h postgres -U metal_user -d "$db" --clean --if-exists --no-owner --single-transaction "$f"
    done' || fail "DB を戻せない"
# 9-5. VAPID の鍵と、管理画面の秘密鍵を戻す（同 3.2。使い捨てのコンテナで、ボリュームへ直に入れる）。
docker run --rm \
    -v "${PROJECT}_postgres_backups:/backups:ro" \
    -v "${PROJECT}_shared_secrets:/shared" \
    -v "${PROJECT}_app_data:/app/data" \
    alpine:3.21 sh -c '
        set -eu
        mkdir -p /tmp/restore /shared/vapid
        tar xzf "$(ls -t /backups/files-*.tar.gz | head -n 1)" -C /tmp/restore
        cp -p /tmp/restore/secrets/private_key.pem /tmp/restore/secrets/public_key.txt /shared/vapid/
        cp -p /tmp/restore/data/.admin_session_secret /app/data/' || fail "鍵を戻せない"
# 9-6. 残りを起こす（バックアップのコンテナも、既定の if-stale に戻って作り直される）。
unset BACKUP_RUN_ON_START
compose up -d $SERVICES || fail "戻したあとの compose up が失敗した"
wait_until_up

# 戻ったことを確かめる。相場は、nginx を通して API に出る。設定は、版が進んだまま（空から始めた 1 ではない）。
fetch "$WEB/api/prices/history"
status_is 200 "/api/prices/history（戻したあと）"
grep -q '"price_per_gram":12345.6789' "$work/body" \
    || fail "戻したあとの /api/prices/history に、印の値段が無い: $(head -c 400 "$work/body")"
[ "$(query user_state_audit 'SELECT version FROM bot_settings_state WHERE id = 1')" = "7" ] \
    || fail "設定の版が戻っていない（$(query user_state_audit 'SELECT version FROM bot_settings_state WHERE id = 1')）"
[ "$(query user_state_audit "SELECT data::text FROM bot_settings_guild WHERE guild_key = '999'")" = '{"drill": true}' ] \
    || fail "サーバーの設定が戻っていない"
[ "$(curl -fsS "$WEB/api/push/public-key")" = "$key_before" ] || fail "通知の公開鍵が、戻す前と違う（登録済みの端末に届かなくなる）"
[ "$(docker exec sycs-voldemort-admin cat /app/data/.admin_session_secret)" = "$secret_before" ] \
    || fail "管理画面の秘密鍵が、戻す前と違う"
# Web は、戻した表をそのまま使う（作り直さない）。
docker exec sycs-voldemort-web sh -c 'grep -q "DB の表の版は 0005 です" /app/data/logs/web.log' \
    || fail "戻したあとの web.log に、版を読んだ行が無い"
if docker exec sycs-voldemort-web sh -c 'grep -q "空の DB だったので" /app/data/logs/web.log'; then
    fail "戻した DB を、Web が空と見て作り直した"
fi
echo "9. まっさらな環境へ、文書の手順のとおりに戻せる（相場・設定・通知の鍵・管理画面の秘密鍵）"

# 10. 文書の注意書きが本当であること（最後に見る。ここから先、この環境の DB には入れなくなる）。
#     ロールのファイルを、metal_user の行を落とさずにそのまま流すと、metal_user のパスワードが古い環境のものに
#     書き換わり、新しいパスワードのファイルでは入れなくなる。これが起きなくなったら（pg_dumpall がパスワードを
#     書かなくなった、など）、9-3 の grep と文書の注意は要らなくなるので、ここが落ちて知らせる。
login() {
    compose exec -T postgres-backup sh -c '
        export PGPASSWORD="$(cat /shared/postgres_password)"
        psql -h postgres -U metal_user -d postgres -tA -c "SELECT 1"' 2>/dev/null || true
}
[ "$(login)" = "1" ] || fail "戻したあと、新しいパスワードで入れない（9-3 で書き換わった？）"
compose exec -T postgres-backup sh -c '
    export PGPASSWORD="$(cat /shared/postgres_password)"
    psql -h postgres -U metal_user -d postgres -q -f "$(ls -t /backups/globals-*.sql | head -n 1)"' >/dev/null 2>&1 || true
[ "$(login)" != "1" ] || fail "ロールをそのまま流しても、新しいパスワードで入れた（文書の注意と 9-3 の grep が要らなくなった？）"
echo "10. ロールをそのまま流すと、新しいパスワードで入れなくなる（文書の注意のとおり。だから metal_user の行を落とす）"

echo "OK: compose のファイルのとおりに全部を一緒に起こして、nginx を通して届く"
