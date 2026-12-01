#!/bin/sh
# Statuspage へ送るイメージを、本番の compose と同じ付け方で起こして、送るべきときにだけ送ることを確かめる。
# CI（.github/workflows/rust.yml の statuspage-image）が、作ったばかりのイメージで回す。
#
#   sh docker/statuspage-report-smoke.sh <statuspage-report のイメージ>
#
# なぜ要るか: このイメージが間違うと、公開のページが嘘を出す（落ちているのに緑・動いているのに赤）。しかも本物の
# Statuspage を相手に試すと、試すたびに客の見るページが赤くなる。にせの相手（docker/statuspage-report-mock.py。
# nginx・管理画面・Statuspage の API を 1 つで演じる）を立てて、**本物の Statuspage へは出ずに**確かめる。
#
# 見ること:
#
#   - 読み取り専用のルート・/tmp だけ書ける・root でない、で動く（compose の read_only・tmpfs と、イメージの USER）
#   - 鍵が空なら、測るだけで API を 1 度も呼ばない（CI の stack と、鍵を入れていない本番）
#   - 既定の URL のまま、nginx・管理画面の名前で届く。Web には Host: localhost を名乗る（名乗らないと 400）
#   - 応答時間を、鍵を付けて送る。状態は、Statuspage と同じあいだは書き換えない
#   - 続けて落ちたら major_outage を、戻ったら operational を、**そのコンポーネントにだけ**送る
#   - /metrics に行が無い（分からない）あいだは、落ちたことにも、戻ったことにもしない
#   - Statuspage でメンテナンス中にしてあるあいだは書き換えず、外されたら送る
#   - 落ちているあいだは、応答時間の点を送らない
#   - 鍵をログに出さない。docker stop で、すぐ終わる
set -eu

IMAGE=$1
NET=sycs-statuspage-smoke
MOCK=sycs-statuspage-smoke-mock
NAME=sycs-statuspage-smoke
HERE=$(cd "$(dirname "$0")" && pwd)
PAGE=/v1/pages/smokepage

cleanup() {
    docker rm -fv "$NAME" "$MOCK" >/dev/null 2>&1 || true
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
    exit 1
}

# start [docker run の引数...]: compose の statuspage-report と同じ付け方で起こす（待つ間隔だけ 1 秒に縮める）。
start() {
    docker rm -fv "$NAME" >/dev/null 2>&1 || true
    docker run -d --name "$NAME" --network "$NET" --read-only --tmpfs /tmp \
        --security-opt no-new-privileges:true \
        -e TZ=Asia/Tokyo \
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

docker network create "$NET" >/dev/null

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
wait_for 30 "鍵が空の構成で、全部が up に見えない" logged "見えた状態: Bot=up 管理画面=up Web=up 配信=up"
logged "STATUSPAGE_API_KEY が空なので、測るだけで Statuspage へは送らない" || fail "送らない理由を言っていない"
wait_for 30 "鍵が空の構成で、状態を決めない" logged "配信: operational と判断した（送らない）"
[ "$(docker exec "$NAME" id -u)" != "0" ] || fail "root で動いている"
[ -z "$(requests)" ] || fail "鍵が空なのに、API を呼んだ"
echo "1. 鍵が空: root でなく動き、既定の URL で届いて測り、API は 1 度も呼ばない"

# 2. 鍵あり。応答時間を送る。状態は Statuspage と同じ（operational）なので、書き換えない。
start \
    -e STATUSPAGE_API_BASE=http://sycs-voldemort-nginx:5001/v1 \
    -e STATUSPAGE_API_KEY=smoke-only-key \
    -e STATUSPAGE_PAGE_ID=smokepage \
    -e STATUSPAGE_COMPONENT_BOT=cbot \
    -e STATUSPAGE_COMPONENT_ADMIN=cadmin \
    -e STATUSPAGE_COMPONENT_WEB=cweb \
    -e STATUSPAGE_COMPONENT_CDN=ccdn \
    -e STATUSPAGE_METRIC_ADMIN=madmin \
    -e STATUSPAGE_METRIC_WEB=mweb
wait_for 30 "管理画面の応答時間が来ない" asked POST /metrics/madmin/data
wait_for 30 "Web の応答時間が来ない" asked POST /metrics/mweb/data
wait_for 30 "配信のいまの状態を読みに来ない" logged "配信: Statuspage はもう operational（送らない）"
# 点は {"data":{"timestamp":<秒>,"value":<ミリ秒>}} の形で、鍵が付いている。
requests | grep -F "$PAGE/metrics/" | grep -vqE '"authorization": "OAuth smoke-only-key", "body": "\{\\"data\\":\{\\"timestamp\\":[0-9]{10},\\"value\\":[0-9]+\}\}"\}$' &&
    fail "応答時間の点の形か、鍵が違う"
[ "$(count '"method": "PATCH"')" = "0" ] || fail "Statuspage と同じ状態なのに、書き換えた"
for id in cbot cadmin cweb ccdn; do
    asked GET "/components/$id" || fail "$id のいまの状態を読んでいない"
done
echo "2. 鍵あり: 応答時間を鍵を付けて送り、状態は同じなので書き換えない"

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
set_state bot absent
sleep 6
[ "$(count '"method": "PATCH"')" = "1" ] || fail "分からないあいだに、戻ったことにした"
set_state bot 1
wait_for 30 "Bot の operational が来ない" asked PATCH /components/cbot operational
echo "4. Bot が落ちたら Bot にだけ major_outage を送り、行が 1 に戻ったら operational を送る"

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
echo "6. メンテナンスを外すと送り、戻ると operational を送る（動いていたものは 1 度も書き換えない）"

# 7. 鍵をログに出さない。docker stop で、すぐ終わる（trap が無いと、10 秒待たされて SIGKILL で落ちる）。
docker logs "$NAME" 2>&1 | grep -qF smoke-only-key && fail "鍵がログに出ている"
before=$(date +%s)
docker stop "$NAME" >/dev/null
took=$(($(date +%s) - before))
[ "$took" -lt 8 ] || fail "docker stop に $took 秒かかった（SIGTERM で終わっていない）"
code=$(docker inspect -f '{{.State.ExitCode}}' "$NAME")
[ "$code" = "0" ] || fail "終了コードが $code（0 のはず）"
echo "7. 鍵はログに出ず、docker stop ですぐ終わる（終了コード 0）"

echo "OK"
