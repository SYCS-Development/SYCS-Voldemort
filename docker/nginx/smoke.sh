#!/bin/sh
# nginx と Rust の配信をつないで、配信のリンク・内側の場所・静的ファイルの見出しが思ったとおりかを確かめる。
# CI（.github/workflows/rust.yml の web-images）が、作ったばかりのイメージで回す。**手元の PC では回さない。**
#
#   sh docker/nginx/smoke.sh <nginx のイメージ> <配信のイメージ>
#
# 管理画面と Web のアプリは立てない（上流が居ないときは nginx が 502 を返す。nginx が自分で返すものと、
# 上流へ回すものの振り分けを、その 502 で見分ける）。
#
# 最後に、nginx が自分で返す Web の答えを、Python の Web から作って固定した基準（rust/apps/web/tests/fixtures/
# static_files・web_shell の expected.json）と 1 つ残らず突き合わせる（docker/nginx/web_golden.py。runner の python3 で回す）。
# 基準のうち、静的ファイルの中身で決まる値は、tools/web_goldens.py が今の webapp/static から作り直したもの。
# 許すホストは基準と同じ並び（基準の env の ALLOWED_HOSTS。web_golden.py が違えば止まる）を nginx に渡す。
#
# そのあと、k8s で使う環境変数（SYCS_RESOLVER=auto・SYCS_WORKER_PROCESSES・SYCS_HEALTH_PORT。15-sycs-env.envsh）を
# 渡した 2 つ目の nginx を起こし、resolv.conf から引いた DNS で配信に届くこと・働き手の数・死活の確かめ口を確かめる。
set -eu

NGINX_IMAGE=$1
CDN_IMAGE=$2
NAME=sycs-smoke
TOKEN=0123456789abcdef0123456789abcdef
ADMIN=http://127.0.0.1:18501
WEB=http://127.0.0.1:18502
HEALTH=http://127.0.0.1:18503
ENV_ADMIN=http://127.0.0.1:18504
ENV_HEALTH=http://127.0.0.1:18505
WEB_ALLOWED_HOSTS="testserver,localhost,127.0.0.1,::1"
FIXTURES=rust/apps/web/tests/fixtures

work=$(mktemp -d)

cleanup() {
    docker rm -fv "$NAME-nginx" "$NAME-env" "$NAME-cdn" >/dev/null 2>&1 || true
    docker network rm "$NAME" >/dev/null 2>&1 || true
    rm -rf "$work" 2>/dev/null || true
}
trap cleanup EXIT

fail() {
    echo "NG: $*"
    echo "--- nginx のログ"
    docker logs "$NAME-nginx" 2>&1 | tail -n 40 || true
    echo "--- 配信のログ"
    docker logs "$NAME-cdn" 2>&1 | tail -n 40 || true
    if docker inspect "$NAME-env" >/dev/null 2>&1; then
        echo "--- 2 つ目の nginx（k8s の環境変数）のログ"
        docker logs "$NAME-env" 2>&1 | tail -n 40 || true
    fi
    exit 1
}

# 置き場（Bot が書くのと同じ形）。nginx の働き手（nginx という利用者）が読めるように、誰でも読めるようにする。
mkdir -p "$work/data/djaudio_cache"
printf 'ID3-smoke-0123456789' > "$work/data/djaudio_cache/$TOKEN.mp3"
expires=$(($(date +%s) + 3600))
printf '{"token": "%s", "guild_id": "999", "title": "t", "filename": "Smoke Test.mp3", "extension": ".mp3", "expires_at": %s}' \
    "$TOKEN" "$expires" > "$work/data/djaudio_cache/$TOKEN.json"
chmod -R a+rwX "$work"

docker network create "$NAME" >/dev/null
# 配信のログは tmpfs に書かせる（置き場に root のファイルを作らない。終わったあと runner の利用者で消せるように）。
docker run -d --name "$NAME-cdn" --network "$NAME" --read-only --tmpfs /tmp \
    -v "$work/data:/app/data" -e SETTINGS_DIR=/tmp "$CDN_IMAGE" >/dev/null
