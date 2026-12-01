#!/bin/sh
# Rust の管理画面のイメージを、本番の compose と同じ付け方で起こして、画面が返ることを確かめる。
# CI（.github/workflows/rust.yml の admin-image）が、作ったばかりのイメージで回す。**手元の PC では回さない。**
#
#   sh docker/admin-rs-smoke.sh <管理画面のイメージ>
#
# 見るのは「イメージの作り」だけ（答えの中身が Python と同じかは、基準との突き合わせのテストが見ている）:
#
#   - compose と同じく、command を付けずに（ENTRYPOINT のまま）起動する
#   - 読み取り専用のルート・/tmp と /app/data だけ書ける、で動く（compose の read_only・tmpfs・ボリューム）
#   - テンプレートが入っている（ログイン画面が出る）
#   - 静的ファイルが入っている（`?v=` に、ファイルの時刻と大きさが付く）。ただしファイルそのものは返さない（返すのは nginx）
#   - Postgres に届かず秘密鍵のファイルも無いときは、その場限りの鍵で動き（警告を出す）、ファイルを作らない（鍵は
#     user_state_audit の表に置く。表の外で新しい鍵を残さない）。ログを SETTINGS_DIR/logs に JST で書く
#   - 止めると（SIGTERM）、自分で終わる（compose の再デプロイで、10 秒待たされて殺されない）
#
# Postgres・Valkey・Discord は立てない（管理画面は、どれにも届かなくても起動して、ログイン画面を返す）。
set -eu

IMAGE=$1
NAME=sycs-admin-smoke
BASE=http://127.0.0.1:18511

work=$(mktemp -d)

cleanup() {
    docker rm -fv "$NAME" >/dev/null 2>&1 || true
    rm -rf "$work" 2>/dev/null || true
}
trap cleanup EXIT

fail() {
    echo "NG: $*"
    echo "--- コンテナの出力"
    docker logs "$NAME" 2>&1 | tail -n 40 || true
    echo "--- admin.log"
    docker exec "$NAME" sh -c 'tail -n 40 /app/data/logs/admin.log' 2>&1 || true
    exit 1
}

# fetch <URL> [curl の引数...]: 状態を $work/status、見出しを $work/headers、本文を $work/body に置く。
fetch() {
    url=$1
    shift
    curl -sS -o "$work/body" -D "$work/headers" -w '%{http_code}' "$@" "$url" > "$work/status" || fail "$url に届かない"
}

# 環境変数は、compose の sycs-voldemort-admin が渡すもののうち、起動に効くもの。/app/data は tmpfs にする
# （本番はボリューム。ここで runner の置き場を付けると、root のファイルが残って消せない）。
# Postgres と Valkey は、誰も待ち受けていない口を指す（届かないまま動くことも見る）。
docker run -d --name "$NAME" --read-only --tmpfs /tmp --tmpfs /app/data \
    -p 127.0.0.1:18511:5001 \
    -e TZ=Asia/Tokyo \
    -e SETTINGS_DIR=/app/data \
    -e ADMIN_PORT=5001 \
    -e FLASK_SECURE_COOKIES=false \
    -e DISCORD_CLIENT_ID=0 \
    -e DISCORD_CLIENT_SECRET=smoke-only \
    -e DISCORD_REDIRECT_URI=http://localhost:5001/admin/callback \
    -e DISCORD_BOT_TOKEN= \
    -e VALKEY_URL=redis://127.0.0.1:1/0 \
    -e POSTGRES_HOST=127.0.0.1 \
    -e POSTGRES_PORT=1 \
    -e POSTGRES_DB=metal_prices \
    -e POSTGRES_USER=metal_user \
    -e POSTGRES_PASSWORD=smoke-only \
    -e USER_STATE_POSTGRES_DB=user_state_audit \
    -e BACKUP_STATUS_FILE=/backups/status.json \
    "$IMAGE" >/dev/null

# 起動を待つ（30 秒まで）。
tries=0
until curl -sf -o /dev/null "$BASE/admin/login"; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || fail "30 秒待っても /admin/login が返らない"
    [ "$(docker inspect -f '{{.State.Running}}' "$NAME" 2>/dev/null)" = "true" ] || fail "コンテナが止まった"
    sleep 0.5
done
echo "1. 起動した"

# 2. ログイン画面（テンプレートが入っている）。
fetch "$BASE/admin/login"
[ "$(cat "$work/status")" = "200" ] || fail "/admin/login: 状態が $(cat "$work/status")"
grep -q '<title>ログイン - SYCS Voldemort</title>' "$work/body" || fail "/admin/login: ログイン画面の題が無い"
echo "2. ログイン画面が出る"

# 3. 静的ファイルの版（static が入っていれば「版-時刻-大きさ」の形。入っていなければ「版」だけになる）。
grep -E -q '/static/[^"]+\?v=[^"&-]+-[0-9a-f]+-[0-9a-f]+"' "$work/body" \
    || fail "/admin/login: 静的ファイルの ?v= に時刻と大きさが付いていない（イメージに webapp_admin/static が無い？）"
echo "3. 静的ファイルの版に、時刻と大きさが付いている"

# 4. 静的ファイルそのものは返さない（nginx が返す）。
fetch "$BASE/static/css/app.css"
[ "$(cat "$work/status")" = "404" ] || fail "/static/css/app.css: 状態が $(cat "$work/status")（404 のはず）"
echo "4. /static のファイルは返さない（404）"

# 5. ログインしていなければ、ログイン画面へ送る。
fetch "$BASE/admin/users/state"
[ "$(cat "$work/status")" = "303" ] || fail "/admin/users/state: 状態が $(cat "$work/status")（303 のはず）"
tr -d '\r' < "$work/headers" | grep -i -q '^location: /admin/login$' || fail "/admin/users/state: Location が /admin/login でない"
echo "5. ログインしていなければ /admin/login へ送る"

# 6. 秘密鍵（Postgres に届かないので、その場限り。ファイルは作らない）とログ（SETTINGS_DIR の下。時刻は JST）。
#    表に置いた鍵をファイルにも書くことは、Postgres を立てる docker/stack-smoke.sh が見る。
if docker exec "$NAME" sh -c 'test -e /app/data/.admin_session_secret'; then
    fail "Postgres に届かないのに、秘密鍵のファイルを作った（あとで表の鍵と食い違う）"
fi
docker exec "$NAME" sh -c 'grep -q "一時キーを使用します" /app/data/logs/admin.log' || fail "admin.log に、その場限りの鍵の警告が無い"
docker exec "$NAME" sh -c 'grep -q "管理画面を起動します" /app/data/logs/admin.log' || fail "admin.log に起動の行が無い"
[ "$(docker exec "$NAME" date +%Z)" = "JST" ] || fail "コンテナの時刻が JST でない（tzdata が無い？）"
echo "6. Postgres に届かなければ秘密鍵はその場限り（ファイルを作らない）。ログを SETTINGS_DIR に書く（JST）"

# 7. 止めると、自分で終わる（docker stop は 10 秒待って殺す。殺されると終了コードは 137）。
docker stop -t 10 "$NAME" >/dev/null
code=$(docker inspect -f '{{.State.ExitCode}}' "$NAME")
[ "$code" = "0" ] || fail "止めたときの終了コードが $code（0 のはず）"
echo "7. 止めると自分で終わる（終了コード 0）"

echo "OK: Rust の管理画面のイメージは、compose と同じ付け方で動く"
