#!/bin/sh
# Statuspage へ送るイメージを、本番の compose と同じ付け方で起こして、送るべきときにだけ送ることを確かめる。
# CI（.github/workflows/rust.yml の statuspage-image）が、作ったばかりのイメージで回す。
#
#   sh docker/statuspage-report-smoke.sh <statuspage-report のイメージ>
#
# なぜ要るか: このイメージが間違うと、公開のページが嘘を出す（落ちているのに緑・動いているのに赤）。しかも本物の
# Statuspage を相手に試すと、試すたびに客の見るページが赤くなる。にせの相手（docker/statuspage-report-mock.py。
# nginx・管理画面・Statuspage の API を 1 つで演じる）を立てて、**本物の Statuspage へは出ずに**確かめる。
# Postgres だけは本物を立てる（本番と同じ postgres:16-alpine。詰まり気味の見分けは、本物のロック待ちで確かめる）。
#
# 見ること:
#
#   - 読み取り専用のルート・/tmp だけ書ける・鍵の置き場は読み取り専用、で動く（compose の read_only・tmpfs・:ro）
#   - 鍵が空なら、測るだけで API を 1 度も呼ばない（CI の stack と、鍵を入れていない本番）
#   - 既定の URL のまま、nginx・管理画面の名前で届く。Web には Host: localhost を名乗る（名乗らないと 400）
#   - 応答時間を、鍵を付けて送る。状態は、Statuspage と同じあいだは書き換えない
#   - 続けて落ちたら major_outage を、戻ったら operational を、**そのコンポーネントにだけ**送る
#   - /metrics に行が無い（分からない）あいだは、落ちたことにも、戻ったことにもしない
#   - Statuspage でメンテナンス中にしてあるあいだは書き換えず、外されたら送る
#   - 落ちているあいだは、応答時間の点を送らない
#   - nginx（サイト）の応答時間は、管理画面と Web のうち遅いほうを送る
#   - Discord への ping は、Bot が動いていると見えた回にだけ送る（落ちたあとも /metrics に残る数を送らない）
#   - DB につないで応答時間を送る。ロック待ちが続いたら詰まり気味と言い、解けたら解けたと言う。DB が止まったら、
#     つながらないと言って点を送らない
#   - インシデントは、STATUSPAGE_INCIDENTS=true のときだけ。major_outage にしたときに起こし（印・通知・部品の名前）、
#     同時に落ちたものは同じインシデントに足し、作り直したあとも二重に起こさず、部品が全部戻ったら resolved にする
#   - 鍵と DB のパスワードをログに出さない。docker stop で、すぐ終わる
set -eu

IMAGE=$1
NET=sycs-statuspage-smoke
MOCK=sycs-statuspage-smoke-mock
NAME=sycs-statuspage-smoke
PG=sycs-statuspage-smoke-postgres
SHARED=sycs-statuspage-smoke-shared
HERE=$(cd "$(dirname "$0")" && pwd)
PAGE=/v1/pages/smokepage

cleanup() {
    docker rm -fv "$NAME" "$MOCK" "$PG" >/dev/null 2>&1 || true
    docker volume rm "$SHARED" >/dev/null 2>&1 || true
    docker network rm "$NET" >/dev/null 2>&1 || true
}
trap cleanup EXIT
cleanup

fail() {
    echo "NG: $*"
    echo "--- statuspage-report の出力"
    docker logs "$NAME" 2>&1 | tail -n 40 || true
    echo "--- にせの API に来た要求"
    docker exec "$MOCK" cat /state/requests.log 2>/dev/null | tail -n 40 || true
    echo "--- にせの相手の出力"
    docker logs "$MOCK" 2>&1 | tail -n 20 || true
    echo "--- Postgres の出力"
    docker logs "$PG" 2>&1 | tail -n 20 || true
    exit 1
}

# start [docker run の引数...]: compose の statuspage-report と同じ付け方で起こす（待つ間隔だけ 1 秒に縮める）。
start() {
    docker rm -fv "$NAME" >/dev/null 2>&1 || true
    docker run -d --name "$NAME" --network "$NET" --read-only --tmpfs /tmp \
        --security-opt no-new-privileges:true \
        -v "$SHARED:/shared:ro" \
        -e TZ=Asia/Tokyo \
        -e POSTGRES_HOST=postgres \
        -e POSTGRES_PORT=5432 \
        -e POSTGRES_USER=metal_user \
        -e POSTGRES_DB=metal_prices \
        -e POSTGRES_PASSWORD_FILE=/shared/postgres_password \
        -e STATUSPAGE_INTERVAL_SECONDS=1 \
        -e STATUSPAGE_DOWN_AFTER=2 \
        -e STATUSPAGE_UP_AFTER=1 \
        "$@" "$IMAGE" >/dev/null
}