docker run -d --name "$NAME-nginx" --network "$NAME" --read-only --tmpfs /tmp \
    -v "$work/data:/app/data:ro" \
    -e SYCS_CDN_UPSTREAM="$NAME-cdn:5002" \
    -e SYCS_ADMIN_UPSTREAM="$NAME-no-admin:5001" \
    -e SYCS_WEB_UPSTREAM="$NAME-no-web:8000" \
    -e SYCS_WEB_ALLOWED_HOSTS="$WEB_ALLOWED_HOSTS" \
    -p 127.0.0.1:18501:5001 -p 127.0.0.1:18502:8000 -p 127.0.0.1:18503:8081 "$NGINX_IMAGE" >/dev/null

# 起きるまで待つ（配信の /dlaudio/health が nginx を通って 200 になるまで）。
i=0
until curl -fsS -o /dev/null "$ADMIN/dlaudio/health" 2>/dev/null; do
    i=$((i + 1))
    [ "$i" -lt 60 ] || fail "nginx か配信が起きない"
    sleep 1
done

# fetch <URL> [curl の引数...]: 状態・見出し・本文を $work/status・$work/headers・$work/body に置く。
fetch() {
    url=$1
    shift
    curl -sS -o "$work/body" -D "$work/headers" -w '%{http_code}' "$@" "$url" > "$work/status" \
        || fail "$url に尋ねられない"
}

status_is() {
    [ "$(cat "$work/status")" = "$1" ] || fail "$2: 状態が $(cat "$work/status")（$1 のはず）"
}

# 見出しの名前は大文字小文字を問わない。値は行末の CR を落として比べる。
header_is() {
    got=$(grep -i "^$1:" "$work/headers" | head -n 1 | sed 's/^[^:]*:[[:space:]]*//' | tr -d '\r')
    [ "$got" = "$2" ] || fail "$3: $1 が「$got」（「$2」のはず）"
}

header_has() {
    grep -qi "^$1:" "$work/headers" || fail "$2: $1 が無い"
}

header_absent() {
    if grep -qi "^$1:" "$work/headers"; then
        fail "$2: $1 が付いている"
    fi
}

# 1. 配信のリンク: 中身は nginx が置き場から送り、見出しは配信の答えのもの。X-Accel-Redirect は外に漏らさない。
fetch "$ADMIN/dlaudio/files/999/$TOKEN"
status_is 200 "配信"
[ "$(cat "$work/body")" = "ID3-smoke-0123456789" ] || fail "配信: 中身が置き場のファイルと違う"
header_is content-type "audio/mpeg" "配信"
header_is content-disposition "attachment; filename*=utf-8''Smoke%20Test.mp3" "配信"
header_is x-frame-options "DENY" "配信"
header_is x-content-type-options "nosniff" "配信"
header_is referrer-policy "strict-origin-when-cross-origin" "配信"
header_has content-security-policy "配信"
header_absent x-accel-redirect "配信"
header_is vary "Cookie" "配信"
header_absent strict-transport-security "配信"

# 2. Range は nginx が返す。
fetch "$ADMIN/dlaudio/files/999/$TOKEN" -H 'Range: bytes=0-2'
status_is 206 "配信の Range"
[ "$(cat "$work/body")" = "ID3" ] || fail "配信の Range: 中身が違う"

# 3. 断るときは、配信の案内のページがそのまま返る。
fetch "$ADMIN/dlaudio/files/999/short"
status_is 404 "形の違うリンク"
grep -q "リンクが正しくありません" "$work/body" || fail "形の違うリンク: 案内のページではない"
header_is x-frame-options "DENY" "形の違うリンク"

# 4. 情報（JSON）。
fetch "$ADMIN/dlaudio/info/999/$TOKEN"
status_is 200 "情報"
grep -q '"remaining_seconds":' "$work/body" || fail "情報: 残り時間が無い"

