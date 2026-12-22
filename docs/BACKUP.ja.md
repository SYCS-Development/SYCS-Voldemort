# バックアップと復元

[← README.ja.md に戻る](../README.ja.md)

`docker-compose.yml` の `postgres-backup` が毎日 4 時（JST）に取ります。中身は
[`docker/postgres-backup.sh`](../docker/postgres-backup.sh) で、なぜその作りに
したかはスクリプトのコメントに書いてあります。

**戻したことがない手順は、戻せる手順ではありません。** 3.3（まっさらなホストへ全部戻す）は、CI が本番と同じ
`docker-compose.yml` で毎回通しています（`docker/stack-smoke.sh` の 8.・9.。印を入れてバックアップを取り、環境を
ボリュームごと消し、ここに書いてあるとおりに戻して、相場・設定・通知の鍵が元どおりかを見る）。それでも、
**本番のバックアップで** 4. の復元リハーサルを一度通してから、この文書を信用してください。

---

## 1. 何が入っていて、何が入っていないか

1 回の実行で 5 ファイルできます。

| ファイル | 中身 | 無いと何が困るか |
|---|---|---|
| `metal_prices-<日時>.dump` | 本体 DB（金属価格・予測とその材料・Push 購読・**Push の VAPID の鍵**〔`web_vapid_key`〕） | 価格履歴と予測を作り直せない。購読者一覧が消える |
| `user_state_audit-<日時>.dump` | **サーバーごとの設定**（`bot_settings_guild`）・利用者の状態と履歴・管理画面から Bot への依頼・管理画面のセッションの秘密鍵（`admin_session_secret`） | **サーバーごとの設定が全部消える。** 参加履歴・ロール変遷の記録が消える |
| `sycs_runtime-<日時>.dump` | プロセスをまたいで受け渡す状態（[DESIGN.ja.md](DESIGN.ja.md) の 2.2。管理画面の心拍・インシデント・バックアップの結果〔`backup_run`〕など）。**大きくて消えてよい表（`djaudio_chunk`・`djaudio_entry`・`app_log*`）は、表の形だけで中身は入っていない**（下の「入っていないもの」） | 受け渡し中のものが消える（移したものごとに、文書に足す）。管理画面のインシデントの履歴（SLA の元）とバックアップの結果の履歴が消える（戻さなくても、管理画面は空の表から書き始める。置き場のファイルが残っていても、取り込みの印〔`runtime_import`〕が残っていれば取り込み直さない）。DB がまだ無い（初期化のコンテナが古い版のまま）ときは、このファイルだけ作らず、警告を出して結果は `ok` のまま |
| `globals-<日時>.sql` | ロール（利用者と権限） | ロールを足しているとき、空のクラスタへ戻すと所有者を復元できない（足していなければ要らない。3.3） |
| `files-<日時>.tar.gz` | VAPID の鍵と、置き場（`/app/data`）のファイル（管理画面のセッションの秘密鍵・インシデントの記録など） | **Push は購読者全員に取り直してもらう以外に戻す道が無い。** 管理画面は全員がログインし直しになり、インシデントの履歴が消える |

4 番目が要る理由は、VAPID の鍵と管理画面の秘密鍵が、もとは Postgres ではなくファイル（`shared_secrets` ボリュームと
`app_data`）に置かれていたからです。eac15a2 の次の版から、Web と管理画面は鍵を DB の表（上の 2 つの `.dump`）に置き、
表が空ならファイルの鍵を取り込みます（表があれば表が正）。それでもファイルは取り続けます: 古い版へ戻したときは、古い版が
ファイルを読むからです。eac15a2 より前に取った `.dump` には鍵の表が入っていないので、そこから戻すときはファイルが要ります。

サーバーごとの設定は、2026-11-25 から `user_state_audit` の `bot_settings_guild` 表に入っています
（それより前は `settings.json`）。`files-<日時>.tar.gz` の中に `data/settings.json` があっても、
それは移す前の名残で、**移したあとの変更は入っていません**（いまの Bot と管理画面は、この
ファイルを読みません）。設定を戻すときは、DB のダンプから戻してください。

**入っていないもの**（意図的に外しています）