requests() {
    docker exec "$MOCK" cat /state/requests.log
}

# set_state <名前> <値>: にせの相手の状態を書き換える。
set_state() {
    docker exec "$MOCK" sh -c "printf '%s' '$2' > /state/$1"
}

logged() {
    docker logs "$NAME" 2>&1 | grep -qF "$1"
}

# asked <メソッド> <パスの残り> [本文に入っている字]: その要求が API に来ている。
asked() {
    requests | grep -F "\"method\": \"$1\", \"path\": \"$PAGE$2\"" | grep -qF "${3:-}"
}

count() {
    requests | grep -cF "$1" || true
}

# wait_for <秒> <待っていること> <確かめるコマンド...>
wait_for() {
    limit=$1
    what=$2
    shift 2
    tries=0
    until "$@"; do
        tries=$((tries + 1))
        [ "$tries" -lt "$limit" ] || fail "$limit 秒待っても、$what"
        [ "$(docker inspect -f '{{.State.Running}}' "$NAME" 2>/dev/null)" = "true" ] || fail "コンテナが止まった（$what を待っているあいだ）"
        sleep 1
    done
}

# pg <SQL>: Postgres の中で SQL を 1 つ流す。
pg() {
    docker exec "$PG" psql -U metal_user -d metal_prices -v ON_ERROR_STOP=1 -q -c "$1"
}

docker network create "$NET" >/dev/null
docker volume create "$SHARED" >/dev/null

# Postgres のパスワードの置き場（本番は postgres-secret-init が、root だけに読める形で作る）。
docker run --rm -v "$SHARED:/shared" alpine:3.21 sh -c '
    set -eu
    printf "%s" "smoke-only-password" > /shared/postgres_password
    chmod 600 /shared/postgres_password
'

# 本番と同じ Postgres（名前は compose のサービスと同じ postgres で引けるようにする）。
docker run -d --name "$PG" --network "$NET" --network-alias postgres \
    -e POSTGRES_USER=metal_user \
    -e POSTGRES_DB=metal_prices \
    -e POSTGRES_PASSWORD_FILE=/shared/postgres_password \
    -v "$SHARED:/shared:ro" \
    postgres:16-alpine >/dev/null
# 公式のイメージは、初期化のあいだだけ仮のサーバー（ソケットだけで待ち受ける）を立ててから、本物を起こし直す。
# TCP（127.0.0.1）で待ち受けるまで待つ（docker/postgres-backup-smoke.sh と同じ）。
tries=0
until docker exec "$PG" pg_isready -h 127.0.0.1 -U metal_user -d metal_prices >/dev/null 2>&1; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || fail "60 秒待っても Postgres が起きない"
    sleep 1
done
pg 'CREATE TABLE smoke_lock (id int PRIMARY KEY)' || fail "確かめ用の表を作れない"

# にせの相手。nginx と管理画面の名前で引けるようにする（スクリプトの既定の URL のまま届くことを確かめるため）。
docker run -d --name "$MOCK" --network "$NET" \
    --network-alias sycs-voldemort-nginx --network-alias sycs-voldemort-admin \
    -v "$HERE/statuspage-report-mock.py:/mock.py:ro" \
    python:3.13-slim python /mock.py /state >/dev/null
tries=0
until docker logs "$MOCK" 2>&1 | grep -q '^ready$'; do
    tries=$((tries + 1))
    [ "$tries" -lt 30 ] || fail "30 秒待っても、にせの相手が起きない"
    sleep 1
done

