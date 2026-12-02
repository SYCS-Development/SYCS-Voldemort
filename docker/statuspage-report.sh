#!/bin/sh
# 公開の稼働状況ページ（Atlassian Statuspage）へ、死活と応答時間を送る。docker-compose.yml の
# statuspage-report が実行する。
#
# ■ なぜ要るか
#
# Statuspage のページは、置いただけでは手で書いた状態（Operational）を出し続ける。Bot が落ちても緑のままで、
# 稼働率（Uptime）も 100% のまま積み上がる。**見に来た人に嘘を見せるページになる。** ここが 1 分おきに実際に
# 確かめて、変わったときだけ Statuspage の状態を書き換える。稼働率は、Statuspage がその状態の履歴から自分で出す。
#
# ■ 何を見るか
#
#   Bot        管理画面の /metrics の sycs_up{app="bot"}（Bot は HTTP の口を持たない）
#   管理画面   nginx を通したログイン画面（客と同じ道）。かかった時間が応答時間になる
#   Web        nginx を通した /health。かかった時間が応答時間になる
#   nginx      上の 2 つは、どちらも nginx を通して呼んでいる。遅いほうを「サイトの応答時間」として送る
#              （Statuspage の無料のプランは、グラフが 2 つまで。サイト 2 つを 1 本にまとめるため）
#   配信       管理画面の /metrics の sycs_up{app="cdn"}
#   Discord    管理画面の /metrics の sycs_bot_gateway_latency_seconds（Bot が測った、Discord のゲートウェイとの
#              往復。サーバーから Discord までの ping にあたる）。数だけを送る（部品の状態にはしない）
#   DB         Postgres につないで、軽い問い合わせを 1 つ流す。つなぎはじめてから答えが返るまでの時間を送る。
#              つないでいる数（上限の 8 割から）とロック待ちを見て、詰まり気味ならログに言う（部品の状態にはしない）
#
# ■ ここからは見えないもの
#
# **サーバーごと落ちたとき（電源・回線・Docker）は、ここも一緒に止まるので、ページは最後に送った状態のまま残る。**
# 応答時間のグラフが途切れることでしか分からない。外から見張る仕組みは、ここには無い（docs/MONITORING.ja.md の 7.）。
# 測るのは同じサーバーの中からなので、応答時間には客の回線と Cloudflare のぶんが入らない。
#
# ■ なぜ compose の中に直接書かず、ファイルにしてイメージに焼くか
#
# docker/postgres-backup.sh と同じ（長いシェルを YAML に書くと `sh -n` に掛けられない。ホストのファイルを
# バインドマウントすると、置き忘れたときに Docker が空のディレクトリを作って黙って動かない）。
set -eu

API_BASE="${STATUSPAGE_API_BASE:-https://api.statuspage.io/v1}"
INTERVAL="${STATUSPAGE_INTERVAL_SECONDS:-60}"
# 何回続けて落ちていたら「落ちた」と送るか。1 回の取りこぼし（再デプロイの数秒・一瞬の詰まり）で赤くしない。
DOWN_AFTER="${STATUSPAGE_DOWN_AFTER:-3}"
# 何回続けて動いていたら「戻った」と送るか。起きたり落ちたりを繰り返しているあいだは緑にしない。
UP_AFTER="${STATUSPAGE_UP_AFTER:-2}"
TIMEOUT="${STATUSPAGE_PROBE_TIMEOUT_SECONDS:-10}"
METRICS_URL="${STATUSPAGE_METRICS_URL:-http://sycs-voldemort-admin:5001/metrics}"
ADMIN_URL="${STATUSPAGE_ADMIN_URL:-http://sycs-voldemort-nginx:5001/admin/login}"
WEB_URL="${STATUSPAGE_WEB_URL:-http://sycs-voldemort-nginx:8000/health}"
# Web は、許したホスト（ALLOWED_HOSTS）でない Host を 400 で断る。コンテナの名前では通らないので、
# 既定で許されている localhost を名乗る。ALLOWED_HOSTS から localhost を外したら、ここも合わせること。
WEB_HOST="${STATUSPAGE_WEB_HOST:-localhost}"
# Postgres（compose の postgres。パスワードは、ほかのサービスと同じファイルから読む）。POSTGRES_HOST が空なら、DB は見ない。
PG_HOST="${POSTGRES_HOST:-}"
PG_PORT="${POSTGRES_PORT:-5432}"
PG_USER="${POSTGRES_USER:-metal_user}"
PG_DB="${POSTGRES_DB:-metal_prices}"
PG_PASSWORD_FILE="${POSTGRES_PASSWORD_FILE:-/shared/postgres_password}"
# つないでいる数が上限（max_connections）のこの割合に届いたら、詰まり気味と見る。上限に当たると、アプリは
# つなげずに 500 を返しはじめる。当たる前に言う。
DB_BUSY_PERCENT=80
# 詰まり気味と言うのは、2 回続けて見えてから（一瞬のロック待ちは、ふつうに起きる）。
DB_BUSY_AFTER=2
# 流す問い合わせ。「つないでいる数・上限・ロック待ちの数」を 1 行で返す。pg_stat_activity を読むだけで、表には触らない。
DB_QUERY="SELECT count(*) FILTER (WHERE backend_type = 'client backend'), current_setting('max_connections'), count(*) FILTER (WHERE wait_event_type = 'Lock') FROM pg_stat_activity"

