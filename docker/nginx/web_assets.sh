#!/bin/sh
# Web の index.html と sw.js を、nginx のイメージを作るときに書き換える（webapp/asset_version.py の写し。Python の
# Web と一緒に 2026-11-30 に消した。書き換え方は tests/test_nginx_web.py に写してある）。
#
#   sh docker/nginx/web_assets.sh <静的ファイルの置き場> <書き出す先>
#
# docker/nginx/Dockerfile の assets の段（python:3.13-slim。sh は dash、sed は GNU sed）で、焼き込む webapp/static から
# 作る。書き出す先には index.html と sw.js だけを置く（置き場のファイルは書き換えない。置き場と同じところを書き出す先に
# 渡されたら止まる）。nginx は /・/index.html・受け皿にこの index.html を、/sw.js にこの sw.js を返す（計画 7.・11. の 2）。
#
# ■ Python と同じにしてあること（バイトまで。tests/test_nginx_web.py が render_index_html・render_service_worker の写しと比べる）
#
#   版       _content_hash。ファイルの中身を、それぞれのあとに \0 を挟んでつないだものの sha256 の頭 12 桁
#              index.html の版 = app.js・styles.css
#              sw.js の版      = app.js・styles.css・sw.js（書き換える前の sw.js）
#   index    _ASSET_QUERY_PATTERNS。static/app.js と static/styles.css のあとの「?v=（" と ' 以外の並び）」を ?v=<版> に
#            （?v= が無ければ足す）。app.js を全部済ませてから styles.css
#   sw.js    _CACHE_NAME_PATTERN。const CACHE_NAME = "…" の中身を metal-tracker-<版> に
#
# ■ 止まるとき（Python の正規表現と sed で答えが分かれうる形。黙って違うものを焼かない）
#
#   - index.html・sw.js に CR がある。Python は読むときに CRLF と CR を LF にする（read_text）が、sed はそのまま残す
#   - index.html の ?v= の値が、引用符で閉じずに行の終わりまで続く。Python の [^"'] は改行もまたぐが、sed は行ごと
#   - sw.js に const CACHE_NAME = "…" の行が 1 つでない（無い・2 つある・宣言が行をまたぐ・空白が全角など）
#   - index.html に static/app.js か static/styles.css が無い（書き換える意味が無い。版が付かないまま配ることになる）
#
# LC_ALL=C にするのは、sed と grep にバイトとして読ませるため（地域の設定で [^"'] の読み方が変わらないように）。
set -eu
LC_ALL=C
export LC_ALL

if [ "$#" -ne 2 ]; then
    echo "使い方: sh docker/nginx/web_assets.sh <静的ファイルの置き場> <書き出す先>" >&2
    exit 2
fi
src=$1
out=$2

fail() {
    echo "web_assets.sh: $*" >&2
    exit 1
}

for name in index.html sw.js app.js styles.css; do
    [ -f "$src/$name" ] || fail "$src/$name が無い"
done

mkdir -p "$out"
if [ "$(cd "$src" && pwd -P)" = "$(cd "$out" && pwd -P)" ]; then
    fail "書き出す先が置き場と同じ（置き場のファイルは書き換えない）"
fi

# digest <ファイル>...: _content_hash と同じ版（中身のあとに \0 を 1 つずつ挟んで、sha256 の頭 12 桁）。
digest() {
    for path in "$@"; do
        cat "$path"
        printf '\000'
    done | sha256sum | cut -c1-12
}

# check_version <版>: 16 進の 12 桁であること（sha256sum が無い・読めないときに、空の版で焼かないように）。
check_version() {
    case "$1" in
        '' | *[!0-9a-f]*) fail "版が作れない（「$1」）" ;;
    esac
    [ "${#1}" -eq 12 ] || fail "版が 12 桁でない（「$1」）"
}

index_version=$(digest "$src/app.js" "$src/styles.css")
sw_version=$(digest "$src/app.js" "$src/styles.css" "$src/sw.js")
check_version "$index_version"
check_version "$sw_version"

cr=$(printf '\r')
for name in index.html sw.js; do
    if grep -q "$cr" "$src/$name"; then
        fail "$src/$name に CR がある（Python は LF に直して返すので、sed では同じにならない。改行は LF にする）"
    fi
done

# 引用符 2 つ（" と '）。Python の [^"'] と同じ組。
quotes="\"'"

grep -q 'static/app\.js' "$src/index.html" || fail "$src/index.html に static/app.js が無い"
grep -q 'static/styles\.css' "$src/index.html" || fail "$src/index.html に static/styles.css が無い"
if grep -q "static/app\\.js?v=[^$quotes]*\$" "$src/index.html"; then
    fail "$src/index.html の static/app.js?v= の値が、引用符で閉じずに行の終わりまで続いている"
fi
if grep -q "static/styles\\.css?v=[^$quotes]*\$" "$src/index.html"; then
    fail "$src/index.html の static/styles.css?v= の値が、引用符で閉じずに行の終わりまで続いている"
fi

declaration="const[[:space:]]\\{1,\\}CACHE_NAME[[:space:]]*=[[:space:]]*\"[^\"]*\""
declarations=$(grep -c "$declaration" "$src/sw.js" || true)
[ "$declarations" -eq 1 ] || fail "$src/sw.js の const CACHE_NAME = \"…\" の行が 1 つでない（$declarations 行）"

# render_index_html: app.js を全部済ませてから styles.css（sed は 1 行ずつ、書いた順に当てる。値は行をまたがないことを
# 上で確かめたので、ファイル全体に順に当てる Python と同じになる）。
app_expr="s#static/app\\.js\\(?v=[^$quotes]*\\)\\{0,1\\}#static/app.js?v=$index_version#g"
styles_expr="s#static/styles\\.css\\(?v=[^$quotes]*\\)\\{0,1\\}#static/styles.css?v=$index_version#g"
sed -e "$app_expr" -e "$styles_expr" "$src/index.html" > "$out/index.html"

# render_service_worker: const CACHE_NAME = "…" の中身だけを差し替える（空白はそのまま残す）。
sw_expr="s#\\(const[[:space:]]\\{1,\\}CACHE_NAME[[:space:]]*=[[:space:]]*\"\\)[^\"]*\"#\\1metal-tracker-$sw_version\"#g"
sed -e "$sw_expr" "$src/sw.js" > "$out/sw.js"

grep -q "static/app\\.js?v=$index_version" "$out/index.html" || fail "index.html に版を入れられなかった"
grep -q "metal-tracker-$sw_version\"" "$out/sw.js" || fail "sw.js に版を入れられなかった"

echo "web_assets.sh: index.html の ?v= は $index_version、sw.js の CACHE_NAME は metal-tracker-$sw_version"
