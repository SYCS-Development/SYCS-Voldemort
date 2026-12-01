#!/bin/sh
# バックアップのイメージを、本番の compose と同じ付け方で起こして、バックアップが 1 本取れることを確かめる。
# CI（.github/workflows/rust.yml の backup-image）が、作ったばかりのイメージで回す。**手元の PC では回さない。**
#
#   sh docker/postgres-backup-smoke.sh <バックアップのイメージ>
#
# なぜ要るか: このイメージは、いままで本番のサーバーで作っていて、CI では 1 度も動かしていなかった。本番が GHCR から
# 取ってくる形にしたので、置く前に「動く」ことを確かめる（動かないイメージを置くと、本番のバックアップが黙って止まる）。
#
# 見ること:
#
#   - 読み取り専用のルート・/tmp だけ書ける・置き場と鍵は読み取り専用、で動く（compose の read_only・tmpfs・:ro）
#   - 本物の Postgres 16 から、DB 2 つ（本体・利用者の状態）とロールを取り、読み返せる（pg_restore --list）
#   - 設定の置き場（/app/data）と VAPID の鍵（/shared/vapid）もまとめて取る
#   - 結果の控え（status.json）に ok と、取ったファイル 4 つを書く（管理画面の sycs_backup_status が読むもの）
#   - 受け渡しの DB（sycs_runtime）: まだ無ければ（init が古い版のまま）飛ばして警告を出し、結果は ok のまま。作って
#     取り直すと 3 本目のダンプができ、大きい表（djaudio_chunk・app_log*）は形だけで中身が入らない。中身を外す指定が
#     まだ無い表（djaudio_entry）を指していても落ちない
#   - 結果を受け渡しの DB の表 backup_run にも 1 行足す（管理画面の /metrics が読む）。DB がまだ無いときは、警告を
#     出すだけで結果は ok のまま。DB を作ったあとは、表を作って 1 行入れ、その status が status.json と同じ
#
# Postgres は、このスクリプトが同じネットワークに立てる（本番と同じ postgres:16-alpine）。外へは出ない。
set -eu

IMAGE=$1
NET=sycs-backup-smoke
PG=sycs-backup-smoke-postgres
NAME=sycs-backup-smoke
SHARED=sycs-backup-smoke-shared
DATA=sycs-backup-smoke-data
OUT=sycs-backup-smoke-out

cleanup() {
    docker rm -fv "$NAME" "$PG" >/dev/null 2>&1 || true
    docker volume rm "$SHARED" "$DATA" "$OUT" >/dev/null 2>&1 || true
    docker network rm "$NET" >/dev/null 2>&1 || true
}
trap cleanup EXIT
cleanup

fail() {
    echo "NG: $*"
    echo "--- バックアップのコンテナの出力"
    docker logs "$NAME" 2>&1 | tail -n 40 || true
    echo "--- Postgres の出力"
    docker logs "$PG" 2>&1 | tail -n 20 || true
    exit 1
}

docker network create "$NET" >/dev/null
docker volume create "$SHARED" >/dev/null
docker volume create "$DATA" >/dev/null
docker volume create "$OUT" >/dev/null

# 鍵の置き場（本番は postgres-secret-init と Web が作る）と、設定の置き場（本番は Bot と管理画面が書く）。
docker run --rm -v "$SHARED:/shared" -v "$DATA:/app/data" alpine:3.21 sh -c '
    set -eu
    printf "%s" "smoke-only-password" > /shared/postgres_password
    chmod 600 /shared/postgres_password
    mkdir -p /shared/vapid /app/data/logs /app/data/djaudio_cache
    printf "%s\n" "smoke-only-public-key" > /shared/vapid/public_key.txt
    printf "%s\n" "{\"smoke\": true}" > /app/data/settings.json
    printf "%s\n" "log line" > /app/data/logs/bot.log
    printf "%s\n" "cached audio" > /app/data/djaudio_cache/x.mp3