# 1. 鍵が空。測るだけで、API は 1 度も呼ばない。
start
wait_for 30 "鍵が空の構成で、全部が up に見えない" logged "見えた状態: Bot=up 管理画面=up Web=up 配信=up DB=up"
logged "STATUSPAGE_API_KEY が空なので、測るだけで Statuspage へは送らない" || fail "送らない理由を言っていない"
wait_for 30 "鍵が空の構成で、状態を決めない" logged "配信: operational と判断した（送らない）"
[ -z "$(requests)" ] || fail "鍵が空なのに、API を呼んだ"
echo "1. 鍵が空: 既定の URL で届いて測り（DB にも、鍵の置き場のパスワードでつながる）、API は 1 度も呼ばない"

# 2. 鍵あり。応答時間を送る。状態は Statuspage と同じ（operational）なので、書き換えない。
#    Web だけを 300 ミリ秒遅くしておく（nginx の応答時間が、遅いほうになることを見るため）。
set_state web-delay-ms 300
start \
    -e STATUSPAGE_API_BASE=http://sycs-voldemort-nginx:5001/v1 \
    -e STATUSPAGE_API_KEY=smoke-only-key \
    -e STATUSPAGE_PAGE_ID=smokepage \
    -e STATUSPAGE_COMPONENT_BOT=cbot \
    -e STATUSPAGE_COMPONENT_ADMIN=cadmin \
    -e STATUSPAGE_COMPONENT_WEB=cweb \
    -e STATUSPAGE_COMPONENT_CDN=ccdn \
    -e STATUSPAGE_METRIC_ADMIN=madmin \
    -e STATUSPAGE_METRIC_WEB=mweb \
    -e STATUSPAGE_METRIC_NGINX=mnginx \
    -e STATUSPAGE_METRIC_GATEWAY=mgateway \
    -e STATUSPAGE_METRIC_DB=mdb
wait_for 30 "管理画面の応答時間が来ない" asked POST /metrics/madmin/data
wait_for 30 "Web の応答時間が来ない" asked POST /metrics/mweb/data
# nginx の応答時間は、遅いほう（300 ミリ秒遅くした Web）の数。管理画面のほう（数ミリ秒）が 1 つでも来ていたら落とす。
wait_for 30 "nginx の応答時間が来ない" asked POST /metrics/mnginx/data
requests | grep -F "$PAGE/metrics/mnginx/data" | grep -vqE '\\"value\\":[3-9][0-9][0-9]\}\}"\}$' &&
    fail "nginx の応答時間が、遅いほう（300 ミリ秒より上）でない"
set_state web-delay-ms 0
# Discord への ping は、/metrics の 0.0432 秒が 43 ミリ秒になって来る。
wait_for 30 "Discord への ping が 43 ミリ秒で来ない" asked POST /metrics/mgateway/data '\"value\":43}'
wait_for 30 "DB の応答時間が来ない" asked POST /metrics/mdb/data
wait_for 30 "配信のいまの状態を読みに来ない" logged "配信: Statuspage はもう operational（送らない）"
# 点は {"data":{"timestamp":<秒>,"value":<ミリ秒>}} の形で、鍵が付いている。
requests | grep -F "$PAGE/metrics/" | grep -vqE '"authorization": "OAuth smoke-only-key", "body": "\{\\"data\\":\{\\"timestamp\\":[0-9]{10},\\"value\\":[0-9]+\}\}"\}$' &&
    fail "応答時間の点の形か、鍵が違う"
[ "$(count '"method": "PATCH"')" = "0" ] || fail "Statuspage と同じ状態なのに、書き換えた"
for id in cbot cadmin cweb ccdn; do
    asked GET "/components/$id" || fail "$id のいまの状態を読んでいない"
done
echo "2. 鍵あり: 応答時間（nginx は遅いほう）・Discord への ping・DB の応答時間を鍵を付けて送り、状態は同じなので書き換えない"

# 3. /metrics に Bot の行が無い（分からない）。動いていたものを、落ちたことにしない。
set_state bot absent
wait_for 30 "Bot が unknown に見えない" logged "見えた状態: Bot=unknown"
sleep 6
[ "$(count '"method": "PATCH"')" = "0" ] || fail "分からないあいだに、落ちたことにした"
echo "3. 行が無い（分からない）あいだは、落ちたことにしない"

