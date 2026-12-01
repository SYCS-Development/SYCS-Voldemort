#!/bin/sh
# Rust の Web のイメージを、本番の compose と同じ付け方で起こして、API が答えることを確かめる。
# CI（.github/workflows/rust.yml の web-app-image）が、作ったばかりのイメージで回す。**手元の PC では回さない。**
#
#   sh docker/web-rs-smoke.sh <Web のイメージ>
#
# 見るのは「イメージの作り」だけ（答えの中身が Python と同じかは、基準との突き合わせのテストが見ている）:
#
#   - compose と同じく、command を付けずに（ENTRYPOINT のまま）起動する
#   - 読み取り専用のルート・/tmp と /app/data と /shared だけ書ける、で動く（compose の read_only・tmpfs・ボリューム）
#   - /health と、DB に触らない API（純度の一覧）が答える
#   - Postgres に届かず VAPID の鍵のファイルも無いときは、新しい鍵を作らずに通知を無効のまま起動する（鍵は
#     metal_prices の表に置く。表の外で新しい鍵を使い始めない）。表に置いた鍵をファイルにも書くことは、Postgres を
#     立てる docker/stack-smoke.sh が見る
#   - 画面と静的ファイルは返さない（返すのは nginx）
#   - ログを SETTINGS_DIR/logs に JST で書く
#   - 止めると（SIGTERM）、自分で終わる（compose の再デプロイで、10 秒待たされて殺されない）。定期の仕事の担当が
#     DB を待っている最中でも
#
# Postgres・Valkey は立てない（Web は、どちらにも届かなくても起動して、/health と純度の一覧を返す。定期の仕事は、
# 表の版を確かめられるまで始めない）。外（MetalpriceAPI・Groq・Web Push の送り先）へは 1 回も出ない。
set -eu

IMAGE=$1
NAME=sycs-web-smoke
BASE=http://127.0.0.1:18512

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
    echo "--- web.log"
    docker exec "$NAME" sh -c 'tail -n 40 /app/data/logs/web.log' 2>&1 || true
    exit 1
}

# fetch <URL> [curl の引数...]: 状態を $work/status、見出しを $work/headers、本文を $work/body に置く。
fetch() {
    url=$1
    shift
    curl -sS -o "$work/body" -D "$work/headers" -w '%{http_code}' "$@" "$url" > "$work/status" || fail "$url に届かない"
}

# 環境変数は、compose の sycs-voldemort-web が渡すもののうち、起動に効くもの。/app/data と /shared は tmpfs にする
# （本番はボリューム。ここで runner の置き場を付けると、root のファイルが残って消せない）。
# Postgres と Valkey は、誰も待ち受けていない口を指す（届かないまま動くことも見る）。パスワードのファイルは無い
# （本番は postgres-secret-init が作る。無ければ既定の文字で組み立てるだけで、起動は止まらない）。
docker run -d --name "$NAME" --read-only --tmpfs /tmp --tmpfs /app/data --tmpfs /shared \
    -p 127.0.0.1:18512:8000 \
    -e TZ=Asia/Tokyo \
    -e METALPRICE_API_KEY= \
    -e GROQ_API_KEY= \
    -e POSTGRES_HOST=127.0.0.1 \
    -e POSTGRES_PORT=1 \
    -e POSTGRES_DB=metal_prices \
    -e POSTGRES_USER=metal_user \
    -e POSTGRES_PASSWORD_FILE=/shared/postgres_password \
    -e VALKEY_URL=redis://127.0.0.1:1/0 \
    -e WEB_SCHEDULER_ENABLED=true \
    -e APP_ROOT_PATH= \
    -e APP_PUBLIC_PATH=/ \
    -e VAPID_AUTO_GENERATE=true \
    -e VAPID_KEYS_DIR=/shared/vapid \
    -e VAPID_PUBLIC_KEY= \
    -e VAPID_PRIVATE_KEY= \
    -e VAPID_SUBJECT=mailto:admin@example.com \
    -e TRUSTED_PROXY_CIDRS=127.0.0.1/32,::1/128,172.16.0.0/12 \
    -e ALLOWED_HOSTS=metals.kawasaki-n3t.f5.si,localhost,127.0.0.1,::1 \
    "$IMAGE" >/dev/null