'

# 本番と同じ Postgres（名前は compose のサービスと同じ postgres で引けるようにする）。
docker run -d --name "$PG" --network "$NET" --network-alias postgres \
    -e POSTGRES_USER=metal_user \
    -e POSTGRES_DB=metal_prices \
    -e POSTGRES_PASSWORD_FILE=/shared/postgres_password \
    -v "$SHARED:/shared:ro" \
    postgres:16-alpine >/dev/null

# 公式のイメージは、初期化のあいだだけ仮のサーバー（ソケットだけで待ち受ける）を立ててから、本物を起こし直す。
# 仮のサーバーに表を作りに行かないよう、TCP（127.0.0.1）で待ち受けるまで待つ（仮のサーバーは TCP を開かない）。
tries=0
until docker exec "$PG" pg_isready -h 127.0.0.1 -U metal_user -d metal_prices >/dev/null 2>&1; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || fail "60 秒待っても Postgres が起きない"
    sleep 1
done
docker exec "$PG" psql -U metal_user -d metal_prices -v ON_ERROR_STOP=1 -q \
    -c 'CREATE TABLE smoke_prices (id int PRIMARY KEY, note text)' \
    -c "INSERT INTO smoke_prices VALUES (1, 'gold')" \
    -c 'CREATE DATABASE user_state_audit' || fail "確かめ用の表を作れない"
docker exec "$PG" psql -U metal_user -d user_state_audit -v ON_ERROR_STOP=1 -q \
    -c 'CREATE TABLE smoke_state (id int PRIMARY KEY)' || fail "確かめ用の表（利用者の状態）を作れない"
echo "1. Postgres を立てた（DB 2 つ）"

# compose の postgres-backup と同じ付け方（読み取り専用のルート・tmpfs /tmp・置き場と鍵は :ro）。
docker run -d --name "$NAME" --network "$NET" --read-only --tmpfs /tmp \
    -e TZ=Asia/Tokyo \
    -e POSTGRES_HOST=postgres \
    -e POSTGRES_PORT=5432 \
    -e POSTGRES_USER=metal_user \
    -e POSTGRES_DB=metal_prices \
    -e USER_STATE_POSTGRES_DB=user_state_audit \
    -e RUNTIME_POSTGRES_DB=sycs_runtime \
    -e POSTGRES_PASSWORD_FILE=/shared/postgres_password \
    -e BACKUP_DIR=/backups \
    -e BACKUP_RETENTION_DAYS=14 \
    -e BACKUP_HOUR_JST=4 \
    -e BACKUP_RUN_ON_START=always \
    -e BACKUP_STALE_HOURS=20 \
    -e BACKUP_FILES=true \
    -e DATA_DIR=/app/data \
    -e SECRETS_DIR=/shared \
    -v "$OUT:/backups" \
    -v "$SHARED:/shared:ro" \
    -v "$DATA:/app/data:ro" \
    "$IMAGE" >/dev/null

# 結果の控えが書かれるのを待つ（60 秒まで）。
tries=0
until docker exec "$NAME" sh -c 'test -s /backups/status.json' 2>/dev/null; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || fail "60 秒待っても status.json が書かれない"
    [ "$(docker inspect -f '{{.State.Running}}' "$NAME" 2>/dev/null)" = "true" ] || fail "コンテナが止まった"
    sleep 1
done
status=$(docker exec "$NAME" cat /backups/status.json)
echo "$status" | grep -q '"result": "ok"' || fail "status.json の result が ok でない: $status"
echo "2. バックアップが 1 本取れた（result: ok）"

