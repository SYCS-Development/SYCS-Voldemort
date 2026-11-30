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
#   - 並びの読み方は webapp/security.py の load_allowed_hosts（Python の Web と一緒に 2026-11-30 に消した）。前後の空白を
#     落とし、空の項目は飛ばす。1 つも無ければ localhost,127.0.0.1,::1
#   - 比べ方は starlette の TrustedHostMiddleware（1.10.0。starlette/_utils.py の parse_host_header）。
#     Host の見出しを `host[:port]` の形で読む。host は「英数字と ._~%!$&'()*+,;=-」の並びか、[…] で囲んだ IP の書き方、
#     port は数字だけ。この形でなければ断る（400）。host を小文字にして、小文字にした項目とそのまま比べる。
#     *.example.com は「.example.com で終わる」。* があれば全部許す（形も確かめない）
#   - * の書き方の誤り（*example.com・a*b）は、Python が起動時に止まる（assert）。ここも止まる（nginx が起動しない）
#
# 1.6 までの starlette は、Host を最初の : で割るだけで、大文字小文字もそのまま比べていた。最初はその版のソースを
# 読んで写していて、CI のテスト（1.10.0 の TrustedHostMiddleware と突き合わせる）で食い違いが分かった（2026-11-30）。
#
# 書かない項目（標準エラーに出す）:
#
#   - Host の見出しの host になりえない書き方（空白・引用符・/ などを含む、[ ] で囲んでいない : を含む。既定の
#     ::1 もこれ）。Python でも、どの Host にも合わない
#
# Python と変えたところ（どれも本番の設定では起きない）:
#
#   - [ ] で囲んだ項目は、中が IPv6 の書き方に使う文字（16 進・:・.）だけで、: が 1 つはあるものだけを書く。
#     IPv6 として正しいかまでは確かめない（Python は、Host の側が IPv6 として読めなければ断る。正しくない書き方の
#     項目を書いたとき、その書き方そのままの Host を、ここは許す）。[v1.…] の形（IPvFuture）は書かない
#   - www.example.com だけがあって example.com が無いとき、Python は Host: example.com を www へ 307 で回す。ここは 400
#
# 確かめ方: tests/test_nginx_web.py が、この script の map に表の Host を渡して、許すか断るかを表と比べる（表の答えは、
# Python の Web を消す前に、この map と TrustedHostMiddleware に同じ Host を渡して、同じだったもの）。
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

# escape <ホスト>: 正規表現で意味を持つ文字（. $ ( ) * +）の前に \ を置く。host に使える文字のうち、正規表現で意味を
# 持つのはこれだけ（^ | ? [ ] { } \ は host に使えないので、ここへは来ない）。
escape() {
    printf '%s' "$1" | sed 's/[.$()*+]/\\&/g'
}

# Host の見出しの host に使える文字（starlette の _HOST_RE の 1 つ目の形。大文字小文字は、map の ~* が問わない）。
host_chars="[a-z0-9._~%!\$&'()*+,;=-]"
# Host の見出しの終わり。あれば「:数字」のポート（数字でないポートは、starlette が見出しごと断る）。
port_end="(:[0-9]+)?\$"

# usable_name <名前>: host に使える文字だけでできているか（* と , は項目の中に来ない。* は先に確かめ、, は区切り）。
usable_name() {
    case "$1" in
        '') return 1 ;;
    esac
    if printf '%s' "$1" | grep -q "[^A-Za-z0-9._~%!\$&'()+;=-]"; then
        return 1
    fi
    return 0
}

# usable_literal <[ ] の中>: IPv6 の書き方に使う文字（16 進・:・.）だけで、: が 1 つはあるか。
usable_literal() {
    case "$1" in
        *[!0-9A-Fa-f:.]*) return 1 ;;
        *:*) return 0 ;;
    esac
    return 1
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
            '*.'*)
                kind=suffix
                name=${entry#\*}
                ;;
            '*'*) fail "$index 番目の項目「$entry」: * のあとは . で始める（*.example.com の形）" ;;
            '['*']')
                kind=literal
                name=${entry#\[}
                name=${name%\]}
                ;;
            *)
                kind=exact
                name=$entry
                ;;
        esac
        usable=0
        if [ "$kind" = literal ]; then
            if usable_literal "$name"; then
                usable=1
            fi
        elif usable_name "$name"; then
            usable=1
        fi
        if [ "$usable" -eq 0 ]; then
            echo "25-sycs-web-hosts.sh: $index 番目の項目「$entry」は書かない（Host の見出しの host になりえない書き方）" >&2
            lines="$lines    # $index 番目の項目は、Host の見出しの host になりえない書き方なので書かない。$nl"
            continue
        fi
        case "$kind" in
            exact)
                # そのまま比べる（host がちょうど同じ。大文字小文字は問わない）。
                lines="$lines    \"~*^$(escape "$name")$port_end\" 1;$nl"
                ;;
            suffix)
                # *.example.com（host が .example.com で終わる）。
                lines="$lines    \"~*^$host_chars*$(escape "$name")$port_end\" 1;$nl"
                ;;
            literal)
                # [::1]（囲みごと、そのまま比べる）。
                lines="$lines    \"~*^\\[$(escape "$name")\\]$port_end\" 1;$nl"
                ;;
        esac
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