# 4. Bot が落ちた（sycs_up が 0）。2 回続いたら、Bot にだけ major_outage を送る。
#    そのあと行が消えても（分からない）、戻ったことにしない。行が 1 に戻ったら operational を送る。
set_state bot 0
wait_for 30 "Bot の major_outage が来ない" asked PATCH /components/cbot major_outage
[ "$(count '"method": "PATCH"')" = "1" ] || fail "Bot のほかのコンポーネントまで書き換えた"
# Bot が落ちても、/metrics には最後の ping の数が残っている（にせの相手も、0 のあいだは出し続ける）。それを送らない。
pings=$(count "$PAGE/metrics/mgateway/data")
sleep 6
[ "$(count "$PAGE/metrics/mgateway/data")" = "$pings" ] || fail "Bot が落ちているあいだに、Discord への ping を送った"
set_state bot absent
sleep 6
[ "$(count '"method": "PATCH"')" = "1" ] || fail "分からないあいだに、戻ったことにした"
set_state bot 1
wait_for 30 "Bot の operational が来ない" asked PATCH /components/cbot operational
echo "4. Bot が落ちたら Bot にだけ major_outage を送り（ping は送らない）、行が 1 に戻ったら operational を送る"

# 5. 管理画面が落ちたが、Statuspage でメンテナンス中にしてある。書き換えない。応答時間の点も送らない。
set_state component-cadmin under_maintenance
set_state admin down
wait_for 30 "管理画面が down に見えない" logged "管理画面=down（HTTP 503）"
points=$(count "$PAGE/metrics/madmin/data")
wait_for 30 "メンテナンス中だと言わない" logged "管理画面: Statuspage でメンテナンス中にしてあるので、major_outage を送らない"
sleep 4
asked PATCH /components/cadmin && fail "メンテナンス中のコンポーネントを書き換えた"
[ "$(count "$PAGE/metrics/madmin/data")" = "$points" ] || fail "落ちているあいだに、応答時間の点を送った"
echo "5. メンテナンス中は書き換えず、落ちているあいだは応答時間の点を送らない"

# 6. メンテナンスを外したら、次の回に major_outage を送る。戻ったら operational を送る。
set_state component-cadmin operational
wait_for 30 "メンテナンスを外しても、major_outage が来ない" asked PATCH /components/cadmin major_outage
set_state admin up
wait_for 30 "管理画面の operational が来ない" asked PATCH /components/cadmin operational
asked PATCH /components/cweb && fail "ずっと動いていた Web を書き換えた"
asked PATCH /components/ccdn && fail "ずっと動いていた配信を書き換えた"
[ "$(count "$PAGE/incidents")" = "0" ] || fail "STATUSPAGE_INCIDENTS を入れていないのに、インシデントを読み書きした"
echo "6. メンテナンスを外すと送り、戻ると operational を送る（動いていたものは 1 度も書き換えない）"

# 7. DB のロック待ち。1 本が表を掴んだまま 20 秒眠り、もう 1 本がそれを待つ。2 回続けて見えたら詰まり気味と言い、
#    解けたら解けたと言う。
docker exec -d "$PG" psql -U metal_user -d metal_prices -c \
    'BEGIN; LOCK TABLE smoke_lock IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep(20); COMMIT'
sleep 1
docker exec -d "$PG" psql -U metal_user -d metal_prices -c \
    'BEGIN; LOCK TABLE smoke_lock IN ACCESS EXCLUSIVE MODE; COMMIT'
wait_for 30 "ロック待ちがあるのに、詰まり気味と言わない" logged "ロック待ち 1 件）"
logged "DB: 詰まり気味（" || fail "ロック待ちを、詰まり気味として言っていない"
wait_for 60 "ロックが解けたのに、解けたと言わない" logged "DB: 詰まりが解けた（"
echo "7. DB のロック待ちが続いたら詰まり気味と言い、解けたら解けたと言う"

# 8. DB が止まった。つながらないと言い、応答時間の点を送らない。
docker stop "$PG" >/dev/null
wait_for 30 "DB が down に見えない" logged "配信=up DB=down"
logged "DB: つながらない（" || fail "DB につながらない理由を言っていない"
points=$(count "$PAGE/metrics/mdb/data")
sleep 6
[ "$(count "$PAGE/metrics/mdb/data")" = "$points" ] || fail "DB が止まっているあいだに、応答時間の点を送った"
echo "8. DB が止まったら、つながらないと言って点を送らない"

