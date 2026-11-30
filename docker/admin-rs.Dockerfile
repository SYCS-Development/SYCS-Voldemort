# Rust の管理画面（rust/apps/admin）のイメージ。ビルドの文脈はリポジトリの直下。
#
#   docker build -f docker/admin-rs.Dockerfile -t sycs-admin-rs .
#
# CI がビルドし、下の cpu-check の段で本番の CPU（Sandy Bridge）のふりをして起動し、自分に 1 回尋ねられることを
# 確かめ、本番の compose と同じ付け方で起こして画面を確かめてから（docker/admin-rs-smoke.sh）、main の版を GHCR
# （ghcr.io/<持ち主>/sycs-voldemort-admin-rs）に置く（.github/workflows/rust.yml）。本番はそれを取ってくるだけで、
# 本番のサーバーでは Rust をコンパイルしない。切り替え・確かめ方・戻し方は docs/UPGRADE.ja.md の 7.。
#
# ■ Python のイメージと入れ替えて使う（compose の sycs-voldemort-admin）
#
# compose は、管理画面のサービスに `command: python admin_main.py` を付けている（Python のイメージのため）。
# このイメージでは、それが sycs-admin の引数として渡ってくる。sycs-admin は `--self-check` のほかの引数を読まない
# ので、そのまま起動する。Bot と同じく「環境変数 3 つでイメージを入れ替えるだけ」にするために、command は変えさせない
# （変え忘れると管理画面が起動しない、という口を作らない）。CI の確かめ（admin-rs-smoke.sh）は、この command を
# 付けて起こしている。
#
# ■ nginx の後ろでだけ使う
#
# このイメージは `/static/` のファイルを返さない（404）。返すのは nginx（docker/nginx/。管理画面の静的ファイルを
# 焼き込んである）。`/dlaudio/` も持たない（Rust の配信。docker/cdn-rs.Dockerfile）。だから、切り替える前に
# nginx と Rust の配信に切り替えてあること（docs/UPGRADE.ja.md の 6.）。
#
# ■ 焼き込むもの
#
#   webapp_admin/templates → /app/webapp_admin/templates   画面のテンプレート（Python と同じファイル。minijinja が
#                                                           Jinja2 と同じ HTML を書く。基準で確かめてある）
#   webapp_admin/static    → /app/webapp_admin/static      `admin_asset_url` が、ファイルの時刻と大きさから版（?v=）を
#                                                           作るのに見るだけ。nginx のイメージと同じく、CSS と JS を
#                                                           最小化してから入れる（scripts/minify_assets.py。この
#                                                           ビルドの段の写しにだけ当てる）
#
# 置き場の場所は、sycs-admin の既定（作業ディレクトリからの webapp_admin/templates・webapp_admin/static）に合わせて
# /app の下にしてある（ADMIN_TEMPLATES_DIR・ADMIN_STATIC_DIR を渡さなくてよい）。
#
# ■ 版
#
# ビルドの Rust は rust/rust-toolchain.toml と揃えること。動かす段は Debian 12（Bot・配信と同じ。Ubuntu 26.04 系は
# glibc が x86-64-v3 を要求し、本番の Sandy Bridge では起動しない）。

FROM rust:1.100.0-slim-bookworm AS build
WORKDIR /src
# rust/ だけを持ち込む。.cargo/config.toml（target-cpu=sandybridge）もここに入っている。
# 設定パネルの定義（schema.json）と Python の文字の表は rust/ の下にあり、ビルドのときに焼き込まれる。
COPY rust/ ./
RUN cargo build --release --locked -p sycs-admin

# 静的ファイル（版を作るのに見るだけ）。nginx のイメージの assets の段と同じ道具・同じ版で最小化する。
FROM python:3.13-slim AS assets
WORKDIR /app
COPY requirements.txt ./
RUN pip install --no-cache-dir $(grep -E '^(rcssmin|rjsmin)==' requirements.txt)
COPY scripts/minify_assets.py scripts/minify_assets.py
COPY webapp_admin/static webapp_admin/static
RUN python scripts/minify_assets.py

FROM debian:bookworm-slim AS runtime
# tzdata が無いと TZ=Asia/Tokyo が効かず、ログの時刻が UTC になる（Python のログと並べて読むとずれる）。
# ca-certificates は Discord・Groq・P2P地震情報・Google News へ HTTPS でつなぐため（無いと全部つながらない）。
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates tzdata \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=build /src/target/release/sycs-admin /usr/local/bin/sycs-admin
COPY webapp_admin/templates /app/webapp_admin/templates
COPY --from=assets /app/webapp_admin/static /app/webapp_admin/static
ENV TZ=Asia/Tokyo
EXPOSE 5001
# いまは root で動かす。Bot（root）と同じ app_data ボリュームの置き場（設定の鍵のファイル・ログ・DJAudio の
# キャッシュの掃除）を読み書きするので、別の利用者にすると書けない（Bot・配信の Rust のイメージと同じ）。
ENTRYPOINT ["/usr/local/bin/sycs-admin"]

# CI だけが使う段。動かす段と同じ中身のまま、QEMU で本番の CPU（Sandy Bridge）のふりをして、待ち受けて自分に
# 尋ねるところまで通す（--self-check。テンプレートを読んで、旧 URL への要求にログイン画面への 303 を返す）。
# Illegal instruction で落ちると、この文言は出ない（grep が落ちて失敗する）。
FROM runtime AS cpu-check
RUN apt-get update \
    && apt-get install -y --no-install-recommends qemu-user \
    && rm -rf /var/lib/apt/lists/*
RUN qemu-x86_64 -cpu SandyBridge /usr/local/bin/sycs-admin --self-check > /tmp/out 2>&1; \
    status=$?; cat /tmp/out; echo "終了コード $status"; \
    [ "$status" = "0" ] && grep -q "管理画面の確かめ: 応答を受け取りました" /tmp/out

# 何も指定せずにビルドしたとき（compose で作り直すとき）はこの段になる。中身は動かす段そのもの。
FROM runtime AS final
