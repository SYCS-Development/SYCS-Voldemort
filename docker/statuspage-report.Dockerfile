# statuspage-report サービスのイメージ。中身は docker/statuspage-report.sh。
#
# ■ なぜイメージに焼くのか
#
# docker/postgres-backup.Dockerfile の冒頭と同じ理由（ホストのファイルをバインドマウントすると、デプロイ先に
# ファイルが無いときに Docker が空のディレクトリを作って黙ってマウントし、何も動かないまま再起動を繰り返す）。
# COPY にすれば、ファイルが無いときはビルドが落ちる。
#
# ■ なぜ alpine に、これらを足すか
#
#   curl                 Statuspage の API は、状態の書き換えに PATCH（か PUT）を使う。alpine に最初から入っている
#                        busybox の wget は GET と POST しか出せない
#   postgresql16-client  Postgres につないで、詰まっていないかを見る（psql）。**版は docker-compose.yml の postgres と
#                        揃えること**（新しいサーバーに古い psql でつなぐと、警告が標準エラーに出るようになる）
#   coreutils            DB につなぐのにかかった時間を、ミリ秒で測る（date +%s%N）。busybox の date は %N を空に
#                        するので、秒までしか測れない
#   tzdata               ログの時刻を TZ（Asia/Tokyo）で出す
#   jq                   インシデント（障害の告知）を読み書きする。未解決のものの一覧から自分が起こしたものを探し、
#                        文面（日本語・利用者が変えられる）を JSON に埋める。sed では安全に組めない
#
# 土台は、compose がもう使っている alpine:3.21 に揃えた（取ってくるイメージの種類を増やさない）。
#
# ■ なぜ root のまま動かすか
#
# Postgres のパスワードのファイル（/shared/postgres_password）は、postgres-secret-init が root だけに読める形
# （600）で作る。ほかのサービスも root で読んでいる。ここだけ別の利用者にすると読めず、DB を見られない。
# 代わりに、compose の側でルートを読み取り専用にし、権限を足せないようにしてある（read_only・no-new-privileges）。
FROM alpine:3.21

RUN apk add --no-cache curl postgresql16-client coreutils tzdata jq

COPY docker/statuspage-report.sh /usr/local/bin/statuspage-report.sh

ENTRYPOINT ["/bin/sh", "/usr/local/bin/statuspage-report.sh"]
