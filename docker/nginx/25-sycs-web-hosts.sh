#!/bin/sh
# Web（8000）の許すホストを、nginx の map にする。公式イメージの入口（/docker-entrypoint.sh）が、起動のたびに番号の順に
# 走らせる（05-sycs-tmp-dirs.sh が置き場を作ったあと）。
#
#   SYCS_WEB_ALLOWED_HOSTS  Python の Web の ALLOWED_HOSTS と同じ書き方（, で区切る）。compose は同じ値を渡す
#   書き出す先              ${NGINX_ENVSUBST_OUTPUT_DIR}/sycs-web-hosts.map（sycs.conf が include する。$sycs_web_host_ok）
#
# nginx が自分で返す Web の答え（/static/…・index.html・sw.js・manifest・予約の 404）は、Python の
# TrustedHostMiddleware と同じく、許さない Host を 400 で断る（/api と /health は上流が自分で確かめる）。決め方は Python と同じ:
#
#   - 並びの読み方は webapp/security.py の load_allowed_hosts。前後の空白を落とし、空の項目は飛ばす。1 つも無ければ
#     localhost,127.0.0.1,::1
#   - 比べ方は starlette の TrustedHostMiddleware。Host の最初の : より前を、大文字小文字を区別して、項目とそのまま
#     比べる。*.example.com は「.example.com で終わる」。* があれば全部許す
#   - * の書き方の誤り（*example.com・a*b）は、Python が起動時に止まる（assert）。ここも止まる（nginx が起動しない）
#
# Python と変えたところ（どれも本番の設定では起きない）:
#
#   - 英数字・.・-・_（と先頭の *.）のほかの文字を含む項目は書かない（標準エラーに出す）。: を含む項目（::1 など）は
#     Python でもどの Host にも合わない（Host の : より前と比べるため）。ほかの文字は、map に書くと設定を壊しうる
#   - www.example.com だけがあって example.com が無いとき、Python は Host: example.com を www へ 307 で回す。ここは 400
#
# 確かめ方: tests/test_nginx_web.py が、この script の map と TrustedHostMiddleware に同じ Host を渡して答えを比べる。
set -eu
LC_ALL=C
export LC_ALL

dir=${NGINX_ENVSUBST_OUTPUT_DIR:-/tmp/nginx}
out="$dir/sycs-web-hosts.map"
tmp="$out.tmp"
default_hosts="localhost,127.0.0.1,::1"

fail() {
    echo "25-sycs-web-hosts.sh: $*" >&2
    exit 1
}

# trim <文字>: 前後の空白（空白・タブ・改行）を落とす。
trim() {
    printf '%s' "$1" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//'
}

# escape <ホスト>: 正規表現の . を \. にする（使える文字は英数字・.・-・_ だけなので、ほかに意味を持つ文字は無い）。
escape() {
    printf '%s' "$1" | sed 's/\./\\./g'
}

nl='
'
# scan <並び>: 並びを読んで、map の行（lines）・全部許すか（allow_any）・空でない項目の数（seen）を決める。
scan() {
    lines=""
    allow_any=0
    seen=0
    index=0
    saved_ifs=$IFS
    IFS=,
    set -f
    for entry in $1; do
        index=$((index + 1))
        entry=$(trim "$entry")
        [ -n "$entry" ] || continue
        seen=$((seen + 1))
        if [ "$entry" = "*" ]; then
            allow_any=1
            continue
        fi
        # TrustedHostMiddleware の起動時の確かめ（* は先頭にだけ、* のあとは . で始める）。
        case "${entry#?}" in
            *'*'*) fail "$index 番目の項目「$entry」: * は先頭にだけ書ける（*.example.com の形）" ;;
        esac
        case "$entry" in
            '*.'*) name=${entry#\*} ;;
            '*'*) fail "$index 番目の項目「$entry」: * のあとは . で始める（*.example.com の形）" ;;
            *) name=$entry ;;
        esac
        case "$name" in
            *[!A-Za-z0-9._-]*)
                echo "25-sycs-web-hosts.sh: $index 番目の項目「$entry」は書かない（英数字・.・-・_ のほかの文字がある）" >&2
                lines="$lines    # $index 番目の項目は、英数字・.・-・_ のほかの文字があるので書かない。$nl"
                continue
                ;;
        esac
        if [ "$name" = "$entry" ]; then
            # そのまま比べる（Host の : より前がちょうど同じ）。
            lines="$lines    \"~^$(escape "$name")(:|\$)\" 1;$nl"
        else
            # *.example.com（Host の : より前が .example.com で終わる）。
            lines="$lines    \"~^[^:]*$(escape "$name")(:|\$)\" 1;$nl"
        fi
    done
    set +f
    IFS=$saved_ifs
}

scan "${SYCS_WEB_ALLOWED_HOSTS-}"
if [ "$seen" -eq 0 ]; then
    scan "$default_hosts"
fi

{
    echo "# 25-sycs-web-hosts.sh が SYCS_WEB_ALLOWED_HOSTS から作った（起動のたびに作り直す）。1 なら許す。"
    echo 'map $http_host $sycs_web_host_ok {'
    if [ "$allow_any" -eq 1 ]; then
        echo '    default 1;'
    else
        echo '    default 0;'
    fi
    printf '%s' "$lines"
    echo '}'
} > "$tmp"
mv "$tmp" "$out"
echo "25-sycs-web-hosts.sh: $out を作った（項目 $seen 個。全部許す: $allow_any）"
