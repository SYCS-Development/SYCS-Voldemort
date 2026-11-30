"""W3-2（nginx が自分で返す Web の答え）の変異。

Rust のコードは無いので KIND は python（tests/ の unittest を全部回す。捕まえるのは tests/test_nginx_web.py）。
変える先は、index.html と sw.js を書き換える script・許すホストの map を作る script・nginx の設定に書き写した値・
nginx の答えと基準を突き合わせる道具。nginx を立てて確かめること（smoke.sh）は、ここでは回らない。

Python の Web を消した（2026-11-30）ので、テストは Python の Web と比べるのをやめ、その写し（書き換え）・
消す前に Python と突き合わせて確かめた答えの表（許すホスト）・固定した基準（static_files・web_shell の expected.json）と
比べる形に変えた。変異は 1 つも外していない（どれも、変えたあとのテストのどれかが捕まえる）。
"""

KIND = "python"
MUTS = [
    (
        "変異なし（通るはず）",
        "docker/nginx/web_assets.sh",
        'index_version=$(digest "$src/app.js" "$src/styles.css")',
        'index_version=$(digest "$src/app.js" "$src/styles.css")',
    ),
    (
        "版のハッシュでファイルの間に \\0 を挟まない",
        "docker/nginx/web_assets.sh",
        r"        printf '\000'",
        "        printf ''",
    ),
    (
        "sw.js の版に sw.js 自身を入れない",
        "docker/nginx/web_assets.sh",
        'sw_version=$(digest "$src/app.js" "$src/styles.css" "$src/sw.js")',
        'sw_version=$(digest "$src/app.js" "$src/styles.css")',
    ),
    (
        "?v= の無い app.js の参照に版を足さない",
        "docker/nginx/web_assets.sh",
        r"\\)\\{0,1\\}#static/app.js?v=",
        r"\\)#static/app.js?v=",
    ),
    (
        "app.js の値を ' で止めない",
        "docker/nginx/web_assets.sh",
        r'app_expr="s#static/app\\.js\\(?v=[^$quotes]*',
        r'app_expr="s#static/app\\.js\\(?v=[^\"]*',
    ),
    (
        "1 行に 2 つある styles.css の 2 つ目を書き換えない",
        "docker/nginx/web_assets.sh",
        '#static/styles.css?v=$index_version#g"',
        '#static/styles.css?v=$index_version#"',
    ),
    (
        "CR があっても止まらない",
        "docker/nginx/web_assets.sh",
        '    if grep -q "$cr" "$src/$name"; then',
        "    if false; then",
    ),
    (
        "行の終わりまで続く ?v= の値でも止まらない",
        "docker/nginx/web_assets.sh",
        r'if grep -q "static/app\\.js?v=[^$quotes]*\$" "$src/index.html"; then',
        "if false; then",
    ),
    (
        "CACHE_NAME の宣言が 2 行あっても止まらない",
        "docker/nginx/web_assets.sh",
        '[ "$declarations" -eq 1 ]',
        '[ "$declarations" -ge 1 ]',
    ),
    (
        "書き出す先が置き場と同じでも止まらない",
        "docker/nginx/web_assets.sh",
        'if [ "$(cd "$src" && pwd -P)" = "$(cd "$out" && pwd -P)" ]; then',
        "if false; then",
    ),
    (
        "許すホストの . を正規表現のまま書く",
        "docker/nginx/25-sycs-web-hosts.sh",
        r"""    printf '%s' "$1" | sed 's/[.$()*+]/\\&/g'""",
        "    printf '%s' \"$1\"",
    ),
    (
        "許すホストの $ ( ) + を正規表現のまま書く（. だけ逃がす）",
        "docker/nginx/25-sycs-web-hosts.sh",
        r"""    printf '%s' "$1" | sed 's/[.$()*+]/\\&/g'""",
        r"""    printf '%s' "$1" | sed 's/\./\\./g'""",
    ),
    (
        "*.example.com を Host の頭から比べない（x:a.example.com を許す）",
        "docker/nginx/25-sycs-web-hosts.sh",
        r'                lines="$lines    \"~*^$host_chars*$(escape "$name")$port_end\" 1;$nl"',
        r'                lines="$lines    \"~*$(escape "$name")$port_end\" 1;$nl"',
    ),
    (
        "*.example.com の前を、host に使える文字に限らない（空白や / を含む Host を許す）",
        "docker/nginx/25-sycs-web-hosts.sh",
        r'                lines="$lines    \"~*^$host_chars*$(escape "$name")$port_end\" 1;$nl"',
        r'                lines="$lines    \"~*^[^:]*$(escape "$name")$port_end\" 1;$nl"',
    ),
    (
        "そのままの項目の後ろを閉じない（a.example.com.evil を許す）",
        "docker/nginx/25-sycs-web-hosts.sh",
        r'                lines="$lines    \"~*^$(escape "$name")$port_end\" 1;$nl"',
        r'                lines="$lines    \"~*^$(escape "$name")\" 1;$nl"',
    ),
    (
        "許すホストを、大文字小文字を区別して比べる（starlette 1.6 までの比べ方）",
        "docker/nginx/25-sycs-web-hosts.sh",
        r'                lines="$lines    \"~*^$(escape "$name")$port_end\" 1;$nl"',
        r'                lines="$lines    \"~^$(escape "$name")$port_end\" 1;$nl"',
    ),
    (
        "数字でないポートの Host も許す（starlette 1.6 までの読み方）",
        "docker/nginx/25-sycs-web-hosts.sh",
        r'port_end="(:[0-9]+)?\$"',
        r'port_end="(:.*)?\$"',
    ),
    (
        "[::1] の形の項目を書かない",
        "docker/nginx/25-sycs-web-hosts.sh",
        "        *:*) return 0 ;;",
        "        *:*) return 1 ;;",
    ),
    (
        "[ ] の中の文字を確かめない（[g::1] を書く）",
        "docker/nginx/25-sycs-web-hosts.sh",
        "        *[!0-9A-Fa-f:.]*) return 1 ;;",
        "        __never__) return 1 ;;",
    ),
    (
        "既定の許すホストから 127.0.0.1 を落とす",
        "docker/nginx/25-sycs-web-hosts.sh",
        'default_hosts="localhost,127.0.0.1,::1"',
        'default_hosts="localhost,::1"',
    ),
    (
        "* があっても全部は許さない",
        "docker/nginx/25-sycs-web-hosts.sh",
        "        echo '    default 1;'",
        "        echo '    default 0;'",
    ),
    (
        "使えない文字（: や引用符）を含む項目もそのまま書く",
        "docker/nginx/25-sycs-web-hosts.sh",
        r"""    if printf '%s' "$1" | grep -q "[^A-Za-z0-9._~%!\$&'()+;=-]"; then""",
        "    if false; then",
    ),
    (
        "途中の * で止まらない",
        "docker/nginx/25-sycs-web-hosts.sh",
        "            *'*'*) fail",
        "            __never__) fail",
    ),
    (
        "無い URL にも画面を返す（受け皿に戻す）",
        "docker/nginx/sycs.conf.template",
        "        error_page 404 @sycs_web_page_not_found;\n        return 404;\n",
        "        error_page 404 @sycs_web_page_not_found;\n        try_files /index.html =404;\n",
    ),
    (
        "/index.html で画面を返さない",
        "docker/nginx/sycs.conf.template",
        "    location = /index.html {",
        "    location = /index.htm {",
    ),
    (
        "無い URL の 404 に、案内のページを付けない",
        "docker/nginx/sycs.conf.template",
        "        try_files /404.html =404;",
        "        return 404;",
    ),
    (
        "案内のページをイメージに入れない",
        "docker/nginx/Dockerfile",
        "COPY docker/nginx/web-not-found.html /srv/web/shell/404.html",
        "COPY docker/nginx/web-not-found.html /srv/web/shell/not-found.html",
    ),
    (
        "案内のページを検索に載せる",
        "docker/nginx/web-not-found.html",
        '<meta name="robots" content="noindex" />',
        '<meta name="robots" content="index" />',
    ),
    (
        "アプリの置き場を、開いているページの URL から決める",
        "webapp/static/app.js",
        'const APP_BASE = APP_SCRIPT_URL ? new URL("../", APP_SCRIPT_URL) : new URL("./", document.baseURI);',
        'const APP_BASE = new URL("./", window.location.href);',
    ),
    (
        "予測の答えを、ブラウザの JSON の読み取りにそのまま任せる",
        "webapp/static/app.js",
        '  return await readJson(response, "1週間予測データの取得に失敗しました。");',
        "  return await response.json();",
    ),
    (
        "画面の Cache-Control を no-store でなくする",
        "docker/nginx/sycs-web-index.conf",
        'add_header Cache-Control "no-store, no-cache, must-revalidate, max-age=0" always;',
        'add_header Cache-Control "public, max-age=300" always;',
    ),
    (
        "Referrer-Policy を基準（Python の答え）と違う値にする",
        "docker/nginx/sycs-web-security-headers.conf",
        'add_header Referrer-Policy "no-referrer" always;',
        'add_header Referrer-Policy "same-origin" always;',
    ),
    (
        "予約の先頭から redoc を落とす",
        "docker/nginx/sycs.conf.template",
        r"location ~ ^/(api|static|health|docs|redoc|openapi\.json|sw\.js|manifest\.webmanifest)(/|$) {",
        r"location ~ ^/(api|static|health|docs|openapi\.json|sw\.js|manifest\.webmanifest)(/|$) {",
    ),
    (
        "版つきの static から immutable を落とす",
        "docker/nginx/sycs.conf.template",
        '"200:1" "public, max-age=31536000, immutable";',
        '"200:1" "public, max-age=31536000";',
    ),
    (
        "Range に答える 206 の static に Cache-Control を付けない",
        "docker/nginx/sycs.conf.template",
        '    "206:0" "public, max-age=300, must-revalidate";\n',
        "",
    ),
    (
        "/static の 405 に Allow を付けない（starlette 1.6 までの答え）",
        "docker/nginx/sycs.conf.template",
        '        add_header Allow "GET, HEAD" always;\n',
        "",
    ),
    (
        "型の分からない拡張子を text/plain で返す（starlette 1.6 までの答え）",
        "docker/nginx/static_types.py",
        'UNKNOWN_TYPE = "application/octet-stream"',
        'UNKNOWN_TYPE = "text/plain"',
    ),
    (
        "png にも Vary を付ける",
        "docker/nginx/sycs.conf.template",
        "image/jpeg|image/png|image/webp",
        "image/jpeg|image/webp",
    ),
    (
        "JSON を圧縮しない",
        "docker/nginx/sycs-web-gzip.conf",
        "application/json application/manifest+json",
        "application/manifest+json",
    ),
    (
        "突き合わせで見出しの値を比べない",
        "docker/nginx/web_golden.py",
        "        if name not in ignored and sorted(got.get(name, [])) != sorted(values):",
        "        if False:",
    ),
    (
        "突き合わせで基準に無い見出しを見逃す",
        "docker/nginx/web_golden.py",
        "        if name not in want and name not in NGINX_EXTRA and name not in ignored:",
        "        if False:",
    ),
    (
        "圧縮した答えでも Accept-Ranges を比べる",
        "docker/nginx/web_golden.py",
        '        ignored = ignored | {"accept-ranges"}',
        "        ignored = ignored",
    ),
    (
        "状態だけを比べる例でも見出しまで比べる",
        "docker/nginx/web_golden.py",
        '    if "status" in override:\n        return problems',
        "    if False:\n        return problems",
    ),
]