| 外したもの | 理由 |
|---|---|
| `logs/` | 保持 10 年で巨大。消えても運用は続けられる |
| `djaudio_cache/` | 再取得できる |
| `sycs_runtime` の `djaudio_chunk`・`djaudio_entry` の中身 | DJAudio の音声（数日で消える。再取得できる。いまの DJAudio の置き場はこの表）。`djaudio_cache/` を外すのと同じ。表の形は入るので、戻すと空の表になる（戻す前に出ていたリンクは 410 になり、そのリンクを載せた Discord のメッセージは Bot が見つけられないので消えずに残る。手で消すか、そのままにする） |
| `sycs_runtime` の `app_log*` の中身 | ログ（日ごとに分けた表）。`logs/` を外すのと同じ。表の形は入る |
| `postgres_password` | 空のクラスタへ戻すときは新しいものを振るので要らない。持ち出す tar に秘密を増やすだけになる |

> **`files-*.tar.gz` には VAPID の秘密鍵と、管理画面のセッションの秘密鍵が入ります。** `globals-*.sql` には、
> DB のパスワードのハッシュ（SCRAM）が入ります。ホストの外へ持ち出すときは、それを踏まえた置き場所に
> してください。

---

## 2. 今の状態を見る

```bash
# 一覧（新しい順）
docker compose exec postgres-backup ls -lht /backups

# 最後の実行がどうだったか
docker compose exec postgres-backup cat /backups/status.json
```

`status.json` の `result` が `error` なら `error` に失敗したものの名前が入って
います。`finished_at_epoch` は Netdata が `sycs_backup_age_seconds` として読み、
「48 時間バックアップが取れていない」で鳴らせるようにするために置いてあります
（[docs/MONITORING.ja.md](MONITORING.ja.md)）。

同じ結果は、受け渡しの DB（`sycs_runtime`）の表 `backup_run` にも 1 行ずつ入ります（`status` 列が `status.json` と
同じ文字。管理画面はこちらを読みます。MONITORING.ja.md の 3. の「バックアップの状態の読み先」）。表に書けなくても
（DB がまだ無い・届かない）、バックアップは失敗扱いにせず、ログに
`結果を受け渡しの DB（sycs_runtime）の表 backup_run に書けなかった` を出すだけです。

```bash
# これまでの結果（新しい順）
docker compose exec postgres psql -U metal_user -d sycs_runtime \
  -c 'SELECT seq, result, finished_at_epoch, recorded_at FROM backup_run ORDER BY seq DESC LIMIT 10'
```

表には、管理画面が最初の巡回で `status.json` から取り込んだ 1 行（`seq` が -1）が先頭に入ります。

失敗した回でも、**成功したファイルはそのまま残ります。** 3 つ取れて 1 つ落ちた
なら、その 3 つは使えます。`status.json` の `files` に入っているものが、その回に
検証まで通ったものです。

---

## 3. 戻す

### 3.1 データベースを 1 つ丸ごと戻す

書き込む側を止めてから戻します。止めずに戻すと、復元中の中途半端な状態を
Bot と Web が読みます。

```bash
# 1. 書き込む側だけ止める（postgres と postgres-backup は動かしたまま）
docker compose stop sycs-voldemort sycs-voldemort-admin sycs-voldemort-web

# 2. 戻す（ファイル名は 2. の一覧から選ぶ）
docker compose exec postgres-backup sh -c '
  export PGPASSWORD="$(cat /shared/postgres_password)"
  pg_restore -h postgres -U metal_user -d metal_prices \
    --clean --if-exists --no-owner --single-transaction \
    /backups/metal_prices-20260904-040000.dump'

# 3. 起こす
docker compose start sycs-voldemort sycs-voldemort-admin sycs-voldemort-web
```

各オプションの意味です。

| オプション | なぜ付けるか |
|---|---|
| `--clean --if-exists` | 既存のテーブルを落としてから入れ直す。付けないと既存の行が残ったまま重なる |
| `--single-transaction` | 途中で失敗したときに何も適用されない状態で終わる。**これが無いと「半分戻った DB」ができ、元の状態にも復元後の状態にもならない** |
| `--no-owner` | ダンプ時の所有者を無視して、今の接続ユーザーのものにする。所有者ごと完全に戻したいときだけ外す |

`--single-transaction` と `-j`（並列復元）は同時に使えません。速さより「失敗して
も壊れない」を取っています。

### 3.2 VAPID の鍵と、置き場のファイルを戻す