STATE=/tmp/statuspage-report

log() {
	echo "[statuspage-report] $(date '+%Y-%m-%d %H:%M:%S') $*"
}

die() {
	echo "[statuspage-report] $(date '+%Y-%m-%d %H:%M:%S') $*" >&2
	exit 1
}

# 環境変数の値から、空白と改行を落とす。Windows で書いた .env は行末が CRLF で、値の末尾に \r が付く。
# 付いたまま Authorization に入れると、鍵が正しくても 401 になり、ログからは理由が分からない。
clean() {
	printf '%s' "$1" | tr -d ' \t\r\n'
}

API_KEY=$(clean "${STATUSPAGE_API_KEY:-}")
PAGE_ID=$(clean "${STATUSPAGE_PAGE_ID:-}")
COMPONENT_bot=$(clean "${STATUSPAGE_COMPONENT_BOT:-}")
COMPONENT_admin=$(clean "${STATUSPAGE_COMPONENT_ADMIN:-}")
COMPONENT_web=$(clean "${STATUSPAGE_COMPONENT_WEB:-}")
COMPONENT_cdn=$(clean "${STATUSPAGE_COMPONENT_CDN:-}")
METRIC_admin=$(clean "${STATUSPAGE_METRIC_ADMIN:-}")
METRIC_web=$(clean "${STATUSPAGE_METRIC_WEB:-}")
METRIC_nginx=$(clean "${STATUSPAGE_METRIC_NGINX:-}")
METRIC_gateway=$(clean "${STATUSPAGE_METRIC_GATEWAY:-}")
METRIC_db=$(clean "${STATUSPAGE_METRIC_DB:-}")
# インシデント（障害の告知）。部品を major_outage に書き換えたときに起こし、部品が全部 operational に戻ったら
# resolved にする（docs/MONITORING.ja.md の 7.5）。既定は起こさない。
INCIDENTS=$(clean "${STATUSPAGE_INCIDENTS:-false}")
# 購読者（メール・SMS・Webhook）へ知らせるか。Statuspage の deliver_notifications。
INCIDENT_NOTIFY=$(clean "${STATUSPAGE_INCIDENT_NOTIFY:-false}")
# 文面。{components} は、落ちた部品の名前（Statuspage に付けた名前を「・」でつないだもの）に置き換わる。
# 空なら既定の日本語。行末の \r（Windows で書いた .env）だけ落とす（文の中の空白は残す）。
INCIDENT_NAME=$(printf '%s' "${STATUSPAGE_INCIDENT_NAME:-}" | tr -d '\r')
INCIDENT_BODY=$(printf '%s' "${STATUSPAGE_INCIDENT_BODY:-}" | tr -d '\r')
INCIDENT_RESOLVED_BODY=$(printf '%s' "${STATUSPAGE_INCIDENT_RESOLVED_BODY:-}" | tr -d '\r')
[ -n "$INCIDENT_NAME" ] || INCIDENT_NAME="{components} が使えなくなっています"
[ -n "$INCIDENT_BODY" ] || INCIDENT_BODY="{components} が応答していません。原因を調べています。"
[ -n "$INCIDENT_RESOLVED_BODY" ] || INCIDENT_RESOLVED_BODY="{components} は復旧しました。ご迷惑をおかけしました。"
LABEL_bot="Bot"
LABEL_admin="管理画面"
LABEL_web="Web"
LABEL_cdn="配信"
LABEL_nginx="nginx"
LABEL_gateway="Discord への ping"
LABEL_db="DB"

