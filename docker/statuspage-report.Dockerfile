# statuspage-report サービスのイメージ。中身は docker/statuspage-report.sh。
#
# ■ なぜイメージに焼くのか
#
# docker/postgres-backup.Dockerfile の冒頭と同じ理由（ホストのファイルをバインドマウントすると、デプロイ先に
# ファイルが無いときに Docker が空のディレクトリを作って黙ってマウントし、何も動かないまま再起動を繰り返す）。
# COPY にすれば、ファイルが無いときはビルドが落ちる。
#
# ■ なぜ alpine に curl を足すか
#
# Statuspage の API は、状態の書き換えに PATCH（か PUT）を使う。alpine に最初から入っている busybox の wget は
# GET と POST しか出せないので、curl が要る。土台は、compose がもう使っている alpine:3.21 に揃えた
# （取ってくるイメージの種類を増やさない）。tzdata は、ログの時刻を TZ（Asia/Tokyo）で出すため。
FROM alpine:3.21

RUN apk add --no-cache curl tzdata

COPY docker/statuspage-report.sh /usr/local/bin/statuspage-report.sh

# root で動かす理由が無い（外へ出ていくだけで、ファイルは /tmp にしか書かない）。
USER nobody

ENTRYPOINT ["/bin/sh", "/usr/local/bin/statuspage-report.sh"]