# 取ったファイル 4 つ（本体・利用者の状態・ロール・設定と鍵）が、空でなく、控えにも書いてある。
for pattern in 'metal_prices-*.dump' 'user_state_audit-*.dump' 'globals-*.sql' 'files-*.tar.gz'; do
    docker exec "$NAME" sh -c "ls /backups/$pattern >/dev/null 2>&1 && test -s \"\$(ls /backups/$pattern | head -n 1)\"" \
        || fail "取ったファイルが無いか空: $pattern"
    prefix=${pattern%%-*}
    echo "$status" | grep -q "\"name\": \"$prefix-" || fail "status.json に $prefix のファイルが書かれていない"
done
[ "$(docker exec "$NAME" sh -c 'ls /backups/*.part 2>/dev/null | wc -l')" = "0" ] || fail "書きかけ（.part）が残っている"
if docker exec "$NAME" sh -c 'ls /backups/sycs_runtime-*.dump >/dev/null 2>&1'; then
    fail "まだ無い受け渡しの DB のダンプがある"
fi
docker logs "$NAME" 2>&1 | grep -q "受け渡しの DB がまだ無いので飛ばす: sycs_runtime" \
    || fail "受け渡しの DB が無いことを、警告に出していない"
# 結果を表に書けないこと（DB が無い）は警告だけで、結果は ok のまま（上で確かめた）。
tries=0
until docker logs "$NAME" 2>&1 | grep -q "表 backup_run に書けなかった"; do
    tries=$((tries + 1))
    [ "$tries" -lt 30 ] || fail "受け渡しの DB が無いのに、結果を表に書けなかったことを警告に出していない"
    sleep 1
done
echo "3. DB 2 つ・ロール・設定と鍵の 4 つを取った（受け渡しの DB は、まだ無いので飛ばした。結果は ok）"

# 取ったものを読み返せて、中身が入っている（確かめ用の表・設定のファイル・鍵。ログと音声のキャッシュは入れない）。
docker exec "$NAME" sh -c 'pg_restore --list /backups/metal_prices-*.dump | grep -q "TABLE DATA public smoke_prices"' \
    || fail "本体のダンプに確かめ用の表が入っていない"
docker exec "$NAME" sh -c 'pg_restore --list /backups/user_state_audit-*.dump | grep -q "TABLE DATA public smoke_state"' \
    || fail "利用者の状態のダンプに確かめ用の表が入っていない"
listing=$(docker exec "$NAME" sh -c 'tar tzf /backups/files-*.tar.gz')
echo "$listing" | grep -q '^./data/settings.json$' || fail "設定のファイルが入っていない: $listing"
echo "$listing" | grep -q '^./secrets/public_key.txt$' || fail "VAPID の鍵が入っていない: $listing"
if echo "$listing" | grep -q 'logs/\|djaudio_cache/'; then
    fail "ログか音声のキャッシュまで入っている: $listing"
fi
echo "4. 取ったものを読み返せる（表・設定・鍵が入っている。ログと音声のキャッシュは入っていない）"

# 5. 受け渡しの DB を作って（本番は init のコンテナが作る）、取り直す。中身を外す表（DJAudio の音声・日ごとに分けた
#    ログ）と、残す表を置く。djaudio_entry は作らない（中身を外す指定が、無い表を指していても落ちないこと）。
docker exec "$PG" psql -U metal_user -d metal_prices -v ON_ERROR_STOP=1 -q \
    -c 'CREATE DATABASE sycs_runtime' || fail "受け渡しの DB を作れない"
docker exec "$PG" psql -U metal_user -d sycs_runtime -v ON_ERROR_STOP=1 -q \
    -c 'CREATE TABLE smoke_runtime (id int PRIMARY KEY)' \
    -c 'INSERT INTO smoke_runtime VALUES (1)' \
    -c 'CREATE TABLE djaudio_chunk (token text NOT NULL, seq int NOT NULL, data bytea NOT NULL)' \
    -c "INSERT INTO djaudio_chunk VALUES ('t', 0, 'audio')" \
    -c 'CREATE TABLE app_log (day date NOT NULL, line text NOT NULL) PARTITION BY RANGE (day)' \
    -c "CREATE TABLE app_log_20261201 PARTITION OF app_log FOR VALUES FROM ('2026-12-01') TO ('2026-12-02')" \
    -c "INSERT INTO app_log VALUES ('2026-12-01', 'log line')" || fail "確かめ用の表（受け渡し）を作れない"
