# 管理画面（5001）・Web（8000）・配信（/dlaudio/）の前に立つ nginx のイメージ。ビルドの文脈はリポジトリの直下。
#
#   docker build -f docker/nginx/Dockerfile -t sycs-nginx .
#
# CI がビルドし、下の cpu-check の段で本番の CPU（Sandy Bridge）のふりをして設定を読ませ、つないで確かめてから
# （docker/nginx/smoke.sh）、main の版を GHCR（ghcr.io/<持ち主>/sycs-voldemort-nginx）に置く（.github/workflows/rust.yml）。
# 本番はそれを取ってくるだけ。compose では、外から届くただ 1 つのコンテナ（ホストの 5001・8001。docs/UPGRADE.ja.md）。
#
# ■ 焼き込むもの
#
#   webapp_admin/static → /srv/admin/static   JS を最小化してから（scripts/minify_assets.py。以前の Python のイメージと
#                                             同じ。版は docker/assets-requirements.txt の rcssmin・rjsmin。このビルドの段の
#                                             写しにだけ当てる）。CSS は Tailwind が作って最小化した css/app.css の 1 本で、
#                                             そのまま置く（minify_assets.py が、先頭の /*! tailwindcss を見て飛ばす）
#   webapp/static       → /srv/web/static     最小化しないで、そのまま（以前の Python のイメージと同じ）
#   webapp/static の index.html・sw.js を書き換えたもの → /srv/web/shell
#                                             版（?v= と CACHE_NAME）を中身のハッシュにしたもの（docker/nginx/web_assets.sh。
#                                             以前の Python〔webapp/asset_version.py〕が返すたびに作っていたものと同じバイト）。
#                                             /srv/web/static と同じ中身から作るので、版と中身がいつも同じイメージから来る
#   docker/nginx/web-not-found.html → /srv/web/shell/404.html
#                                             無い URL に返す案内のページ（404）。画面を返すのは / と /index.html だけ
#   static-types.conf   → /etc/nginx/          拡張子ごとの Content-Type を Python の mimetypes に聞いて作る（static_types.py）
#   sycs-web-*.conf     → /etc/nginx/          Web の見出し・圧縮・ホストと 405 の確かめ（sycs.conf.template が include する）
#
# ■ 版
#
# nginx は公式の alpine の版を決め打ち。上げるときは、この行を書き換えるコミットとして行う。

FROM python:3.13-slim AS assets
WORKDIR /app
COPY docker/assets-requirements.txt ./
RUN pip install --no-cache-dir -r assets-requirements.txt
COPY scripts/minify_assets.py scripts/minify_assets.py
COPY docker/nginx/static_types.py docker/nginx/static_types.py
COPY docker/nginx/web_assets.sh docker/nginx/web_assets.sh
COPY webapp_admin/static webapp_admin/static
COPY webapp/static webapp/static
RUN python scripts/minify_assets.py \
    && python docker/nginx/static_types.py webapp_admin/static webapp/static > static-types.conf \
    && cat static-types.conf \
    && sh docker/nginx/web_assets.sh webapp/static web-shell