# 9. インシデント（STATUSPAGE_INCIDENTS=true・通知あり）。Bot が落ちたら起こし、管理画面も落ちたら同じものに足す。
#    落ちているあいだに作り直しても、二重に起こさない。Bot だけ戻っても閉じず、管理画面も戻ったら resolved にする。
incident_posts() {
    count "\"method\": \"POST\", \"path\": \"$PAGE/incidents\""
}
incidents_json() {
    docker exec "$MOCK" cat /state/incidents.json
}
set_state bot 1
set_state admin up
start_incidents() {
    start \
        -e STATUSPAGE_API_BASE=http://sycs-voldemort-nginx:5001/v1 \
        -e STATUSPAGE_API_KEY=smoke-only-key \
        -e STATUSPAGE_PAGE_ID=smokepage \
        -e STATUSPAGE_COMPONENT_BOT=cbot \
        -e STATUSPAGE_COMPONENT_ADMIN=cadmin \
        -e STATUSPAGE_COMPONENT_WEB=cweb \
        -e STATUSPAGE_COMPONENT_CDN=ccdn \
        -e STATUSPAGE_INCIDENTS=true \
        -e STATUSPAGE_INCIDENT_NOTIFY=true
}
start_incidents
wait_for 30 "インシデントを起こす構成で起きない" logged "部品を major_outage にしたらインシデントを起こし、戻ったら resolved にする（購読者への通知: true）"
wait_for 30 "未解決のインシデントを読みに来ない" asked GET /incidents/unresolved
[ "$(incident_posts)" = "0" ] || fail "全部動いているのに、インシデントを起こした"
set_state bot 0
wait_for 30 "Bot が落ちても、インシデントを起こさない" asked POST /incidents major_outage
[ "$(incident_posts)" = "1" ] || fail "インシデントを 1 つより多く起こした"
for want in investigating cbot deliver_notifications\\\":true statuspage-report; do
    asked POST /incidents "$want" || fail "起こしたインシデントに $want が無い"
done
incidents_json | grep -qF '"name": "部品cbot が使えなくなっています"' || fail "インシデントの題が、既定の文面と部品の名前になっていない"
set_state admin down
wait_for 30 "管理画面も落ちたのに、インシデントに足さない" asked PATCH /incidents/inc1 cadmin
[ "$(incident_posts)" = "1" ] || fail "同時に落ちたものを、別のインシデントにした"
start_incidents
wait_for 30 "作り直したあと、Bot が落ちているのを読まない" logged "Bot: Statuspage はもう major_outage（送らない）"
wait_for 30 "作り直したあと、管理画面が落ちているのを読まない" logged "管理画面: Statuspage はもう major_outage（送らない）"
sleep 3
[ "$(incident_posts)" = "1" ] || fail "作り直したあと、同じ障害でインシデントを起こし直した"
set_state bot 1
wait_for 30 "Bot が戻ったのに operational を送らない" logged "Bot: major_outage → operational を送った"
sleep 3
asked PATCH /incidents/inc1 resolved && fail "管理画面がまだ落ちているのに、インシデントを閉じた"
set_state admin up
wait_for 30 "全部戻ったのに、インシデントを閉じない" asked PATCH /incidents/inc1 resolved
incidents_json | grep -qF '"status": "resolved"' || fail "インシデントが resolved になっていない"
logged "インシデント（inc1）を resolved にした（通知 true）" || fail "閉じたことを言っていない"
echo "9. インシデント: 落ちたら起こし（印・通知・部品の名前）、同時のものは足し、作り直しても二重にせず、全部戻ったら閉じる"

# 10. 鍵と DB のパスワードをログに出さない。docker stop で、すぐ終わる（trap が無いと、10 秒待たされて SIGKILL で落ちる）。
docker logs "$NAME" 2>&1 | grep -qF smoke-only-key && fail "鍵がログに出ている"
docker logs "$NAME" 2>&1 | grep -qF smoke-only-password && fail "DB のパスワードがログに出ている"
before=$(date +%s)
docker stop "$NAME" >/dev/null
took=$(($(date +%s) - before))
[ "$took" -lt 8 ] || fail "docker stop に $took 秒かかった（SIGTERM で終わっていない）"
code=$(docker inspect -f '{{.State.ExitCode}}' "$NAME")
[ "$code" = "0" ] || fail "終了コードが $code（0 のはず）"
echo "10. 鍵と DB のパスワードはログに出ず、docker stop ですぐ終わる（終了コード 0）"

echo "OK"