# 起動を待つ（30 秒まで）。
tries=0
until curl -sf -o /dev/null "$BASE/health"; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || fail "30 秒待っても /health が返らない"
    [ "$(docker inspect -f '{{.State.Running}}' "$NAME" 2>/dev/null)" = "true" ] || fail "コンテナが止まった"
    sleep 0.5
done
echo "1. 起動した"

# 2. /health（DB にもキャッシュにも触らない）。
fetch "$BASE/health"
[ "$(cat "$work/status")" = "200" ] || fail "/health: 状態が $(cat "$work/status")"
[ "$(cat "$work/body")" = '{"status":"ok"}' ] || fail "/health: 本文が $(cat "$work/body")"
echo "2. /health が答える"

# 3. 純度の一覧（DB に触らない API。Postgres と Valkey に届かなくても答える）。
fetch "$BASE/api/purity/options"
[ "$(cat "$work/status")" = "200" ] || fail "/api/purity/options: 状態が $(cat "$work/status")"
grep -q '^{"metals":{"gold":{"display_name":"金",' "$work/body" || fail "/api/purity/options: 金の行から始まっていない"
echo "3. 純度の一覧が答える（Postgres と Valkey に届かなくても）"

# 4. VAPID の鍵（Postgres に届かず、鍵のファイルも無い。新しい鍵は作らず、通知は無効。ほかの API は答える）。
fetch "$BASE/api/push/public-key"
[ "$(cat "$work/status")" = "200" ] || fail "/api/push/public-key: 状態が $(cat "$work/status")"
grep -q '"enabled":false,"public_key":null,' "$work/body" \
    || fail "/api/push/public-key: 通知が無効になっていない（$(cat "$work/body")）"
grep -q '"reason":"vapid_not_configured_or_generation_failed"' "$work/body" \
    || fail "/api/push/public-key: 無効の理由が無い（$(cat "$work/body")）"
if docker exec "$NAME" sh -c 'test -e /shared/vapid/private_key.pem'; then
    fail "Postgres に届かないのに、VAPID の鍵のファイルを作った（あとで表の鍵と食い違う）"
fi
echo "4. Postgres に届かなければ、VAPID の鍵を作らずに通知を無効のまま起動する"

# 5. 画面と静的ファイルは返さない（nginx が返す）。
for path in / /index.html /sw.js /manifest.webmanifest /static/styles.css /docs; do
    fetch "$BASE$path"
    [ "$(cat "$work/status")" = "404" ] || fail "$path: 状態が $(cat "$work/status")（404 のはず）"
done
echo "5. 画面と静的ファイルは返さない（404）"

# 6. ログ（SETTINGS_DIR の下。時刻は JST）。
docker exec "$NAME" sh -c 'grep -q "Web を起動します" /app/data/logs/web.log' || fail "web.log に起動の行が無い"
docker exec "$NAME" sh -c 'test -s /app/data/logs/web.jsonl' || fail "web.jsonl が無い"
[ "$(docker exec "$NAME" date +%Z)" = "JST" ] || fail "コンテナの時刻が JST でない（tzdata が無い？）"
echo "6. ログを SETTINGS_DIR に書く（JST）"

# 7. 止めると、自分で終わる（docker stop は 10 秒待って殺す。殺されると終了コードは 137）。
docker stop -t 10 "$NAME" >/dev/null
code=$(docker inspect -f '{{.State.ExitCode}}' "$NAME")
[ "$code" = "0" ] || fail "止めたときの終了コードが $code（0 のはず）"
echo "7. 止めると自分で終わる（終了コード 0）"

echo "OK: Rust の Web のイメージは、compose と同じ付け方で動く"