FROM nginx:1.28.0-alpine AS runtime
# 公式イメージの既定の server（80 番の welcome ページ）は使わない。
RUN rm -f /etc/nginx/conf.d/default.conf
COPY docker/nginx/nginx.conf /etc/nginx/nginx.conf
COPY docker/nginx/sycs.conf.template /etc/nginx/templates/sycs.conf.template
# nginx.conf の一番外側に置くもの（worker_processes）。templates/main/ の下に置くと、入口が /tmp/nginx/main/ に書く
# （http の中で読む /tmp/nginx/*.conf には当たらない）。
COPY docker/nginx/sycs-main.conf.template /etc/nginx/templates/main/sycs-main.conf.template
COPY docker/nginx/sycs-web-security-headers.conf docker/nginx/sycs-web-gzip.conf docker/nginx/sycs-web-guard.conf docker/nginx/sycs-web-shell.conf docker/nginx/sycs-web-index.conf /etc/nginx/
# 配信の案内のページが /dlaudio/static/ の下から読む 2 つのファイルに付ける見出し（管理画面の /static/ と同じもの）。
COPY docker/nginx/sycs-admin-static-headers.conf /etc/nginx/
COPY --chmod=0755 docker/nginx/05-sycs-tmp-dirs.sh /docker-entrypoint.d/05-sycs-tmp-dirs.sh
# テンプレートを埋める前に、SYCS_RESOLVER（auto なら resolv.conf から）・SYCS_WORKER_PROCESSES・SYCS_HEALTH_PORT を
# 決め直して確かめる。.envsh は、入口のシェルの中で読まれる（実行できる印が無いと、入口は飛ばす）。
COPY --chmod=0755 docker/nginx/15-sycs-env.envsh /docker-entrypoint.d/15-sycs-env.envsh
COPY --chmod=0755 docker/nginx/25-sycs-web-hosts.sh /docker-entrypoint.d/25-sycs-web-hosts.sh
COPY --from=assets /app/static-types.conf /etc/nginx/sycs-static-types.conf
COPY --from=assets /app/webapp_admin/static /srv/admin/static
COPY --from=assets /app/webapp/static /srv/web/static
COPY --from=assets /app/web-shell /srv/web/shell
# 無い URL に返す案内のページ（404）。index.html・sw.js と同じ置き場に置くが、/404.html という URL では開けない
# （画面を返すのは / と /index.html だけ。sycs.conf.template）。
COPY docker/nginx/web-not-found.html /srv/web/shell/404.html
# 上流（管理画面・配信・Web のアプリ）に届かないときに nginx が自分で返す 502・503・504 の案内のページ
# （sycs.conf.template の error_page。内側の場所 /_sycs_gateway_error/ から返す）。
COPY docker/nginx/gateway-error-admin.html /srv/errors/_sycs_gateway_error/admin.html
COPY docker/nginx/gateway-error-dlaudio.html /srv/errors/_sycs_gateway_error/dlaudio.html
COPY docker/nginx/gateway-error-web.html /srv/errors/_sycs_gateway_error/web.html
# 設定のテンプレートの埋め方（公式イメージの入口が読む）と、上流などの既定。compose の環境変数で上書きする。
# SYCS_WEB_ALLOWED_HOSTS は書かない（無ければ 25-sycs-web-hosts.sh が、以前の Python と同じ既定を使う）。
# SYCS_RESOLVER の既定は 127.0.0.11 のまま（auto にしない理由は 15-sycs-env.envsh の冒頭。k8s では auto を渡す）。
ENV NGINX_ENVSUBST_OUTPUT_DIR=/tmp/nginx \
    NGINX_ENVSUBST_FILTER=^SYCS_ \
    SYCS_ADMIN_UPSTREAM=sycs-voldemort-admin:5001 \
    SYCS_WEB_UPSTREAM=sycs-voldemort-web:8000 \
    SYCS_CDN_UPSTREAM=sycs-voldemort-cdn:5002 \
    SYCS_DJAUDIO_CACHE_DIR=/app/data/djaudio_cache \
    SYCS_RESOLVER=127.0.0.11 \
    SYCS_SECURE_COOKIES=false \
    SYCS_WORKER_PROCESSES=auto \
    SYCS_HEALTH_PORT=8081 \
    TZ=Asia/Tokyo
# 死活の確かめ口（SYCS_HEALTH_PORT。既定 8081）は、ここに書かない（k8s の probe が尋ねるだけで、外へ出す口ではない。
# sycs.conf.template の「■ 死活の確かめ口」）。HEALTHCHECK も付けない（compose の振る舞いを変えない）。
EXPOSE 5001 8000

# CI だけが使う段。動かす段と同じ中身のまま、テンプレートを埋めて設定を読ませ（nginx -t）、同じことを QEMU で
# 本番の CPU（Sandy Bridge）のふりをして繰り返す。Illegal instruction で落ちれば、ビルドが失敗する。
FROM runtime AS cpu-check
RUN apk add --no-cache qemu-x86_64
RUN /docker-entrypoint.sh nginx -t \
    && cat /tmp/nginx/main/sycs-main.conf \
    && cat /tmp/nginx/sycs.conf \
    && cat /tmp/nginx/sycs-web-hosts.map \
    && qemu-x86_64 -cpu SandyBridge /usr/sbin/nginx -t

# 何も指定せずにビルドしたとき（compose で作り直すとき）はこの段になる。中身は動かす段そのもの
# （CI だけの段〔qemu 入り〕が本番のイメージにならないよう、最後に置き直す）。
FROM runtime AS final