# 数の設定は、1 以上の整数でなければ止める（0 や空で回すと、待たずに回り続けて API に断られる）。
for pair in "STATUSPAGE_INTERVAL_SECONDS=$INTERVAL" "STATUSPAGE_DOWN_AFTER=$DOWN_AFTER" \
	"STATUSPAGE_UP_AFTER=$UP_AFTER" "STATUSPAGE_PROBE_TIMEOUT_SECONDS=$TIMEOUT"; do
	case ${pair#*=} in
	'' | *[!0-9]* | 0*) die "${pair%%=*} が 1 以上の整数でない: ${pair#*=}" ;;
	esac
done

for pair in "STATUSPAGE_INCIDENTS=$INCIDENTS" "STATUSPAGE_INCIDENT_NOTIFY=$INCIDENT_NOTIFY"; do
	case ${pair#*=} in
	true | false) ;;
	*) die "${pair%%=*} が true か false でない: ${pair#*=}" ;;
	esac
done

# ID は、URL のパスにそのまま入れる。英小文字と数字のほかが入っていたら止める（別の URL を叩かない）。
for pair in "STATUSPAGE_PAGE_ID=$PAGE_ID" "STATUSPAGE_COMPONENT_BOT=$COMPONENT_bot" \
	"STATUSPAGE_COMPONENT_ADMIN=$COMPONENT_admin" "STATUSPAGE_COMPONENT_WEB=$COMPONENT_web" \
	"STATUSPAGE_COMPONENT_CDN=$COMPONENT_cdn" "STATUSPAGE_METRIC_ADMIN=$METRIC_admin" \
	"STATUSPAGE_METRIC_WEB=$METRIC_web" "STATUSPAGE_METRIC_NGINX=$METRIC_nginx" \
	"STATUSPAGE_METRIC_GATEWAY=$METRIC_gateway" \
	"STATUSPAGE_METRIC_DB=$METRIC_db"; do
	case ${pair#*=} in
	*[!a-z0-9]*) die "${pair%%=*} に、英小文字と数字のほかの字が入っている" ;;
	esac
done

get() {
	eval "printf '%s' \"\${$1:-}\""
}

put() {
	eval "$1=\$2"
}

# 同じ行を毎回出さない（1 分おきに回るので、直るまで同じ行でログが埋まる）。言うことが変わったときだけ出す。
say_once() {
	if [ "$(get "said_$1")" != "$2" ]; then
		put "said_$1" "$2"
		log "$2"
	fi
}

# probe <URL> [Host]: 「<HTTP の状態> <かかったミリ秒>」を書く。届かなければ何も書かずに 1 を返す。
probe() {
	if [ -n "${2:-}" ]; then
		out=$(curl -sS -o /dev/null -m "$TIMEOUT" -H "Host: $2" -w '%{http_code} %{time_total}' "$1" 2>/dev/null) || return 1
	else
		out=$(curl -sS -o /dev/null -m "$TIMEOUT" -w '%{http_code} %{time_total}' "$1" 2>/dev/null) || return 1
	fi
	echo "$out" | awk '{ printf "%s %d\n", $1, $2 * 1000 + 0.5 }'
}

# up_of <アプリ>: /metrics の sycs_up{app="<アプリ>"} を up（1）・down（0）にして書く。行が無ければ unknown。
#
# **行が無いのを down にしないこと。** /metrics を読めなかったとき・Valkey が落ちているとき・Bot が 1 度も報告して
# いないときは、行そのものが出ない。それを「落ちた」と送ると、管理画面が 1 つ落ちただけで Bot と配信まで赤くなる。
up_of() {
	value=$(printf '%s\n' "$metrics" | sed -n "s/^sycs_up{app=\"$1\"} \\([01]\\)\$/\\1/p" | head -n 1)
	case $value in
	1) echo up ;;
	0) echo down ;;
	*) echo unknown ;;
	esac
}