# 4b. 配信は受け渡しの DB（sycs_runtime）につなげない（ここには Postgres を立てない）。そのときも、古い置き場にある
#     リンクは上のとおり開け、古い置き場にも無いリンクは 410 ではなく 503 の案内（配信の答えが nginx をそのまま通る）。
#     表から流す道は docker/stack-smoke.sh が、本物の Postgres で確かめる。
fetch "$ADMIN/dlaudio/files/999/11111111111111111111111111111111"
status_is 503 "DB に届かないときの無いリンク"
grep -q "ファイルの置き場に届きません" "$work/body" || fail "DB に届かないときの無いリンク: 配信の案内のページではない"

# 5. 内側の場所は外から開けない。
fetch "$ADMIN/_sycs_djaudio/$TOKEN.mp3"
status_is 404 "内側の場所"

# 6. /dlaudio（末尾の / 無し）は管理画面へ回す（nginx が自分で 301 を返さない）。管理画面は居ないので 502。
fetch "$ADMIN/dlaudio"
status_is 502 "/dlaudio"
# 上流に届かないときは、nginx の素のページ（502 Bad Gateway）ではなく、エラーのページと同じ形の案内を返す
# （docker/nginx/gateway-error-admin.html。番号は、SSI が実際の状態に置き換える）。
# gateway_page_is <読んでいるはずの CSS> <何の確かめか>: 直前の fetch の答えが、その案内のページであること。
gateway_page_is() {
    code='<p class="text-6xl font-medium tracking-tight text-primary tabular-nums">502</p>'
    grep -qF "$code" "$work/body" || fail "$2: 上流に届かないときの案内のページではない（番号 502 の行が無い）"
    grep -qF "href=\"$1\"" "$work/body" || fail "$2: 案内のページが $1 を読んでいない"
    if grep -q 'echo var=' "$work/body"; then
        fail "$2: 番号の置き換え（SSI）が効いていない"
    fi
    header_is "cache-control" "no-store" "$2"
}
gateway_page_is /static/css/app.css "/dlaudio（管理画面に届かない）"

# 7. 管理画面の静的ファイル: 焼き込んだもの（最小化済み）を、管理画面と同じ見出しで返す。
#    CSS は Tailwind が作って最小化した css/app.css の 1 本（scripts/minify_assets.py は通さず、そのまま置く。
#    先頭はライセンスの注釈 /*! tailwindcss …）。JS は scripts/minify_assets.py が最小化する（先頭の注釈が消える）。
fetch "$ADMIN/static/css/app.css"
status_is 200 "管理画面の静的ファイル"
header_is content-type "text/css; charset=utf-8" "管理画面の静的ファイル"
header_is cache-control "no-cache, max-age=0, must-revalidate" "管理画面の静的ファイル"
header_is pragma "no-cache" "管理画面の静的ファイル"
header_is expires "0" "管理画面の静的ファイル"
header_is x-frame-options "DENY" "管理画面の静的ファイル"
header_is referrer-policy "strict-origin-when-cross-origin" "管理画面の静的ファイル"
header_has content-security-policy "管理画面の静的ファイル"
header_is vary "Cookie" "管理画面の静的ファイル"
header_absent content-encoding "管理画面の静的ファイル"
[ "$(head -c 15 "$work/body")" = "/*! tailwindcss" ] || fail "管理画面の CSS: Tailwind が作ったもの（先頭が /*! tailwindcss）ではない"
fetch "$ADMIN/static/js/main.js"
status_is 200 "管理画面の JS"
header_is content-type "text/javascript; charset=utf-8" "管理画面の JS"
[ "$(head -c 2 "$work/body")" != "/*" ] || fail "管理画面の JS: 最小化されていない（先頭に注釈が残っている）"

# 8. 無い静的ファイルは管理画面へ回す（404 のページを Python と同じにするため。管理画面は居ないので 502）。
fetch "$ADMIN/static/no-such-file.css"
status_is 502 "無い静的ファイル"

