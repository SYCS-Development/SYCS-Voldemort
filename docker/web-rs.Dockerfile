# Rust の Web（rust/apps/web。貴金属の公開サイトの API）のイメージ。ビルドの文脈はリポジトリの直下。
#
#   docker build -f docker/web-rs.Dockerfile -t sycs-web-rs .
#
# CI がビルドし、下の cpu-check の段で本番の CPU（Sandy Bridge）のふりをして起動し、自分に 1 回尋ねられることを
# 確かめ、本番の compose と同じ付け方で起こして API が答えることを確かめてから（docker/web-rs-smoke.sh）、main の版を
# GHCR（ghcr.io/<持ち主>/sycs-voldemort-web-rs）に置く（.github/workflows/rust.yml）。本番はそれを取ってくるだけで、
# 本番のサーバーでは Rust をコンパイルしない。切り替え・確かめ方・戻し方は docs/UPGRADE.ja.md の 8.。
#
# ■ Python のイメージと入れ替えて使う（compose の sycs-voldemort-web）
#
# compose は、Web のサービスに `command: python web_main.py` を付けている（Python のイメージのため）。
# このイメージでは、それが sycs-webapp の引数として渡ってくる。sycs-webapp は `--self-check` のほかの引数を読まない
# ので、そのまま起動する。Bot・管理画面と同じく「環境変数 3 つでイメージを入れ替えるだけ」にするために、command は
# 変えさせない（変え忘れると Web が起動しない、という口を作らない）。CI の確かめ（web-rs-smoke.sh）は、この command を
# 付けて起こしている。
#
# ■ nginx の後ろでだけ使う
#
# このイメージが答えるのは `/api/…` と `/health` だけ。`/`・`/index.html`・SPA の経路・`/sw.js`・
# `/manifest.webmanifest`・`/static/…` は 404 を返す（返すのは nginx。docker/nginx/。index.html と sw.js は、nginx の
# イメージを作るときに Python と同じ形に書き換えてある）。だから、切り替える前に nginx に切り替えてあること
# （docs/UPGRADE.ja.md の 6.）。
#
# ■ 焼き込むもの
#
# 実行ファイル 1 つだけ。テンプレートも静的ファイルも持たない（nginx のイメージが持つ）。金属の一覧・純度・予測の
# 計算は実行ファイルの中にある。
#
# ■ 書く場所（compose が付けるもの）
#
#   /app/data（app_data）       ログ（<SETTINGS_DIR>/logs/web.log・web.jsonl。SETTINGS_DIR の既定は /app/data）
#   /shared（shared_secrets）   Postgres のパスワードのファイル（読むだけ）と、VAPID の鍵（/shared/vapid。無ければ作る）
#
# ルートは読み取り専用で動く（compose の read_only）。上の 2 つと /tmp のほかには書かない。
#
# ■ 表は作らない
#
# Python の Web は起動のときに Alembic の移行を流す。Rust の Web は流さず、表の版が合っているかを確かめるだけ
# （合っていなければ、定期の仕事を動かさずにログに残す。API は答える）。本番の表は Python の Web が作ってあるので、
# そのまま切り替えられる。新しく建てるときは、先に Python の Web を 1 回起動して表を作る（UPGRADE の 8.）。
#
# ■ 版
#
# ビルドの Rust は rust/rust-toolchain.toml と揃えること。動かす段は Debian 12（Bot・配信・管理画面と同じ。
# Ubuntu 26.04 系は glibc が x86-64-v3 を要求し、本番の Sandy Bridge では起動しない）。

FROM rust:1.100.0-slim-bookworm AS build
WORKDIR /src
# rust/ だけを持ち込む。.cargo/config.toml（target-cpu=sandybridge）もここに入っている。
# Python の文字の表（sycs-core）は rust/ の下にあり、ビルドのときに焼き込まれる。
COPY rust/ ./
RUN cargo build --release --locked -p sycs-webapp

FROM debian:bookworm-slim AS runtime
# tzdata が無いと TZ=Asia/Tokyo が効かず、ログの時刻が UTC になる（Python のログと並べて読むとずれる）。
# ca-certificates は MetalpriceAPI・為替・ニュース・Groq・Web Push の送り先へ HTTPS でつなぐため。
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates tzdata \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=build /src/target/release/sycs-webapp /usr/local/bin/sycs-webapp
ENV TZ=Asia/Tokyo
EXPOSE 8000
# いまは root で動かす。Bot（root）と同じ app_data ボリュームにログを書き、Python の Web（root）が作った VAPID の
# 鍵のファイル（0600）を読むので、別の利用者にすると読み書きできない（Bot・配信・管理画面の Rust のイメージと同じ）。
ENTRYPOINT ["/usr/local/bin/sycs-webapp"]

# CI だけが使う段。動かす段と同じ中身のまま、QEMU で本番の CPU（Sandy Bridge）のふりをして、待ち受けて自分に
# 尋ねるところまで通す（--self-check。/health に 1 回尋ねる）。Illegal instruction で落ちると、この文言は出ない
# （grep が落ちて失敗する）。
FROM runtime AS cpu-check
RUN apt-get update \
    && apt-get install -y --no-install-recommends qemu-user \
    && rm -rf /var/lib/apt/lists/*
RUN qemu-x86_64 -cpu SandyBridge /usr/local/bin/sycs-webapp --self-check > /tmp/out 2>&1; \
    status=$?; cat /tmp/out; echo "終了コード $status"; \
    [ "$status" = "0" ] && grep -q "Web の確かめ: 応答を受け取りました" /tmp/out

# 何も指定せずにビルドしたとき（compose で作り直すとき）はこの段になる。中身は動かす段そのもの。
FROM runtime AS final