# gauge_of <名前>: /metrics の「sycs_<名前>{…} <数>」の数を書く。行が無ければ何も書かない。
gauge_of() {
	printf '%s\n' "$metrics" | sed -n "s/^sycs_$1\\({[^}]*}\\)\\{0,1\\} \\([0-9.eE+-]\\{1,\\}\\)\$/\\2/p" | head -n 1
}

# probe_db: Postgres につないで問い合わせを 1 つ流し、「<ミリ秒> <つないでいる数> <上限> <ロック待ちの数>」を書く。
# つなげない・答えが返らないときは、何も書かずに 1 を返す（理由は $STATE/db.err）。
#
# 測るのは、つなぎはじめてから答えが返るまで（認証と、Postgres が接続 1 本のためにプロセスを起こす時間を含む）。
# 問い合わせだけの時間は、詰まっていてもほとんど動かない。つなぐところが、メモリや接続数で詰まると先に遅くなる。
#
# 読み取り専用にして、5 秒で打ち切る（ここが DB を書き換えたり、重い問い合わせで DB を詰まらせたりしないため）。
probe_db() {
	password=$(cat "$PG_PASSWORD_FILE" 2>"$STATE/db.err") || return 1
	started=$(date +%s%N)
	row=$(PGPASSWORD="$password" PGCONNECT_TIMEOUT="$TIMEOUT" \
		PGOPTIONS='-c default_transaction_read_only=on -c statement_timeout=5000' \
		psql -X -A -t -F ' ' -h "$PG_HOST" -p "$PG_PORT" -U "$PG_USER" -d "$PG_DB" -c "$DB_QUERY" 2>"$STATE/db.err") || return 1
	finished=$(date +%s%N)
	echo "$(((finished - started) / 1000000)) $row"
}

# api <メソッド> <パス> [JSON]: 応答の本文を $STATE/api.body に置く。2xx でなければ 1 を返し、理由を api_error に入れる。
#
# 鍵は、コマンドの引数に書かずにファイルから読ませる（引数は、同じコンテナの ps から見える）。
api() {
	# 鍵 1 つにつき 1 秒に 1 回まで（超えると 420・429 で断られる）。呼ぶ前に必ず 1 秒あける。
	sleep 1
	if [ -n "${3:-}" ]; then
		code=$(curl -sS -m 20 -o "$STATE/api.body" -w '%{http_code}' -X "$1" -H @"$STATE/auth" \
			-H 'Content-Type: application/json' -d "$3" "$API_BASE$2" 2>"$STATE/api.err") || code=""
	else
		code=$(curl -sS -m 20 -o "$STATE/api.body" -w '%{http_code}' -X "$1" -H @"$STATE/auth" \
			"$API_BASE$2" 2>"$STATE/api.err") || code=""
	fi
	case $code in
	2??) return 0 ;;
	"") api_error="届かない: $(head -c 200 "$STATE/api.err" | tr '\n' ' ')" ;;
	*) api_error="HTTP $code: $(head -c 200 "$STATE/api.body" | tr '\n' ' ')" ;;
	esac
	return 1
}

# ■ インシデント
#
# 自分が起こしたものは、metadata の sycs_voldemort.source が statuspage-report のもの。**手元の覚えには頼らない**
# （k3s では Pod を作り直すと /tmp が消える）。毎回、未解決のインシデントを読んで決める。
#
# unresolved: 未解決のインシデントを $STATE/unresolved.json に置く。読めなければ 1 を返す。
unresolved() {
	api GET "/pages/$PAGE_ID/incidents/unresolved" || return 1
	cp "$STATE/api.body" "$STATE/unresolved.json"
}