# 8b. 配信の案内のページが読む CSS とスクリプトは、/dlaudio/static/ の下からも、管理画面の /static/ と同じ中身・
# 同じ見出しで返る（配信のリンクを外へ出しているホストには、/dlaudio/ の下しか通していないことがある）。
# この 2 つのほかの /dlaudio/static/… は、配信へ回る（配信が「リンクが見つかりません」の 404 を返す）。
fetch "$ADMIN/static/css/app.css"
status_is 200 "管理画面の CSS"
cp "$work/body" "$work/app.css"
fetch "$ADMIN/dlaudio/static/app.css"
status_is 200 "配信の案内の CSS"
header_is content-type "text/css; charset=utf-8" "配信の案内の CSS"
header_is cache-control "no-cache, max-age=0, must-revalidate" "配信の案内の CSS"
header_is x-frame-options "DENY" "配信の案内の CSS"
header_has content-security-policy "配信の案内の CSS"
header_is vary "Cookie" "配信の案内の CSS"
cmp -s "$work/body" "$work/app.css" || fail "配信の案内の CSS: 管理画面の /static/css/app.css と中身が違う"
fetch "$ADMIN/static/js/browser-check.js"
status_is 200 "ブラウザの確かめのスクリプト"
cp "$work/body" "$work/browser-check.js"
fetch "$ADMIN/dlaudio/static/browser-check.js"
status_is 200 "配信の案内のスクリプト"
header_is content-type "text/javascript; charset=utf-8" "配信の案内のスクリプト"
cmp -s "$work/body" "$work/browser-check.js" || fail "配信の案内のスクリプト: 管理画面の /static/js/browser-check.js と中身が違う"
fetch "$ADMIN/dlaudio/static/main.js"
status_is 404 "配信の案内が読まないファイル"

# 9. Web の静的ファイル: 版の無い URL は 5 分、版つきは 1 年。圧縮は大きさを問わない（Python と同じ）。
fetch "$WEB/static/styles.css"
status_is 200 "Web の静的ファイル"
header_is content-type "text/css; charset=utf-8" "Web の静的ファイル"
header_is cache-control "public, max-age=300, must-revalidate" "Web の静的ファイル"
header_is permissions-policy "geolocation=(), microphone=(), camera=()" "Web の静的ファイル"
header_is cross-origin-opener-policy "same-origin" "Web の静的ファイル"
header_is strict-transport-security "max-age=31536000; includeSubDomains" "Web の静的ファイル"
header_is vary "Accept-Encoding" "Web の静的ファイル"
fetch "$WEB/static/styles.css?v=abc"
header_is cache-control "public, max-age=31536000, immutable" "Web の版つきの静的ファイル"
fetch "$WEB/static/styles.css?v="
header_is cache-control "public, max-age=300, must-revalidate" "Web の空の版"
fetch "$WEB/static/styles.css" -H 'Accept-Encoding: gzip'
header_is content-encoding "gzip" "Web の静的ファイルの圧縮"

# 10. Web の上流へ回すのは /api と /health だけ（居ないので 502）。ほかは nginx が自分で返す。
fetch "$WEB/api/purity/options"
status_is 502 "Web の /api"
gateway_page_is /static/styles.css "Web の /api（Web のアプリに届かない）"
fetch "$WEB/health"
status_is 502 "Web の /health"