使い捨てのコンテナで、バックアップのボリュームから取り出して、鍵のボリュームへ直に入れます。
アプリのコンテナが止まっていても・まだ作られていなくても（3.3 のまっさらなホスト）同じ手順で、
秘密鍵をホストのディレクトリに出しません。ボリュームの名前の頭（`sycs-voldemort_`）は compose の
プロジェクトの名前です（`docker volume ls | grep shared_secrets` で確かめる）。

```bash
# 中身を確認してから
docker compose exec postgres-backup tar tzf /backups/files-20260904-040000.tar.gz

# 読む側を止める（まだ起こしていなければ、この行は要らない）
docker compose stop sycs-voldemort-web sycs-voldemort-admin

docker run --rm \
  -v sycs-voldemort_postgres_backups:/backups:ro \
  -v sycs-voldemort_shared_secrets:/shared \
  -v sycs-voldemort_app_data:/app/data \
  alpine:3.21 sh -c '
    set -eu
    mkdir -p /tmp/restore /shared/vapid
    tar xzf /backups/files-20260904-040000.tar.gz -C /tmp/restore
    # VAPID の鍵（いまの版は、DB を戻せば表 web_vapid_key から読む。表の無い古いダンプから戻したときと、古い版へ
    # 戻したときは、このファイルを読む。どちらも無いと Web が新しい鍵を作り、登録済みの端末に通知が届かなくなる）
    cp -p /tmp/restore/secrets/private_key.pem /tmp/restore/secrets/public_key.txt /shared/vapid/
    # 管理画面のセッションの秘密鍵（同じく、いまの版は表 admin_session_secret から読む。どちらも無ければ新しい鍵が
    # 作られ、全員がログインし直すだけ）
    cp -p /tmp/restore/data/.admin_session_secret /app/data/'

docker compose start sycs-voldemort-web sycs-voldemort-admin
```

インシデントの履歴は、いまの版は `sycs_runtime` のダンプ（表 `admin_incident`）に入っています（3.1 で戻す）。
古い版へ戻して使うときだけ、同じコンテナの中で
`cp -rp /tmp/restore/data/admin_monitor /app/data/` を足します。`data/settings.json` は戻しません
（1. のとおり、いまは読まれません）。

### 3.3 まっさらなホストへ全部戻す

持ち出した tar（5. の手順で作ったもの）が手元にある前提です。**CI が、この手順を書いてあるとおりに
毎回通しています**（冒頭）。

```bash
# 1. リポジトリと環境変数を用意し、DB とバックアップ用コンテナだけ先に起こす。
#    **起動のときのバックアップは止める**（BACKUP_RUN_ON_START=never）。止めないと、起こした直後に
#    空の DB のバックアップが取られ、それが「いちばん新しい」ものになって、下の手順が空のダンプを戻す。
#    この時点で postgres は空、user_state_audit と sycs_runtime は init コンテナが作る。パスワードは新しく振られる。
BACKUP_RUN_ON_START=never docker compose up -d postgres postgres-backup

# 2. 持ち出した tar を postgres_backups ボリュームへ戻す
docker run --rm \
  -v sycs-voldemort_postgres_backups:/backups \
  -v "$PWD:/in:ro" \
  alpine:3.21 \
  tar xzf /in/sycs-backups-20260904.tar.gz -C /backups

# 3. ロールを入れる（**ロールを足していなければ、この手順は飛ばす**。アプリが使う metal_user は、
#    新しいクラスタにもうある）。metal_user の行は落として流す。そのまま流すと、metal_user の
#    パスワードが古いホストのものに書き換わり、新しいパスワードのファイルでは入れなくなる。
#    ほかのロールについては "already exists" が出ても、その行が飛ばされるだけで問題ない。
docker compose exec postgres-backup sh -c '
  export PGPASSWORD="$(cat /shared/postgres_password)"
  grep -v "^ALTER ROLE metal_user " "$(ls -t /backups/globals-*.sql | head -n 1)" \
    | psql -h postgres -U metal_user -d postgres'

# 4. 中身を戻す。metal_prices と user_state_audit と sycs_runtime は image と init コンテナが
#    作っているので createdb は要らない（3.1 と同じコマンド）。sycs_runtime のダンプは、それを取るように
#    なる前のバックアップには無い（その DB は空のまま始まるだけ）。
docker compose exec postgres-backup sh -c '
  set -eu
  export PGPASSWORD="$(cat /shared/postgres_password)"
  for db in metal_prices user_state_audit sycs_runtime; do
    f="$(ls -t /backups/$db-*.dump | head -n 1)"
    [ -n "$f" ] || { echo "ダンプが無いので飛ばす: $db"; continue; }
    echo "戻す: $f"
    pg_restore -h postgres -U metal_user -d "$db" \
      --clean --if-exists --no-owner --single-transaction "$f"
  done'

# 5. VAPID の鍵と、管理画面の秘密鍵を戻す（3.2 の docker run。ファイル名は
#    `ls -t /backups/files-*.tar.gz | head -n 1` で選ぶ）。**ここを飛ばすと、DB は戻ったのに、
#    Web が新しい鍵を作って、登録済みの端末に通知が届かなくなる。** 残りを起こす前にやること。

# 6. 残りを起こす（次の起動からは、バックアップも既定の if-stale で動く）
docker compose up -d
```