# incident_down <名前> <部品の ID> <部品の名前>: その部品を含む未解決のインシデントが無ければ起こす。
#
#   - もうある（自分が起こしたものでも、人が手で起こしたものでも）なら、何もしない（二重に告知しない）
#   - 自分が起こした未解決のものがほかの部品であれば、そこへこの部品を足す（同時に落ちたものを 1 つにまとめる）
#   - どちらも無ければ、investigating で起こす
incident_down() {
	label=$(get "LABEL_$1")
	if ! unresolved; then
		say_once "incident_$1" "$label: 未解決のインシデントを読めない（$api_error）。次の回にやり直す"
		return 1
	fi
	if jq -e --arg c "$2" 'any(.[]; any(.components[]?; .id == $c))' "$STATE/unresolved.json" >/dev/null; then
		return 0
	fi
	own=$(jq -r 'first(.[] | select((.metadata.sycs_voldemort.source? // "") == "statuspage-report") | .id) // empty' \
		"$STATE/unresolved.json")
	if [ -n "$own" ]; then
		payload=$(jq -c --arg id "$own" --arg c "$2" --arg n "$3" --arg tpl "$INCIDENT_BODY" \
			--argjson notify "$INCIDENT_NOTIFY" '
			(.[] | select(.id == $id)) as $i
			| ([$i.components[]?.name] + [$n] | join("・")) as $names
			| {incident: {
				status: $i.status,
				body: ($tpl | gsub("\\{components\\}"; $names)),
				component_ids: ([$i.components[]?.id] + [$c]),
				components: {($c): "major_outage"},
				deliver_notifications: $notify}}' "$STATE/unresolved.json")
		if api PATCH "/pages/$PAGE_ID/incidents/$own" "$payload"; then
			put "said_incident_$1" ""
			log "$label: 起こしてあるインシデント（$own）に足した"
			return 0
		fi
		say_once "incident_$1" "$label: インシデント（$own）に足せない（$api_error）。次の回にやり直す"
		return 1
	fi
	payload=$(jq -n -c --arg c "$2" --arg n "$3" --arg name "$INCIDENT_NAME" --arg tpl "$INCIDENT_BODY" \
		--argjson notify "$INCIDENT_NOTIFY" '
		{incident: {
			name: ($name | gsub("\\{components\\}"; $n)),
			status: "investigating",
			body: ($tpl | gsub("\\{components\\}"; $n)),
			component_ids: [$c],
			components: {($c): "major_outage"},
			deliver_notifications: $notify,
			metadata: {sycs_voldemort: {source: "statuspage-report"}}}}')
	if api POST "/pages/$PAGE_ID/incidents" "$payload"; then
		put "said_incident_$1" ""
		log "$label: インシデントを起こした（$(jq -r '.id // "?"' "$STATE/api.body")・通知 $INCIDENT_NOTIFY）"
		return 0
	fi
	say_once "incident_$1" "$label: インシデントを起こせない（$api_error）。次の回にやり直す"
	return 1
}

# incident_up <名前> <部品の ID>: その部品を含む、自分が起こした未解決のインシデントのうち、部品が全部 operational に
# 戻ったものを resolved にする（この部品は、いま operational にしたので、読んだ状態が古くても戻ったものと見る）。
# 人が手で起こしたものは閉じない。
incident_up() {
	label=$(get "LABEL_$1")
	if ! unresolved; then
		say_once "incident_$1" "$label: 未解決のインシデントを読めない（$api_error）。次の回にやり直す"
		return 1
	fi
	ids=$(jq -r --arg c "$2" '.[]
		| select((.metadata.sycs_voldemort.source? // "") == "statuspage-report")
		| select(any(.components[]?; .id == $c))
		| select(all(.components[]?; .id == $c or .status == "operational"))
		| .id' "$STATE/unresolved.json")
	for id in $ids; do
		case $id in
		*[!a-z0-9]*) continue ;;
		esac
		payload=$(jq -c --arg id "$id" --arg tpl "$INCIDENT_RESOLVED_BODY" --argjson notify "$INCIDENT_NOTIFY" '
			(.[] | select(.id == $id)) as $i
			| ([$i.components[]?.name] | join("・")) as $names
			| {incident: {
				status: "resolved",
				body: ($tpl | gsub("\\{components\\}"; $names)),
				components: ([$i.components[]? | {key: .id, value: "operational"}] | from_entries),
				deliver_notifications: $notify}}' "$STATE/unresolved.json")
		if api PATCH "/pages/$PAGE_ID/incidents/$id" "$payload"; then
			log "$label: インシデント（$id）を resolved にした（通知 $INCIDENT_NOTIFY）"
		else
			say_once "incident_$1" "$label: インシデント（$id）を resolved にできない（$api_error）。次の回にやり直す"
			return 1
		fi
	done
	put "said_incident_$1" ""
	return 0
}

# follow_incident <名前> <major_outage|operational>: 部品の状態に合わせてインシデントを動かす。うまくいかなければ
# 覚えておき（pending）、次の回にやり直す。
follow_incident() {
	[ "$INCIDENTS" = true ] || return 0
	put "pending_$1" "$2"
	component=$(get "COMPONENT_$1")
	if [ "$2" = major_outage ]; then
		cname=$(get "cname_$1")
		incident_down "$1" "$component" "${cname:-$(get "LABEL_$1")}" || return 0
	else
		incident_up "$1" "$component" || return 0
	fi
	put "pending_$1" ""
}

# reflect <名前> <up|down|unknown>: 続けて見えた回数から状態を決めて、変わったときだけ Statuspage へ送る。
reflect() {
	name=$1
	label=$(get "LABEL_$name")
	ok=$(get "ok_$name")
	ng=$(get "ng_$name")
	case $2 in
	up)
		ok=$((${ok:-0} + 1))
		ng=0
		;;
	down)
		ng=$((${ng:-0} + 1))
		ok=0
		;;
	# 分からない回は、数えない（上の up_of のとおり、落ちたことにも、動いていることにもしない）。
	*) return 0 ;;
	esac
	put "ok_$name" "$ok"
	put "ng_$name" "$ng"

	if [ "$ok" -ge "$UP_AFTER" ]; then
		want=operational
	elif [ "$ng" -ge "$DOWN_AFTER" ]; then
		want=major_outage
	else
		return 0
	fi
	if [ "$want" = "$(get "sent_$name")" ]; then
		# 状態は送ってあるが、インシデントを動かせなかった（API の不調）。この回にやり直す。
		[ "$(get "pending_$name")" != "$want" ] || follow_incident "$name" "$want"
		return 0
	fi

	component=$(get "COMPONENT_$name")
	if [ "$SEND" != true ] || [ -z "$component" ]; then
		put "sent_$name" "$want"
		log "$label: $want と判断した（送らない）"
		return 0
	fi

	# 送る前に、いまの状態を読む。人が Statuspage で「メンテナンス中」にしているあいだは書き換えない
	# （予告した作業のあいだに赤くして、稼働率を落とさないため）。sent を覚えないので、外されたら次の回に送る。
	if ! api GET "/pages/$PAGE_ID/components/$component"; then
		say_once "api_$name" "$label: Statuspage のいまの状態を読めない（$api_error）。次の回にやり直す"
		return 0
	fi
	current=$(sed -n 's/.*"status"[[:space:]]*:[[:space:]]*"\([a-z_]*\)".*/\1/p' "$STATE/api.body" | head -n 1)
	# インシデントの文面に入れる、Statuspage に付けた部品の名前（読めなければ、ここでの呼び名）。
	if [ "$INCIDENTS" = true ]; then
		put "cname_$name" "$(jq -r '.name // empty' "$STATE/api.body" 2>/dev/null || true)"
	fi
	case $current in
	"")
		say_once "api_$name" "$label: Statuspage の応答に status が無い。次の回にやり直す"
		return 0
		;;
	under_maintenance)
		say_once "api_$name" "$label: Statuspage でメンテナンス中にしてあるので、$want を送らない"
		return 0
		;;
	"$want")
		put "sent_$name" "$want"
		put "said_api_$name" ""
		log "$label: Statuspage はもう $want（送らない）"
		# 状態はもう同じでも、インシデントは合わせる（落ちているあいだに作り直された Pod が、起こし忘れ・閉じ忘れを拾う）。
		follow_incident "$name" "$want"
		return 0
		;;
	esac
	if api PATCH "/pages/$PAGE_ID/components/$component" "{\"component\":{\"status\":\"$want\"}}"; then
		put "sent_$name" "$want"
		put "said_api_$name" ""
		log "$label: $current → $want を送った"
		follow_incident "$name" "$want"
	else
		say_once "api_$name" "$label: $want を送れない（$api_error）。次の回にやり直す"
	fi
}

