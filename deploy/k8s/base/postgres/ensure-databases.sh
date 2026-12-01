#!/bin/sh
# 本体（metal_prices。postgres のイメージが作る）のほかの DB を、無ければ作る（何度流しても同じ）。
# docker-compose.yml の postgres-user-state-init と同じ中身を、k8s では Postgres を使う Pod の initContainer で流す
# （compose の depends_on の代わり。アプリは、これが終わってから起きる）。
#
#   user_state_audit  設定・利用者の状態・管理画面から Bot への依頼（名前は USER_STATE_POSTGRES_DB）
#   sycs_runtime      プロセスをまたいで受け渡す状態（名前は RUNTIME_POSTGRES_DB）
#
# compose と違うのは 2 つだけ:
#   - Postgres が答えるまで待つ（compose は service_healthy で待っていた）。5 秒おきに 60 回（5 分）で諦めて落ちる
#     （initContainer が落ちると、kubelet が間を空けてやり直す）
#   - いくつもの Pod が同時に流すので、CREATE DATABASE が「もうある」で落ちたら、読み直して、あれば成功とみなす
set -eu

USER_STATE_DB="${USER_STATE_POSTGRES_DB:-user_state_audit}"
RUNTIME_DB="${RUNTIME_POSTGRES_DB:-sycs_runtime}"
PG_HOST="${POSTGRES_HOST:-postgres}"
PG_PORT="${POSTGRES_PORT:-5432}"
PG_USER="${POSTGRES_USER:-metal_user}"

for DB_NAME in "$USER_STATE_DB" "$RUNTIME_DB"; do
	case "$DB_NAME" in
		'' | *[!A-Za-z0-9_]*)
			echo "Invalid database name (USER_STATE_POSTGRES_DB / RUNTIME_POSTGRES_DB): $DB_NAME" >&2
			exit 1
			;;
	esac
done

PGPASSWORD="$(cat "${POSTGRES_PASSWORD_FILE:-/shared/postgres_password}")"
export PGPASSWORD

tries=0
until pg_isready -q -h "$PG_HOST" -p "$PG_PORT" -U "$PG_USER" -d postgres; do
	tries=$((tries + 1))
	if [ "$tries" -ge 60 ]; then
		echo "PostgreSQL ($PG_HOST:$PG_PORT) did not answer for 5 minutes." >&2
		exit 1
	fi
	echo "Waiting for PostgreSQL ($PG_HOST:$PG_PORT)..."
	sleep 5
done

exists() {
	[ "$(psql -h "$PG_HOST" -p "$PG_PORT" -U "$PG_USER" -d postgres -tAc "SELECT 1 FROM pg_database WHERE datname='$1'")" = "1" ]
}

for DB_NAME in "$USER_STATE_DB" "$RUNTIME_DB"; do
	if exists "$DB_NAME"; then
		echo "Database already exists: $DB_NAME"
	elif psql -h "$PG_HOST" -p "$PG_PORT" -U "$PG_USER" -d postgres -c "CREATE DATABASE \"$DB_NAME\""; then
		echo "Created database: $DB_NAME"
	elif exists "$DB_NAME"; then
		echo "Database was created by another pod at the same time: $DB_NAME"
	else
		echo "Could not create database: $DB_NAME" >&2
		exit 1
	fi
done