戻ったかは、公開サイトに相場が出ること・管理画面の設定が元どおりなこと・`/api/push/public-key` の
値が前と同じことで確かめます（[UPGRADE.ja.md](UPGRADE.ja.md) の 3.）。`web.log` に
`DB の表の版は 0005 です` が出ていれば、Web は戻した表をそのまま使っています（`空の DB だったので、
表を作って…` が出ていたら、4. が済む前に Web を起こしています。Web を止めて 4. からやり直す）。

---

## 4. 復元リハーサル（**これを一度やること**）

本番を触らずに「戻せる」ことを確かめます。使い捨ての DB へ復元して、行数を
突き合わせます。

```bash
docker compose exec postgres-backup sh -c '
  set -eu
  export PGPASSWORD="$(cat /shared/postgres_password)"
  LATEST="$(ls -t /backups/metal_prices-*.dump | head -n 1)"
  echo "検証するファイル: $LATEST"

  dropdb -h postgres -U metal_user --if-exists restore_test
  createdb -h postgres -U metal_user restore_test
  pg_restore -h postgres -U metal_user -d restore_test --no-owner "$LATEST"

  echo "--- 本番 ---"
  psql -h postgres -U metal_user -d metal_prices -c "
    SELECT relname, n_live_tup FROM pg_stat_user_tables ORDER BY relname;"
  echo "--- 復元したもの ---"
  psql -h postgres -U metal_user -d restore_test -c "
    SELECT relname, n_live_tup FROM pg_stat_user_tables ORDER BY relname;"

  dropdb -h postgres -U metal_user restore_test'
```

テーブルの並びと行数が概ね一致すれば復元できています（バックアップを取った時刻
以降に増えた行のぶんはずれます）。

`pg_stat_user_tables.n_live_tup` は統計情報なので概数です。厳密に数えたいときは
`ANALYZE` してから、あるいは主要なテーブルを `SELECT count(*)` で突き合わせて
ください。

---

## 5. ホストの外へ持ち出す

**同じディスクにしか無いバックアップは、ディスクが死んだ日に一緒に死にます。**
`postgres_backups` ボリュームはホスト内にあるので、これだけでは足りません。

```bash
# ボリューム名を確認する（compose のプロジェクト名が前に付く）
docker volume ls | grep postgres_backups

# tar にして手元へ出す
docker run --rm \
  -v sycs-voldemort_postgres_backups:/backups:ro \
  -v "$PWD:/out" \
  alpine:3.21 \
  tar czf "/out/sycs-backups-$(date +%Y%m%d).tar.gz" -C /backups .
```

これを Tailscale 越しの別ホストか、外部のストレージへ置いてください。持ち出す
tar には VAPID の秘密鍵などが入っています（1. 参照）。

---

## 6. 設定

`.env` で変えられます。既定のままで運用できます。

| 変数 | 既定 | 意味 |
|---|---|---|
| `BACKUP_HOUR_JST` | `4` | 毎日この時刻（JST）に取る |
| `BACKUP_RETENTION_DAYS` | `14` | これより古い世代を消す。**消すのは、その回のバックアップが成功したときだけ**（失敗が続く間に最後の正常なバックアップまで削らないため） |
| `BACKUP_RUN_ON_START` | `if-stale` | `always` は起動ごとに取る。`never` は取らない。`if-stale` は最新が `BACKUP_STALE_HOURS` より古いときだけ取る |
| `BACKUP_STALE_HOURS` | `20` | `if-stale` の判定に使う |
| `BACKUP_FILES` | `true` | VAPID の鍵と、置き場（`/app/data`）のファイルも取るか |