# 11. Web の / は、イメージを作るときに書き換えた index.html（no-store）。runner でも同じ script で書き換えて、
#     バイトまで同じこと（script と Python の書き換え〔の写し〕が同じことは tests/test_nginx_web.py が確かめる）。
sh docker/nginx/web_assets.sh webapp/static "$work/shell" >/dev/null || fail "書き換えの script が runner で動かない"
fetch "$WEB/"
status_is 200 "Web の /"
header_is content-type "text/html; charset=utf-8" "Web の /"
header_is cache-control "no-store, no-cache, must-revalidate, max-age=0" "Web の /"
cmp -s "$work/body" "$work/shell/index.html" || fail "Web の /: 書き換えた index.html と違う"
fetch "$WEB/sw.js"
status_is 200 "Web の /sw.js"
header_is service-worker-allowed "/" "Web の /sw.js"
cmp -s "$work/body" "$work/shell/sw.js" || fail "Web の /sw.js: 書き換えた sw.js と違う"
fetch "$WEB/index.html"
status_is 200 "Web の /index.html"
cmp -s "$work/body" "$work/shell/index.html" || fail "Web の /index.html: 書き換えた index.html と違う"
# 無い URL には画面を返さない（404 と、案内のページ）。以前は、どんな URL にも画面（index.html）を返していて、
# 画面のスクリプトが API の場所を取り違え、JSON の読み取りの誤りを画面に出していた。
for missing in /settings /fdfsdfd /a/b/c/ /index.html/x /404.html; do
    fetch "$WEB$missing"
    status_is 404 "Web の無い URL（$missing）"
    header_is content-type "text/html; charset=utf-8" "Web の無い URL（$missing）"
    header_is cache-control "no-store, no-cache, must-revalidate, max-age=0" "Web の無い URL（$missing）"
    cmp -s "$work/body" docker/nginx/web-not-found.html || fail "Web の無い URL（$missing）: 案内のページと違う"
done

# 12. 許さない Host は 400（Python の TrustedHostMiddleware と同じ文）。/docs は出さない（404）。
fetch "$WEB/" -H 'Host: evil.example'
status_is 400 "許さない Host"
[ "$(cat "$work/body")" = "Invalid host header" ] || fail "許さない Host: 本文が違う"
fetch "$WEB/docs"
status_is 404 "Web の /docs"

# 13. .. で置き場の外を読ませない（nginx は %2e%2e も .. として畳んでから場所を選ぶ）。
fetch "$WEB/static/%2e%2e/%2e%2e/%2e%2e/%2e%2e/etc/passwd"
if grep -q "root:" "$work/body"; then
    fail "置き場の外のファイルが読めた"
fi

# 14. nginx が自分で返す Web の答えを、Python の基準と 1 つ残らず突き合わせる。
python3 docker/nginx/web_golden.py "$WEB" "$WEB_ALLOWED_HOSTS" \
    "$FIXTURES/static_files/expected.json" "$FIXTURES/web_shell/expected.json" \
    || fail "nginx の Web の答えが、Python の基準と違う（上の一覧）"

# 配信に届かないときの案内（CSS を /dlaudio/static/ の下から読むページ）は、ここでは確かめない。配信を止めても、
# nginx は覚えている宛先へつなぎに行って 60 秒待つ（そのあと 504）ので、確かめるたびに 1 分かかる。返す仕組みは
# 上の 2 つと同じ内側の場所で、/dlaudio/ がそのページを指していることは tests/test_error_pages.py が見る。

# 15. 死活の確かめ口（既定の 8081）。上流に尋ねずに 204（管理画面も Web も居ないが 204）。ほかの道すじは 404。
#     アクセスログには出さない。管理画面の口（5001）の /_nginx_health は、いままでどおり管理画面へ回る（居ないので 502）。
fetch "$HEALTH/_nginx_health"
status_is 204 "死活の確かめ口"
[ ! -s "$work/body" ] || fail "死活の確かめ口: 本文がある"
fetch "$HEALTH/"
status_is 404 "死活の確かめ口のほかの道すじ"
fetch "$ADMIN/_nginx_health"
status_is 502 "管理画面の口の /_nginx_health"
if docker logs "$NAME-nginx" 2>/dev/null | grep -q '"GET /_nginx_health HTTP/1.1" 204'; then
    fail "死活の確かめ口: アクセスログに出ている"
fi

# 16. 既定のまま起こしたものは、いままでと同じ（DNS は Docker の 127.0.0.11・働き手の数は auto）。
docker exec "$NAME-nginx" cat /tmp/nginx/sycs.conf > "$work/sycs.conf" || fail "埋めた設定が読めない"
grep -qx 'resolver 127.0.0.11 valid=10s ipv6=off;' "$work/sycs.conf" || fail "既定の resolver が 127.0.0.11 ではない"
docker exec "$NAME-nginx" cat /tmp/nginx/main/sycs-main.conf > "$work/sycs-main.conf" || fail "働き手の数の設定が無い"
grep -qx 'worker_processes  auto;' "$work/sycs-main.conf" || fail "既定の働き手の数が auto ではない"