# measure <名前> <ミリ秒>: グラフの点（応答時間・ping）を 1 つ送る。測れなかった回（ミリ秒が空）は送らない。
#
# **落ちている回に 0 や時間切れの秒数を送らないこと。** グラフの線が「速くなった」「10 秒かかった」と読める形に
# なる。点を置かなければ、グラフはそこで途切れて、測れなかったことがそのまま見える。
measure() {
	metric=$(get "METRIC_$1")
	if [ "$SEND" != true ] || [ -z "$metric" ] || [ -z "$2" ]; then
		return 0
	fi
	if api POST "/pages/$PAGE_ID/metrics/$metric/data" "{\"data\":{\"timestamp\":$now,\"value\":$2}}"; then
		if [ -n "$(get "said_metric_$1")" ]; then
			put "said_metric_$1" ""
			log "$(get "LABEL_$1"): グラフの点をまた送れるようになった"
		fi
	else
		say_once "metric_$1" "$(get "LABEL_$1"): グラフの点を送れない（$api_error）"
	fi
}

cycle() {
	now=$(date +%s)

	admin_seen=down
	admin_ms=""
	admin_note="down（届かない）"
	if result=$(probe "$ADMIN_URL"); then
		admin_note="down（HTTP ${result% *}）"
		if [ "${result% *}" = 200 ]; then
			admin_seen=up
			admin_ms=${result#* }
			admin_note=up
		fi
	fi

	web_seen=down
	web_ms=""
	web_note="down（届かない）"
	if result=$(probe "$WEB_URL" "$WEB_HOST"); then
		web_note="down（HTTP ${result% *}）"
		if [ "${result% *}" = 200 ]; then
			web_seen=up
			web_ms=${result#* }
			web_note=up
		fi
	fi

	# nginx（サイト）の応答時間は、2 つのうち遅いほう。**速いほうや平均にしないこと。** 片方だけ遅くなったのが、
	# もう片方に薄められて見えなくなる。片方が落ちている回は、動いているほうの数（両方落ちていれば、送らない）。
	nginx_ms=$admin_ms
	if [ -n "$web_ms" ] && { [ -z "$nginx_ms" ] || [ "$web_ms" -gt "$nginx_ms" ]; }; then
		nginx_ms=$web_ms
	fi

	if metrics=$(curl -fsS -m "$TIMEOUT" "$METRICS_URL" 2>"$STATE/metrics.err"); then
		put said_metrics ""
	else
		metrics=""
		say_once metrics "/metrics を読めない（$(head -c 200 "$STATE/metrics.err" | tr '\n' ' ')）。Bot と配信は、読めるまで送らない"
	fi
	bot_seen=$(up_of bot)
	cdn_seen=$(up_of cdn)

	# Discord への ping。**Bot が動いていると見えた回にだけ使う。** Bot が落ちても、最後に報告した数は /metrics に
	# 2 分残る。それを送ると、落ちているあいだも「速くつながっている」線が伸びる。
	gateway_ms=""
	if [ "$bot_seen" = up ]; then
		gateway_seconds=$(gauge_of bot_gateway_latency_seconds)
		if [ -n "$gateway_seconds" ]; then
			gateway_ms=$(awk -v seconds="$gateway_seconds" 'BEGIN { printf "%d", seconds * 1000 + 0.5 }')
		fi
	fi

	db_ms=""
	db_note="見ない"
	if [ -n "$PG_HOST" ]; then
		db_note=down
		if result=$(probe_db); then
			# shellcheck disable=SC2086
			set -- $result
			if [ $# -eq 4 ] && ! printf '%s' "$1$2$3$4" | grep -q '[^0-9]'; then
				db_note=up
				db_ms=$1
				if [ "$4" -gt 0 ] || [ $(($2 * 100)) -ge $(($3 * DB_BUSY_PERCENT)) ]; then
					db_busy=$((db_busy + 1))
				else
					db_busy=0
				fi
				# 言うのは、詰まり気味になったときと、解けたときの 1 回ずつ（数は毎回動くので、数が変わるたびには言わない）。
				if [ "$db_busy" -ge "$DB_BUSY_AFTER" ]; then
					db_note=busy
					if [ -z "$db_busy_said" ]; then
						db_busy_said=yes
						log "DB: 詰まり気味（つないでいる数 $2/$3・ロック待ち $4 件）"
					fi
				elif [ "$db_busy" -eq 0 ] && [ -n "$db_busy_said" ]; then
					db_busy_said=""
					log "DB: 詰まりが解けた（つないでいる数 $2/$3・ロック待ち $4 件）"
				fi
			else
				echo "答えが読めない: $result" >"$STATE/db.err"
			fi
		fi
		if [ "$db_note" = down ]; then
			db_busy=0
			say_once db "DB: つながらない（$(head -c 200 "$STATE/db.err" | tr '\n' ' ')）"
		else
			put said_db ""
		fi
	fi

	summary="Bot=$bot_seen 管理画面=$admin_note Web=$web_note 配信=$cdn_seen DB=$db_note"
	if [ "$summary" != "$last_summary" ]; then
		last_summary=$summary
		log "見えた状態: $summary（応答: 管理画面 ${admin_ms:--}ms・Web ${web_ms:--}ms・DB ${db_ms:--}ms・Discord への ping ${gateway_ms:--}ms）"
	fi

	reflect bot "$bot_seen"
	reflect admin "$admin_seen"
	reflect web "$web_seen"
	reflect cdn "$cdn_seen"
	measure admin "$admin_ms"
	measure web "$web_ms"
	measure nginx "$nginx_ms"
	measure gateway "$gateway_ms"
	measure db "$db_ms"
}

mkdir -p "$STATE"
chmod 700 "$STATE"

# 送らない理由は、1 つに決めて起動のときに 1 回だけ言う。**送らない構成でも、測るのはやめない。**
# CI（docker/stack-smoke.sh）が、鍵を空にしたまま全部を一緒に起こして、ここから管理画面・Web・/metrics に
# 届くこと（名前・口・Host・/metrics の許可範囲）を、このログで確かめている。
SEND=true
if [ -z "$API_KEY" ]; then
	SEND=false
	log "STATUSPAGE_API_KEY が空なので、測るだけで Statuspage へは送らない"
elif [ -z "$PAGE_ID" ]; then
	SEND=false
	log "STATUSPAGE_PAGE_ID が空なので、測るだけで Statuspage へは送らない"
else
	(
		umask 077
		printf 'Authorization: OAuth %s\n' "$API_KEY" >"$STATE/auth"
	)
	# ID が空のものは、名前を 1 行にまとめて出す（部品ごとに 1 行ずつだと、起動のたびに並ぶ）。
	missing=""
	for name in bot admin web cdn; do
		[ -n "$(get "COMPONENT_$name")" ] || missing="$missing $(get "LABEL_$name")"
	done
	[ -z "$missing" ] || log "コンポーネントの ID が空なので、状態は送らない:$missing"
	missing=""
	for name in admin web nginx gateway db; do
		[ -n "$(get "METRIC_$name")" ] || missing="$missing $(get "LABEL_$name")"
	done
	[ -z "$missing" ] || log "メトリクスの ID が空なので、グラフの点は送らない:$missing"
	log "$INTERVAL 秒おきに確かめて、$API_BASE のページ $PAGE_ID へ送る"
	if [ "$INCIDENTS" = true ]; then
		log "部品を major_outage にしたらインシデントを起こし、戻ったら resolved にする（購読者への通知: $INCIDENT_NOTIFY）"
	fi
fi

# docker stop（SIGTERM）で、待ちの途中でもすぐ終わる。sh は PID 1 だと、trap を書かない信号を受け取らないので、
# 書かなければ 10 秒待たされてから SIGKILL で落とされる（再デプロイのたびに 10 秒遅くなる）。
trap 'exit 0' TERM INT

last_summary=""
db_busy=0
db_busy_said=""
while :; do
	cycle
	sleep "$INTERVAL" &
	wait $! || true
done