docker restart "$NAME" >/dev/null || fail "バックアップのコンテナを起こし直せない"
tries=0
until docker exec "$NAME" grep -q '"name": "sycs_runtime-' /backups/status.json 2>/dev/null; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || fail "60 秒待っても、受け渡しの DB のダンプが status.json に書かれない"
    sleep 1
done
status=$(docker exec "$NAME" cat /backups/status.json)
echo "$status" | grep -q '"result": "ok"' || fail "取り直した status.json の result が ok でない: $status"
runtime=$(docker exec "$NAME" sh -c 'pg_restore --list "$(ls -t /backups/sycs_runtime-*.dump | head -n 1)"') \
    || fail "受け渡しの DB のダンプを読み返せない"
echo "$runtime" | grep -q "TABLE DATA public smoke_runtime" || fail "受け渡しの DB のダンプに、残す表の中身が無い: $runtime"
for table in djaudio_chunk app_log app_log_20261201; do
    echo "$runtime" | grep -q "TABLE public $table " || fail "受け渡しの DB のダンプに、$table の形が無い: $runtime"
done
if echo "$runtime" | grep -q 'TABLE DATA public djaudio_chunk\|TABLE DATA public app_log'; then
    fail "受け渡しの DB のダンプに、外したはずの中身（DJAudio の音声かログ）が入っている: $runtime"
fi
echo "5. 受け渡しの DB を作ると 3 本目のダンプができ、音声とログの表は形だけ（中身は外した。無い表の指定でも落ちない）"

# 6. 結果が受け渡しの DB の表 backup_run に入る（表はバックアップの側が作る）。status は status.json と同じ文字。
#    最初の回（DB が無かった）の分は入らないので、取り直した 1 回分の 1 行だけ。
tries=0
until [ "$(docker exec "$PG" psql -U metal_user -d sycs_runtime -tAc 'SELECT count(*) FROM backup_run' 2>/dev/null)" = "1" ]; do
    tries=$((tries + 1))
    [ "$tries" -lt 30 ] || fail "30 秒待っても、結果が表 backup_run に 1 行入らない"
    sleep 1
done
row=$(docker exec "$PG" psql -U metal_user -d sycs_runtime -tA -F ' ' \
    -c 'SELECT result, finished_at_epoch > 0 FROM backup_run ORDER BY seq DESC LIMIT 1') \
    || fail "表 backup_run を読めない"
[ "$row" = "ok t" ] || fail "表 backup_run の最後の行が ok でない: $row"
recorded=$(docker exec "$PG" psql -U metal_user -d sycs_runtime -tA \
    -c 'SELECT status FROM backup_run ORDER BY seq DESC LIMIT 1') || fail "表 backup_run の status を読めない"
status=$(docker exec "$NAME" cat /backups/status.json)
[ "$recorded" = "$status" ] || fail "表 backup_run の status が status.json と違う: $recorded"
epoch=$(echo "$status" | sed -n 's/^  "finished_at_epoch": \([0-9]*\),$/\1/p')
[ -n "$epoch" ] || fail "status.json に finished_at_epoch が無い: $status"
[ "$(docker exec "$PG" psql -U metal_user -d sycs_runtime -tAc 'SELECT finished_at_epoch::bigint FROM backup_run')" = "$epoch" ] \
    || fail "表 backup_run の finished_at_epoch が status.json と違う（status.json は $epoch）"
echo "6. 結果が受け渡しの DB の表 backup_run に入った（status は status.json と同じ。DB が無かったときは警告だけ）"

echo "OK: バックアップのイメージは、compose と同じ付け方で動く"