# 17. k8s で渡す形: SYCS_RESOLVER=auto（resolv.conf の最初の nameserver）・働き手 3・死活の確かめ口 9091。
#     上流の名前は、この DNS で引けること（配信の /dlaudio/health が 200 になること）で確かめる。
docker run -d --name "$NAME-env" --network "$NAME" --read-only --tmpfs /tmp \
    -v "$work/data:/app/data:ro" \
    -e SYCS_RESOLVER=auto \
    -e SYCS_WORKER_PROCESSES=3 \
    -e SYCS_HEALTH_PORT=9091 \
    -e SYCS_CDN_UPSTREAM="$NAME-cdn:5002" \
    -e SYCS_ADMIN_UPSTREAM="$NAME-no-admin:5001" \
    -e SYCS_WEB_UPSTREAM="$NAME-no-web:8000" \
    -e SYCS_WEB_ALLOWED_HOSTS="$WEB_ALLOWED_HOSTS" \
    -p 127.0.0.1:18504:5001 -p 127.0.0.1:18505:9091 "$NGINX_IMAGE" >/dev/null
i=0
until [ "$(curl -sS -o /dev/null -w '%{http_code}' "$ENV_HEALTH/_nginx_health" 2>/dev/null)" = 204 ]; do
    i=$((i + 1))
    [ "$i" -lt 30 ] || fail "2 つ目の nginx（k8s の環境変数）が起きない"
    sleep 1
done
nameserver=$(docker exec "$NAME-env" awk '$1 == "nameserver" { print $2; exit }' /etc/resolv.conf) \
    || fail "2 つ目の nginx の resolv.conf が読めない"
[ -n "$nameserver" ] || fail "2 つ目の nginx の resolv.conf に nameserver が無い"
case "$nameserver" in
    *:*) nameserver="[$nameserver]" ;;
esac
docker exec "$NAME-env" cat /tmp/nginx/sycs.conf > "$work/sycs.conf" || fail "2 つ目の nginx の埋めた設定が読めない"
grep -qxF "resolver $nameserver valid=10s ipv6=off;" "$work/sycs.conf" \
    || fail "SYCS_RESOLVER=auto: resolver が resolv.conf の最初の nameserver（$nameserver）になっていない"
docker logs "$NAME-env" 2>&1 | grep -q "SYCS_RESOLVER=auto なので" || fail "SYCS_RESOLVER=auto: 入口が決め直していない"
fetch "$ENV_ADMIN/dlaudio/health"
status_is 200 "SYCS_RESOLVER=auto で配信へ"
docker exec "$NAME-env" cat /tmp/nginx/main/sycs-main.conf > "$work/sycs-main.conf" || fail "2 つ目の nginx の働き手の数の設定が無い"
grep -qx 'worker_processes  3;' "$work/sycs-main.conf" || fail "SYCS_WORKER_PROCESSES=3 が設定に入っていない"
workers=$(docker exec "$NAME-env" ps | grep -c '[n]ginx: worker process' || true)
[ "$workers" = 3 ] || fail "SYCS_WORKER_PROCESSES=3: 働き手が $workers 個"
fetch "$ENV_HEALTH/_nginx_health"
status_is 204 "SYCS_HEALTH_PORT=9091 の死活の確かめ口"

# 18. 決め直せない値では、nginx は起動しない（入口が止まる）。
if docker run --rm --read-only --tmpfs /tmp -e SYCS_WORKER_PROCESSES=0 "$NGINX_IMAGE" nginx -t >"$work/bad.log" 2>&1; then
    fail "SYCS_WORKER_PROCESSES=0 で起動した"
fi
grep -q "SYCS_WORKER_PROCESSES は auto か 1 以上の数" "$work/bad.log" || fail "SYCS_WORKER_PROCESSES=0: 止めた理由が出ていない"

echo "nginx と配信: 全部思ったとおり"
