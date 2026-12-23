# 本番の上げ方

[← README.ja.md に戻る](../README.ja.md)

本番は **eac15a2**（2026-12-01 時点）で動いています。Bot・管理画面・Web・配信（`/dlaudio`）の全部が Rust で、その前に
nginx が立っています。本番のサーバーでは何も作りません（CI が作って GHCR に置いたイメージを取ってくるだけ）。

この文書は、eac15a2 から今の `main` へ上げるときに何が変わり、上げたあと何を確かめ、どう戻すかをまとめたものです。
上げるたびに、次に上げる人のために「今どの版で動いているか」を書き換え、済んだ版の表は [Wiki][wiki-upgrade] へ移してください。

**上げたあとの確認を飛ばさないこと。** 下の 3. は、テストでは確かめられないものだけを集めてあります。

---

## 1. eac15a2 から何が変わるか

`main` に本番へ影響する変更を入れたら、ここに行を足します（eac15a2 までに変わったことは [Wiki の付録 D][wiki-upgrade]、管理画面・Web・配信を
Rust に切り替えたときの表は付録 C）。

| 変わること | 本番への影響 | 手を動かすこと |
|---|---|---|
| **管理画面のセッションの秘密鍵の置き場が、`data/.admin_session_secret` のファイルから `user_state_audit` の `admin_session_secret` 表になった**（複数のノードに並べても同じ鍵にするため。DESIGN.ja.md の 2.4） | 上げたあとの最初の起動で、表が空なのでファイルの鍵を表へ取り込む（`admin.log` に `セッションシークレットをファイルから表（admin_session_secret）へ取り込みました`）。**鍵は変わらないので、ログインは切れない。** ファイルは消さず・書き換えない（古い版へ戻すと、ファイルを読む）。表は最初に使うときに作る（マイグレーションは要らない）。`ADMIN_FLASK_SECRET_KEY` を渡しているなら、今までどおりそれを使い、表には触らない | なし（3. の「ログインが続いている」を確かめる） |
| **Web Push の VAPID の鍵の置き場が、`/shared/vapid` のファイルから `metal_prices` の `web_vapid_key` 表になった**（同上） | 上げたあとの最初の起動で、表が空なのでファイルの鍵（配る公開鍵は `public_key.txt` の中身のまま）を表へ取り込む（`web.log` に `VAPID の鍵をファイルから表（web_vapid_key）へ取り込みました`）。**公開鍵は変わらないので、登録済みの端末に届き続ける。** ファイルは消さず・書き換えない。表は Alembic の外の表で、`0005` の DB に Web が足す（版の確かめは Alembic の表しか数えないので、定期の仕事は今までどおり動く） | なし（3. の「通知」で、公開鍵が上げる前と同じかを確かめる） |
| nginx の DNS・働き手の数・死活の確かめ口を、環境変数（`SYCS_RESOLVER=auto`・`SYCS_WORKER_PROCESSES`・`SYCS_HEALTH_PORT`）で変えられるようにした（k8s へ向けて。SETUP.ja.md の 5.5）。nginx の中に、死活の確かめ口（8081 の `/_nginx_health`。204 を返すだけ）が増えた。配信（`/dlaudio/`）は、配信が 60 秒答えなければ切るようにした（ほかの上流は 300 秒のまま） | **振る舞いは変わらない。** compose は新しい変数を渡さず、既定がいままでの値（DNS は 127.0.0.11・働き手は auto）。8081 はホストに出さない（トンネルが届くのは 5001・8001 のまま）。配信は確かめてすぐ答え、ファイルは今までどおり nginx が置き場から送る（`X-Accel-Redirect`）ので、60 秒は送っている間には効かない。違いが出るのは、配信が 60〜300 秒黙ったときだけ（300 秒待たずに 504 の案内のページ） | なし |
| **3 つ目のデータベース `sycs_runtime`（プロセスをまたいで受け渡す状態の置き場。DESIGN.ja.md の 2.2）を足した。** 初期化のコンテナ（`postgres-user-state-init`）が、`user_state_audit` に加えて、無ければ作る（名前は `RUNTIME_POSTGRES_DB`、既定 `sycs_runtime`）。バックアップは 3 本目のダンプ（`sycs_runtime-<日時>.dump`）を取る（大きくて消えてよい表〔DJAudio の音声・ログ〕は、表の形だけ取って中身を外す）。Web の定期の仕事の担当の決め方（advisory lock）を `sycs_core::leader` へ外へ出した（鍵・ログの文・間隔は同じ） | 再デプロイで init が流れ、`sycs_runtime` を 1 つ作る（`docker logs sycs-voldemort-postgres-user-state-init` に `Created database: sycs_runtime`。2 回目からは `Database already exists: sycs_runtime`）。**まだ表は無く、どのアプリも使っていない**ので、振る舞いは変わらない。次のバックアップからファイルが 1 日 1 つ増える（空の DB なので小さい）。init が古い版のまま DB が無くても、バックアップは飛ばして警告を出すだけで、結果は ok のまま | なし（`docker exec sycs-voldemort-postgres-backup ls /backups` に、次のバックアップから `sycs_runtime-…dump` が並ぶ） |
| **管理画面の監視の控え（心拍・インシデント）とバックアップの結果の置き場が、`data/admin_monitor/` と `/backups/status.json` のファイルから `sycs_runtime` の表（`monitor_heartbeat`・`admin_incident`・`backup_run`）になった。監視の巡回（心拍・止まっていた長さ・しきい値の警告）は、担当の 1 台（`sycs_runtime` の advisory lock。鍵 721045601）だけが回す**（管理画面を何台並べても同じ答え・二重に記録しない。DESIGN.ja.md の 2.2・6.6、MONITORING.ja.md の 3.） | 上げたあとの最初の巡回で、管理画面がファイルの中身を 1 回だけ表へ取り込む（`admin.log` に `監視の控えのファイルを受け渡しの DB へ取り込みました: admin_incidents（… 行）`・`admin_heartbeat（取り込んだ）`・`backup_status（取り込んだ）`。済んだことは表 `runtime_import` に残る）。インシデントは最後の 2000 行を順のまま（同じ id は 1 回）、心拍は前の心拍のまま取り込むので、**SLA・インシデントの一覧・止まっていた長さの記録は上げる前と同じ答え**（入れ替えの間の空白が 120 秒を超えれば、いままでどおり停止を 1 件書く）。ファイルは消さず、書き続ける（古い版へ戻すと、ファイルを読む）。バックアップは次の回から、結果を `status.json` に加えて表 `backup_run` にも 1 行足す（DB に届かなくても失敗扱いにしない）。`/metrics` の `sycs_backup_status` は、表に行があれば**最後の成功が `BACKUP_ALERT_STALE_HOURS`（既定 26）時間より古いと 0** になる（いままでは、バックアップのコンテナが止まっても 1 のままだった）。compose の管理画面に `RUNTIME_POSTGRES_DB` を足した。**`sycs_runtime` に届かない間は、どの台も巡回しない**（`admin.log` に `監視の巡回の担当のロックを取りに行けなかった`。要求には答え、インシデントはファイルに書く） | なし（3. のあとで `docker exec sycs-voldemort-postgres psql -U metal_user -d sycs_runtime -c 'SELECT name, detail FROM runtime_import'` に 3 行。次のバックアップのあと `SELECT result, recorded_at FROM backup_run ORDER BY seq` の最後が `ok`） |
| 管理画面と Web は、起動のときに Postgres に届かないと、数回（13 秒ほど）やり直してから起動する。届かないままなら、**新しい鍵は作らない**: ファイルの鍵があればそれで動き、無ければ管理画面はその場限りの鍵（再起動でログインが切れる）・Web は通知を無効のまま起動する（ほかの API は答える） | compose では Postgres が起きてから両方を起こすので、ふだんは起きない。本番にはファイルの鍵があるので、届かなくても今までと同じ鍵で動く | なし |
| **Bot を何台動かしても、Discord のゲートウェイにつなぐのは 1 つ（担当）になった**（k3s で複数のノードに置くため。DESIGN.ja.md の 4.5）。設定を読めたら `sycs_runtime` の advisory lock（鍵 `721045701`）を取り、取れるまで・`sycs_runtime` に届かない間はつながずに待つ。前の担当の記録は `sycs_runtime` の `bot_leader` 表（Bot が無ければ作る）。担当は 10 秒ごとに確かめ、**35 秒（`BOT_LEADER_GRACE_SECONDS` − 10）確かめられなければ Discord から抜けて止まる**（終了コード 3。restart で起き直す）。compose の Bot に `BOT_LEADER_ELECTION`・`BOT_LEADER_GRACE_SECONDS`・`RUNTIME_POSTGRES_DB` を足した | 上げたあとの最初の起動は、表に記録が無いので**待たずにつなぐ**（`bot.log` に `前の担当の記録がありません（初めて担当を決める）。待たずに Discord へつなぎます` と `Bot の担当になりました`）。次からの上げ直しは、古い Bot が止める合図で「下りた」と書いて抜けるので待たない（`前の担当（…）は自分から下りていました`）。落ちて同じコンテナで起き直したときも待たない（同じホスト名）。**待つのは、古い Bot が「下りた」と書けずに殺された（`docker stop` の 10 秒を過ぎた）ときだけ**（`45 秒待ってから Discord へつなぎます`。そのぶん Bot が止まる）。**Postgres が 35 秒より長く止まると、Bot も止まる**（`bot.log` に `… 秒のあいだ確かめられませんでした` と `終了コード 3`。Postgres が戻れば、起き直して待たずにつなぐ）。`sycs_runtime` が無い（init が古い）と、Bot はつながずに待ち続ける | `docker logs sycs-voldemort-postgres-user-state-init` に `sycs_runtime` があること（無ければ init を流し直す）。上げたあと `bot.log` に `Bot の担当になりました` が出て、Bot がオンラインになること。`docker exec sycs-voldemort-postgres psql -U metal_user -d sycs_runtime -c 'SELECT * FROM bot_leader'` に 1 行（`holder` が Bot のコンテナの ID、`released` が f） |
| **各アプリ（Bot・管理画面・Web・配信）のログを、ファイルに加えて `sycs_runtime` の表 `app_log` にも送るようになった。開発者パネルの「ログ」は、表に行があれば表から読む**（同じアプリを別のノードに置くと、ほかのノードのファイルは読めないため。DESIGN.ja.md の 2.2）。表は UTC の日ごとに区分けし（`app_log_pYYYYMMDD`。境目に当たらない行は `app_log_default`）、今日と明日の区分けを作るのと、期限（`LOG_DB_RETENTION_DAYS`。既定 30 日）を過ぎた日を区分けごと落とすのは、管理画面の担当 1 台（`sycs_runtime` の advisory lock。鍵 721045801）が 1 日 1 回。配信（cdn）のログは、まだファイルだけ | ログを出す側は列（1 万行）に入れるだけで待たないので、**DB が遅い・落ちていてもアプリは止まらない**。列があふれた分と、3 回試して届かなかった分は捨て、`<名前>.log` に `ログを DB の表 app_log へ送れずに捨てました` が 1 分に 1 回まで出る（ファイルには全部書いてある）。表は最初に書くアプリが作る（管理画面が起きる前に書かれた行は `app_log_default` に入り、管理画面が今日の区分けを作るときに移す）。開発者パネルの答えの形は同じ（表から読んだときは `path` が `app_log:<source>`。台ごとにはまだ絞れず、全部の台の行が時刻の順に並ぶ）。表に行が無い・3 秒で読めないときは、いままでどおりファイルを読む。**DB の大きさの見積もり**: 1 行およそ 0.5 KB（JSON の 1 行＋列＋索引 2 つ）。1 日 N 行なら、残る 31 日ぶんで N × 15 KB ほど（1 日 1 万行で 150 MB、5 万行で 750 MB ほど）。バックアップには入らない（`app_log*` は中身を外す）。compose の Web に `RUNTIME_POSTGRES_DB`、管理画面に `LOG_DB_RETENTION_DAYS` を足した | 上げる前に、本番の 1 日の行数を見て、上の見積もりに当てはめる: ログの置き場が見えるところで `wc -l /app/data/logs/*.jsonl`（今日の 0 時からの行数）と `zcat /app/data/logs/bot.jsonl.<昨日の日付>.gz \| wc -l`（1 日ぶん。admin・web も同じ）。多すぎるなら `LOG_DB_RETENTION_DAYS` を縮めてから上げる |
| **DJAudio のファイルの置き場が、`data/djaudio_cache/` のファイルから `sycs_runtime` の表（`djaudio_entry`・`djaudio_chunk`。札と 1MiB の塊）になった。配信（cdn）は表から流す**（Range・304・ETag。nginx は溜めずに渡す）。**期限切れを消すのは Bot（Discord につないだ担当）だけになった**（配信は 410 を返すだけ。期限切れのリンクを先に開かれると、リンクを載せた Discord のメッセージが残っていた不具合も直る）。上限を 2 つ足した: 1 ファイル `DJAUDIO_MAX_FILE_BYTES`（既定 200MiB。超えたら「大きすぎる」と返して入れない）・置き場の合計 `DJAUDIO_CACHE_MAX_TOTAL_BYTES`（既定 5GiB。超えたら期限の近いものから、リンクを載せたメッセージごと消す。60 秒ごとの掃除で）。開発者パネルの DJAudio は、表と古い置き場の両方を並べ、1 件削除は両方から消し、「期限切れを掃除」は古い置き場をその場で消して、表の期限切れは Bot に依頼（`djaudio_cache`）する。compose の配信に `POSTGRES_*`・`RUNTIME_POSTGRES_DB`・`shared_secrets` を、Bot に上限 2 つを足した（DESIGN.ja.md の 8.） | **上げたあとの新しいリンクは表、上げる前のリンクは期限まで今の道**（配信は表に無ければ古い置き場を見て、`X-Accel-Redirect` で nginx に送らせる。古い置き場の期限切れも Bot が消し続ける）。表は最初に使うアプリが作る。**配信が DB を使うようになる**: `sycs_runtime` に届かない間は、古い置き場に無いリンクに 503 の案内（`いまファイルの置き場に届きません`）を返す（起動は止めない）。ファイルは送り終わるまで 1MiB ずつ短い問い合わせで読むので、遅い相手でも DB の接続を持ち続けない。DB の大きさは最大でおよそ合計の上限（既定 5GiB）＋ 1 分ぶんの新しいファイル。バックアップには入らない（表の中身は外してある）。nginx の `/_sycs_djaudio/` と `app_data` のマウントは、古いリンクが全部期限切れになるまで残す（その 2 で外す） | 上げたあと、DJAudio に URL を貼って、返ってきたリンクを開けること（`cdn.log` に `配信: … （DB 0-…）`）。`docker exec sycs-voldemort-postgres psql -U metal_user -d sycs_runtime -c 'SELECT token, size_bytes, to_timestamp(expires_at) FROM djaudio_entry'` に 1 行。期限が過ぎて 1 分ほどで、その行とリンクのメッセージが消えること（`bot.log` に `DJAudio 期限切れキャッシュ 1 件を削除（DB）`） |
| **死活の心拍（Valkey）の鍵が `sycs:metrics:hb:<app>` から `hb:<app>:<台>` になった**（台は `METRICS_INSTANCE`、無ければ `HOSTNAME`〔compose はコンテナの ID、k8s は Pod 名〕。k8s ではどの Pod も PID が 1 で、Web の心拍が全部 `web-1` に重なるため。MONITORING.ja.md の 3.）。`/metrics` の `sycs_up{app}` は名前も形も同じで、その app の台のうち 1 台でも生きていれば 1。台ごとの `sycs_instance_up{app,instance}` を足した。**Web の `app` は `web-1` から `web` になった**（ゲージ `sycs_web_cache_items_*` の `app` も）。古い台の鍵は、管理画面の監視の担当が `METRICS_FORGET_AFTER_SECONDS`（既定 3600 秒）で消す（app のいちばん新しい台は残す）。Web Push の起動時のテストは、`KUBERNETES_SERVICE_HOST` があればコンテナの中とみなす（k3s では前の判定がコンテナの外と見ていた） | 前の版の鍵（`hb:bot`・`hb:admin`・`hb:cdn`・`hb:web-1`）も同じ app として読むので、**上げた直後に `sycs_up` は 0 に落ちない**。前の版の鍵は 1 時間後に消える（`admin.log` に `古い台の心拍を … 件消しました`。手で消さなくてよい）。Netdata では `sycs_up{app="web-1"}` の系列が止まり、`sycs_up{app="web"}` が新しく出る（`web-1` にアラームを張っていたら `web` へ張り直す）。compose の管理画面に `METRICS_FORGET_AFTER_SECONDS` を足した（`METRICS_INSTANCE` は渡さない）。古い版へ戻すと、戻した管理画面は新しい鍵を `app="bot:<台>"` のような別の app として読む（下の「後片付け」で `hb:*:*` を消す） | 上げたあと `/metrics` に `sycs_up{app="web"} 1` と、台ごとの `sycs_instance_up{…} 1` が出ること（`curl -s http://127.0.0.1:5001/metrics \| grep -E '^sycs_(instance_)?up'`） |
| k8s（k3s）で動かすためのマニフェスト（`deploy/k8s/`。kustomize の base と overlay、Cloudflare のトンネルの 2 つの形）と、それを確かめる CI のジョブ（`K8s / k8s manifests`）を足した（K8S.ja.md） | 本番への影響: なし（compose はそのまま） | なし |
| **Groq の長い 429（1 日の上限〔本文に `per day`〕、または待ちの指示が `GROQ_MAX_RETRY_AFTER_SECONDS` を超えるもの）は、再試行せずに諦め、そのモデルを言われた待ちのあいだ（上限 1 時間）呼ばなくなった。** 会話・投稿の判定のモデルを`CHAT_MODEL`・`MODERATION_MODEL` で変えられるようにした（既定は今までと同じ）。**ニュースは、信用できる媒体の記事だけを送り、「記事の概要」に媒体が自分で書いた説明（`og:description` など）を載せるようになった。ニュースでは Groq を使わない**（以前は見出しだけを Groq に渡した要約だった。DESIGN.ja.md の 11.2）。管理画面の開発者パネルの「ニュースの試し送り」も同じ決まりにし、`NEWS_SUMMARY_MODEL` を消した（設定していても読まない） | **送る記事が減る**（配信元が既定の一覧に無い記事は送らない。`bot.log` には出ない。足すなら `NEWS_TRUSTED_DOMAINS_ADD`）。Embed の項目の名前が「要約 (Groq)」から「記事の概要」になる。1 記事ごとに Google の転送用ページ（600KB ほど）を 1 回と、巡回ごとに Google への問い合わせ 1 回、記事のページを 1 回取る（`NEWS_PROXY` を通す）。取れなければ概要なしで送る。上限に当たっている間は、会話・予測が待たずに失敗になる（以前は 1 件ごとに 30 秒 × 2 回待ってから失敗していた）。止めたときは `Groq の回数の上限に当たった（1 日の上限）。再試行せず、… を … 秒呼ばない` が 1 回出る。止めている間の失敗の文は `… はあと … 秒呼びません（送っていません）`。上限に当たっていなければ、振る舞いは変わらない | なし |
| **Bot の担当のロックの接続が切れても（DB の本体の入れ替わり）、担当が取り直して続けるようになった。** 控えの Bot は、前の担当が「下りた」と書かずに、最後の確かめから `BOT_LEADER_GRACE_SECONDS`（45 秒）経っていない間は、ロックを取ってもすぐ離す（以前は持ったまま残りを待ち、担当が取り直せずに抜けて、Bot が約 40 秒 Discord から外れた。DESIGN.ja.md の 4.5） | CloudNativePG の切り替え・Postgres の短い再起動で、Bot が Discord から外れなくなる（担当の `bot.log` に `Bot の担当のロックを取り直しました` か `…ほかの Bot が離したあとに取り直しました`）。控えの `bot.log` には、その間 `前の担当（…）は下りたと書いていません…担当のロックを離して、あと … 秒は待ちます` が出る。担当が本当に居なくなったときの代わり方（最後の確かめから 45 秒のあとでつなぐ）は変わらない | なし |
| **ニュースの「記事の概要」を取るとき、Google が WARP の出口を 429 で断ったら、家の回線から取り直すようになった**（RSS の取り方と同じ決まり。以前はその回の残りの記事を全部概要なしで送っていた。2026-12-21 の本番で、巡回 2 回のうち 1 回に出た） | WARP で断られた回は、その回の残りの Google への問い合わせ（転送用ページと、まとめての問い合わせ）を家の回線から送る。`bot.log` に INFO で `Google News の転送用ページが 429 で断られました（WARP。家の回線で取り直します）` が出る。家の回線でも断られたときだけ、今までどおり WARN `…（家の回線。この回の残りの記事は要約しません）` が出て、その回の残りは概要なしで送る | なし |
| **DB のパスワードが設定されていないとき、決め打ちのパスワード `postgres` で試さなくなった**（Bot・管理画面・配信・Web の接続先と、管理画面の SQL エディタの接続先。パスワードを書かずにつなぎに行く。CodeQL の指摘） | なし（本番はどれも `POSTGRES_PASSWORD_FILE` でパスワードを渡している。ファイルを読めなかったときは、今までも本物と違うパスワードで断られていた。これからはパスワードなしで断られる。ログの `シークレットファイルを読めませんでした` が手がかり） | なし |
| **メトリクスの報告（管理画面・配信・Web・Bot が Valkey へ書く心拍と数）が、失敗した接続を捨てて次の回につなぎ直すようになった**（以前は使い続けたので、Valkey のノードが落ちると、Valkey が戻っても約 15 分〔カーネルが再送を諦めるまで〕報告できなかった。2026-12-09・12-10 の本番で、管理画面・配信・Web の 3 台が約 15 分報告できず、心拍が古くなった〔`/metrics` の `sycs_up` が 0 になる〕） | Valkey が戻れば、次の報告（30 秒以内）から届く。`メトリクスの報告に失敗しました（…）: timed out` が続くのは、Valkey が本当に落ちている間だけになる | なし |
| **ニュースの「記事の概要」で、媒体のサイトが WARP からの取得を断ったら（403・429）、家の回線から 1 回だけ取り直すようになった**（2026-12-21 の本番で、毎日新聞が 403 で断り、その記事は概要なしで送られていた。本人が了承） | 断られた記事は、家の回線の IP で媒体のサイトへ取りに行く。`bot.log` に INFO で `記事のページを WARP では断られました（status=…）。家の回線で取り直します` が出る。家の回線でも取れなければ、今までどおり概要なしで送る（`…（家の回線で取り直しても）`） | なし |
| **ニュースの「記事の概要」で、Shift_JIS・EUC-JP などの記事のページも読むようになった**（見出しの `charset`、無ければ `<meta charset>` に書かれた文字コードで読む。以前は UTF-8 だけ読み、ほかは概要なしで送っていた。2026-12-21 の本番で、JRA〔jra.go.jp〕のページが Shift_JIS で概要なしになっていた。本人が了承） | 官公庁などの古い文字コードのページにも「記事の概要」が付く。知らない名前の文字コードのページだけ、`記事のページを取れませんでした（概要なしで送ります）…: 読めない文字コードのページ` で概要なしになる（以前の `UTF-8 でないページ` は出なくなる） | なし |
| **ニュースの「記事の概要」が Google の 429 で取れなかった記事に、あとから概要を付け足すようになった**（10 分後・30 分後・1 時間後に取り直し、取れたら送ったメッセージを編集する。DESIGN.ja.md の 11.2） | 記事は今までどおりすぐ届き、概要だけが遅れて付くことがある（「編集済み」と出る）。429 のほかの理由（毎日新聞・Bloomberg・ロイターが取得を断るなど）で概要が無い記事は、今までどおり概要なし。`bot.log` に `記事の概要を尋ねました 記事=… 取れた=… 429=… 取れない=…` と `あとから概要を付け足しました …` が INFO で出る | なし |
| **読み上げの合成の相手を、Mac 専用の「OSX TTS API」から Style-Bert-VITS2（litagin02/Style-Bert-VITS2 の `server_fastapi.py`。CT tts-01 の GPU。認証なし）に替えた**（前の API には対応しない。元のリポジトリはアーカイブした）。合成は `POST /voice`（値は問い合わせに付ける。答えは wav そのもので、取りに行かずに鳴らす）、声の一覧は `GET /models/info`。声の名前は「モデル名」か「モデル名/スタイル」。速さの設定（`rate`）は意味を変えず `length = 200 / rate` に直す。長い発言は `TTS_MAX_CHARS`（既定 100）以下に文の切れ目で分けて、順に合成・再生する。環境変数 `TTS_DEFAULT_VOICE`・`TTS_VOICES`・`TTS_MAX_CHARS` を足し（Bot。管理画面は `TTS_VOICES`）、`TTS_BASE_URL` の既定を `http://localhost:5000` にした。/tts default_voice・/voice set の引数の説明を直した（起動のときに登録し直す） | **`TTS_BASE_URL` を tts-01 に向けるまで、読み上げは全部「読み上げを合成できませんでした」になる**（既定の `localhost:5000` には何も無い）。設定に残っている Mac の声（`Kyoko`・`Otoya` など）は、知らない声として既定の声で読む（設定は書き換えない。/tts status・/voice info はそのまま表示する）。声の設定が無いサーバーの /tts status・/voice info のデフォルト声は「既定の声」と出る | k3s は ConfigMap の `sycs-site`（compose なら環境変数）に `TTS_BASE_URL=http://tts-01.prod.dc1.kawasaki-n3t.f5.si:5000`（Bot と管理画面）を入れる。`sycs-site` は `sycs-bot-env`・`sycs-admin-env` より後に読まれるので、前の Mac の URL が残っているとそちらが勝つ（変えれば Reloader が Bot と管理画面を入れ替える）。上がったらすぐ変える（変えるまで読み上げは止まる）。使う声を絞るなら `TTS_VOICES`（Bot と管理画面で同じ値）と `TTS_DEFAULT_VOICE`。`TTS_MAX_CHARS` は tts-01 の `config.yml` の `server.limit`（100）と同じにする。上げたあと 3. の「読み上げ（Style-Bert-VITS2）」で、長い発言（100 文字を超えるもの）も確かめる |
| **管理画面の設定パネル（TTS 読み上げ）の声の欄で、声を選んでいないサーバーは「既定の声」と出るようになった**（以前は Mac の声 `Kyoko` が既定として出て、「Kyoko（一覧にありません）」と見えていた。Bot の既定の声〔`TTS_DEFAULT_VOICE` → `TTS_VOICES` の最初 → 番号 0 のモデル〕に揃えた。声の一覧が取れず手入力になったときも、空の欄に「既定の声」と薄く出る） | 表示だけ。保存されている設定は書き換えない（読み上げも変わらない。声の設定が無いサーバーは前から既定の声で読んでいる）。一度選んで保存した声を「既定の声」へ戻す口は、前と同じく無い（Bot の /tts default_voice にも無い） | なし。上げたあと 3. の「読み上げ（Style-Bert-VITS2）」で、声の欄も見る |
| 管理画面が起動のたびに出していた「環境変数 SETTINGS_BACKEND=file は読みません」を、`SETTINGS_BACKEND` が本当に（`postgres` 以外の値で）設定されているときだけ出すようにした（前は未設定を `file` とみなして毎回出していた。2026-12-21 に本番で見つけた） | 本番では `SETTINGS_BACKEND` はどこにも設定されていないので、この行は出なくなる。動きは変わらない | なし |
| **投稿の判定（Groq）で、尋ねる投稿を絞り、上限に当たったら別のモデル（`MODERATION_FALLBACK_MODEL`、既定 `qwen/qwen3.8-27b`）に尋ね直すようになった**（2026-12-21 の夜に 1 日の上限〔100 回〕に当たり、43 件が判定なしで通った。DESIGN.ja.md の 9.1） | 前からいる人の、リンクも添付も無いふつうの発言は AI に尋ねない（ログチャンネルの「GPT判定」は `NOT_ASKED`）。VirusTotal・スパム・VC の荒らしの検査は今までどおり。`bot.log` に、尋ねるたびに INFO で `Groq に尋ねました … 1 日の残り=57/100` が出て、`/metrics` に `sycs_groq_requests_total` と `sycs_bot_groq_remaining_*` が増える（MONITORING.ja.md の 3.） | なし（モデルを変えたいときだけ `MODERATION_FALLBACK_MODEL`） |
| **投稿の判定を、Groq の先に Cloudflare Workers AI（判定専用のモデル Clef 2）へ尋ねられるようになった**（Groq の無料枠は 1 日 100 回で、荒らしがまとめて来ると足りない。DESIGN.ja.md の 9.1） | トークンを入れるまでは何も変わらない。入れると、`bot.log` に INFO で `Workers AI に尋ねました 判定=SAFE 危険=0.01 疑わしい=0.03 安全=0.96` が出て、`/metrics` に `sycs_workers_ai_*` が増える。失敗したときと、1 日の無料枠を使い切ったときは、今までどおり Groq に尋ねる。投稿の本文が Cloudflare にも送られるようになる | 使うなら、Cloudflare で「Workers AI: 読み取り」だけの API トークンを作り、Secret の `sycs-app` に `WORKERS_AI_API_TOKEN` と `WORKERS_AI_ACCOUNT_ID` を足して Bot を起こし直す。やめるときはトークンを消す |
| **AI を使うところが、どれも Groq の先に Cloudflare Workers AI へ尋ねるようになった**（投稿の判定に加えて、AI の会話・相場の予測の判定・予測の根拠の要約。Groq は控え。DESIGN.ja.md の 13.） | 会話は、同じ gpt-oss-120b のまま、Groq の 1 日 100 回の上限に当たりにくくなる。予測の判定は Clef 2 になり、画面の「AI判定所見」は確からしさの内訳（`下げ寄り 42%・どちらとも言えない 54%・上げ寄り 4%`）になる。`bot.log` と `web.log` に INFO で `Workers AI に書かせました`・`Workers AI に尋ねました` が、`/metrics` に `sycs_workers_ai_output_tokens_total` が増える。会話の中身が Cloudflare にも送られる（プライバシーポリシーと利用規約の記述も直した） | なし（Secret の `sycs-app` の `WORKERS_AI_*` は、上の行で入れたものを Web も読む） |
| **相場の予測で、為替・ニュース・AI 判定を、過去に当たったぶんだけ使うようになった**（2026-12-22 に測ると、直近 14 日は使わないほうが誤差が小さかった。DESIGN.ja.md の 12.4） | 上げたあとの最初の予測で、`metal_prices` に表 `forecast_signal_log` ができ、1 回の予測で 3 行ずつ増える。`web.log` に INFO で `予測の材料の重みを実績から決めました gold 為替=…` が出て、画面の根拠に「実績の重み」が付く。実績が悪い間は、予測の中心がほぼ今の値段になる | なし（元の出し方に戻すなら `FORECAST_LEARN_WEIGHTS=false`） |
| **相場の予測が読むニュースを、直近 7 日の記事だけにした**（検索に日付の絞りが無く、何か月も前の記事が混ざっていた。AI の判定に渡す見出しも同じ記事。プラチナは、同じ名前の鉱山会社の株価予想も除く。DESIGN.ja.md の 12.4） | 根拠に出る記事の件数・見出しと、ニュースの点数が変わる。予測の中心に効くのは「実績の重み」のぶんだけ（重みが 0 の金属は変わらない） | なし |
| **投稿の検査で措置したときのログに、サーバー・理由・判定・措置の中身を出すようになった**（以前は `メッセージの検査で措置しました` だけだった。DESIGN.ja.md の 9.1） | ログだけ。`bot.log` の `メッセージの検査で措置しました` に `guild=… user=… ch=… 理由=… 判定=… 措置=…` と、削除・タイムアウトの結果（断られたら理由も）が、`投稿を消せませんでした` に `guild=… ch=…` が付く。Groq が判定したときは `Groq に尋ねました 判定=…` が出る。投稿の本文と利用者の名前は出さない | `投稿を消せませんでした …: Missing Permissions` が出ていたら、そのサーバーのチャンネルで Bot に「メッセージの管理」の権限を付ける |
| **開発者パネルを開いても、サーバーの一覧が空（「0 ギルド」）になっていたのを直した**（開く前の Cloudflare Access の確かめと、そのあとの読み込みで、Discord に同じ一覧を続けて 2 回尋ね、2 回目が 429 で断られていた。確かめは、Discord に尋ねない専用の道 `/admin/api/dev/access` に変えた） | サーバーを選べるようになり、どのタブも使える。それでも Discord に断られたときは、前に取れた一覧を出す（`admin.log` に `Bot のサーバーの一覧は、前に取れたものを出します`） | なし（Cloudflare Access の道は `/admin/api/dev` の下なので、そのまま） |
| **使っていない `OPENAI_API_KEY` の設定を消した**（管理画面に渡して、開発者パネルの環境変数の一覧に出すだけだった。OpenAI の API を呼ぶところは無い） | 開発者パネルの環境変数の一覧から `OPENAI_API_KEY` の行が消える | なし（`.env` と k8s の Secret `sycs-app` に残っている値は、もう読まないので消してよい） |
| **開発者パネルに出すサーバーの一覧を、1 分だけ覚えるようにした**（短い間に 2 か所から開くと、Discord に 429 で断られていた） | `admin.log` の `status=429 GET /users/@me/guilds?limit=200` がほぼ出なくなる。Bot が新しいサーバーに入ったとき、一覧に出るのが最大 1 分遅れる | なし |

## 2. 手順

### 上げる前に

1. **バックアップがあること。** `sycs_backup_status` が 1 で、最新のバックアップが今日のもの（戻すときの拠り所になる。
   [BACKUP.ja.md](BACKUP.ja.md)）。
2. 開発者パネルの「待っている依頼」が空であること（念のため。残っていても Bot が実行する）。
3. **通知の公開鍵を控える。** 公開サイトを開いた端末で `https://<公開サイト>/api/push/public-key` を開き、`public_key` の
   値を写す（上げたあとに同じ値かを比べる。3. の「通知」）。

### 上げる

1. **スタックをリポジトリから取り直して、再デプロイする**（イメージを取り直す設定で）。Portainer の web エディタで
   compose だけを書き換える形にしないこと（リポジトリのファイルが取り直されない）。
   - 取ってくるのは 6 つ: `sycs-voldemort-bot-rs`・`admin-rs`・`web-rs`・`cdn-rs`・`nginx`・`postgres-backup`（どれも
     `ghcr.io/sycs-development/` の下の `:main`）。このサーバーでは何も作らない。変わっていない層は取り直さない
   - 取る途中で `timeout awaiting response headers` などで止まったら、GHCR の一時的な不調。少しおいて再デプロイし直す
     （サーバーで `docker pull <イメージ>` を手で打つと、取れた層は残り、続きから進む。2026-11-30 に実際に起きた）
   - 管理画面と Web のコンテナを作り直す数秒のあいだ、画面は nginx が 502 を返す
2. **3. の表を確かめる。**
3. **後片付け。** ふだんは要らない。
   - **古い心拍は手で消さなくてよい。** 死活の心拍は台ごと（`sycs:metrics:hb:<app>:<台>`）に Valkey に残り、期限が
     無い。作り直す前のコンテナ・前の版の鍵（`hb:bot`・`hb:web-1` など）は、同じ app にもっと新しい心拍があれば、
     管理画面の監視の担当が `METRICS_FORGET_AFTER_SECONDS`（既定 3600 秒）を過ぎたところで消す。`sycs_up{app}` は
     いちばん新しい台で決まるので、残っている間も 0 にはならない（MONITORING.ja.md の 3.）。急いで消したいとき・
     **古い版へ戻したとき**（戻した版は新しい鍵を別の app として読み、`sycs_up == 0` が残る）だけ、手で消す:

     ```sh
     # 残っている心拍を見る
     docker exec sycs-voldemort-valkey valkey-cli --scan --pattern 'sycs:metrics:hb:*'
     # 古い版へ戻したとき: 台つきの鍵（hb:<app>:<台>）を全部消す（戻した版は台の無い鍵を書き直す）
     docker exec sycs-voldemort-valkey sh -c "valkey-cli --scan --pattern 'sycs:metrics:hb:*:*' | xargs -r valkey-cli del"
     ```
   - 使わなくなった古い版のイメージは、サーバーに溜まる。ときどき `docker image prune -a`（6.）

## 3. 上げたあとに確かめること

テストでは確かめられないものだけです。

| 確かめること | どう確かめるか | 何がまずいと失敗するか |
|---|---|---|
| **起きている** | `docker ps` に `sycs-voldemort-nginx`（PORTS が 5001・8001）・`sycs-voldemort-cdn`・`sycs-voldemort-admin`・`sycs-voldemort-web`・`sycs-voldemort`・`sycs-voldemort-postgres-backup` がある。`/metrics` の `sycs_up` が `bot`・`admin`・`cdn`・`web` とも 1 | nginx が「address already in use」で起きないなら、ホストの 5001・8001 をほかのものが使っている。すぐ落ちるコンテナは `docker logs <名前>` と、`/app/data/logs/` の `admin.log`・`web.log`・`cdn.log` の最後の ERROR |
| **管理画面: ログインが続いている** | 上げる前に開いていた管理画面を、そのまま読み込み直す。ログインし直さずに開く。`admin.log` に `セッションシークレットをファイルから表（admin_session_secret）へ取り込みました`（2 回目からの起動では出ない） | ログイン画面に戻るなら、秘密鍵が変わっている（`ADMIN_FLASK_SECRET_KEY` を消していないか。`admin.log` に `セッションシークレットの表に届かず…一時キーを使用します` が出ていないか） |
| 管理画面: 見た目 | 画面が崩れていない（見た目は Tailwind CSS と daisyUI。CSS は `css/app.css` の 1 本で、CSS・JS・アイコンは nginx が返す）。OS をライトとダークに切り替えて、どちらでも読める。開発者ツールで `/static/css/app.css` の見出しが `Cache-Control: no-cache, max-age=0, must-revalidate` | 色も配置も付かず素の HTML のように出るなら、`/static/css/app.css` が届いていない（`docker logs sycs-voldemort-nginx` の `/static/` の行の状態）。「このブラウザでは使用できません」と出るなら、ブラウザが古い（`browser-check.js`。Chrome と Edge は 111・Safari は 16.4・Firefox は 128 から） |
| 管理画面: 設定パネル | パネルを 1 つ開いて、値を変えて保存し、読み込み直して残っている。Bot がその設定で動く（例: 読み上げの声） | 保存できないなら、`admin.log` の ERROR（Postgres に届いているか） |
| 管理画面: 利用者の状態・監視・SQL エディタ | 「利用者の状態」の一覧が出て、1 人を開いて履歴が出る。監視の画面に CPU・メモリ・インシデントが出る。SQL エディタで `SELECT 1` が返り、書き込みを選ばずに `CREATE TABLE …` を流すと、読み取り専用の誤りで断られる | |
| 管理画面: 開発者パネル | ログが読める・キャッシュの一覧が出る・「地震リプレイ」で Bot に 1 件流れる | Bot に流れないなら、Bot と管理画面が同じ `USER_STATE_POSTGRES_DB` を見ているか |
| **Web: 公開サイト** | いつもの URL で開き、相場・グラフ・予測が出る。計算（グラム数を入れる）が動く。開発者ツールで `/static/styles.css?v=…` の見出しが `Cache-Control: public, max-age=31536000, immutable`、`/` が `Cache-Control: no-store, no-cache, must-revalidate, max-age=0` | `Invalid host header` なら、`ALLOWED_HOSTS` に開いている URL のホストが無い（`docker logs sycs-voldemort-nginx` の先頭の `25-sycs-web-hosts.sh` の行に件数が出る）。相場が出ないなら、`web.log` の ERROR（Postgres に届いているか） |
| アプリに届かないときの案内 | 再デプロイの途中（管理画面のコンテナが起きる前）に管理画面を開くと、nginx の素の「502 Bad Gateway」ではなく、「502 サーバーに接続できません。」の案内（「再読み込み」のボタンつき）が出る。起きたあとに「再読み込み」を押すと、開こうとしていたページが出る | 素の「502 Bad Gateway」のままなら、nginx のイメージが古い。番号の所に `<!--# echo` という字が見えるなら、nginx の SSI が効いていない（`docker logs sycs-voldemort-nginx`） |
| **Web: 存在しない URL が 404 の案内になる** | `https://<公開サイト>/fdfsdfd` を開く。「ページが見つかりません」の案内（トップへ戻るリンクつき）が出て、開発者ツールで状態が 404。`https://<公開サイト>/index.html` を開くと、`/` と同じ画面に相場が出る | 相場の画面が出て `Unexpected token '<', "<!doctype "... is not valid JSON` と出るなら、nginx のイメージが古い版のまま（イメージを取り直す設定で再デプロイしたか。`*_PULL_POLICY` を `missing` にしていないか）。ブラウザが古い `app.js` を持っているだけなら、読み込み直すと直る |
| Web: 表の形が合っている | `web.log` に `DB の表の版は 0005 です（Alembic）。定期の仕事を動かせます。`（空の DB から立てたときは `空の DB だったので、表を作って版を 0005 にしました。…`） | `DB の表の版が … です` なら、版が違う（Rust の Web が知っているのは `0005` だけ）。[付録 C の「9d8e163 へ戻すとき」][wiki-python]の手順で 9d8e163 に戻して 1 回起動すると、Python が表を `0005` に上げる。`alembic_version がありません（移行が流れていない）が、相場の表の一部（…）があります` なら、表が一部だけの DB（Rust は触らない。バックアップから戻す）。どちらも API は答えるが、取り込み・予測・通知の配信が動かない |
| Web: 定期の仕事の担当になった | `web.log` に `定期の仕事の担当になりました`（起動時の取り込みと予測が済んでから出る） | `他プロセスが定期ジョブのadvisory lockを保持している` が出たら、古い Web のコンテナが残っている。60 秒ごとに取り直しに行く |
| Web: 予測が作り直される | 6:05・12:05・18:05（JST）と 0:00 過ぎに、`web.log` に `7日予測データを更新し、DBに保存した。` が出て、画面の予測が新しくなる（AI の要約も出る）。起動の直後は、その日の予測がもうあれば `7日予測データは最新のため更新をスキップした。` が出る | `7日予測データの更新保存に失敗した。` が出ていれば、その文。要約が出ないだけなら、`web.log` の Groq の行（`GROQ_API_KEY`・回数の上限）。Groq に届かなくても、予測そのもの（数）は作られる |
| **Web: 通知** | `/api/push/public-key` の `public_key` が、上げる前に控えた値と同じ。通知を登録し直せる（画面の通知のボタン） | 値が変わっていたら、鍵のファイル（`shared_secrets` の `/shared/vapid`）を読めていない。**そのまま使い続けない**（登録済みの端末に届かなくなる）。5. の手順で戻して調べる（戻す前に、`web_vapid_key` 表の行を消す: `DELETE FROM web_vapid_key;`〔`metal_prices`〕。残すと、次に上げたときも違う鍵のまま）。`web.log` に `VAPID の鍵をファイルから表（web_vapid_key）へ取り込みました` が出ていれば、取り込めている |
| Web: 翌日 | 0:00（JST）を過ぎたら、その日の相場が増えている（グラフの右端）。11:00 の通知が届き、`web.log` に `日次Push通知を送信した。snapshot=… success=… stale_removed=…` が 1 行だけ出る | 相場が増えていなければ `web.log` の 0:00 過ぎの行（MetalpriceAPI の鍵・回数の上限）。通知が届かず `WebPush送信エラー`・`WebPush VAPID設定エラー` が出ていれば、その文。`別インスタンスで処理中/送信済みのためスキップ` は、その日の分をもう送ってある（送ったあとに上げたときなど） |
| **配信** | 監視チャンネルに YouTube の URL を貼り、返ったリンクを開いて MP3 を落とせる（題のファイル名で保存される）。`/app/data/logs/cdn.log` に `配信: guild=… token=… → …` が出る。10 分（`DJAUDIO_CACHE_TTL_SECONDS`）より前のリンクを開くと「410 リンクの有効期限切れ」の案内のページ | 落とせないなら `cdn.log` と nginx のログ。nginx の素の 404 ページなら、置き場の場所（`SYCS_DJAUDIO_CACHE_DIR`）が Bot と違う |
| 監視 | Netdata のグラフ（`sycs_up` など）が途切れていない。`sycs_up` が 0 の行が無い | `/metrics` が 403 なら `METRICS_ALLOWED_CIDRS`。`sycs_up{app="cdn"}` が無い・0 なら、配信のコンテナの `VALKEY_URL` |
| **`/metrics` が外から読めない** | 外（Cloudflare を通る、いつもの管理画面の URL）で `https://<管理画面>/metrics` を開く。`Forbidden`（403）が返る（CI も、nginx を通して外の IP を名乗る要求が 403 になることを毎回確かめている） | 数が読めてしまったら、`TRUSTED_PROXY_CIDRS` か `METRICS_ALLOWED_CIDRS` を外の帯域まで広げていないかを見る（既定はどちらも `127.0.0.1/32,::1/128,172.16.0.0/12`）。既定のままで読めるなら、5. の手順で戻して知らせる |
| バックアップ | `sycs_backup_status` が 1 のまま。`docker logs sycs-voldemort-postgres-backup` に `次のバックアップまで … 秒待つ` が出ている | `パスワードファイルが空か存在しない` なら、`shared_secrets` が付いていない |
| Bot: リアクションロールの通知テスト | 開発者パネルの「通知テスト」で、リアクションロールを設定してあるサーバーと、確かめ用のテキストチャンネルを指定して「リアクションロール」を押す。そのチャンネルに、メッセージごとの「絵文字 → ロール」の一覧が届き、その投稿に絵文字が付く。ロールの人たちに通知は飛ばない | 「(絵文字なし) → (ロールが見つかりません)」と出るなら、Bot が古い版のまま。届かないなら、開発者パネルのログ（カテゴリ `dev`）で `[DEV] test_notify(…)` の理由の文を見る（チャンネルを指定しないと `「リアクションロール」のチャンネルが未設定です…` と出る。設定がチャンネルを持たないので、指定が要る） |
| ログが DB の表へ入っている | 上げて数分のあと、`admin.log` に `ログの表の手入れをしました（作った区分け ["app_log_p…", "app_log_p…"]…）`。`docker exec sycs-voldemort-postgres psql -U metal_user -d sycs_runtime -c 'SELECT source, count(*), max(time) FROM app_log GROUP BY 1'` に bot・admin・web の 3 行（`max` がいま）。大きさは `… -c "SELECT pg_size_pretty(sum(pg_total_relation_size(inhrelid))) FROM pg_inherits WHERE inhparent = 'app_log'::regclass"`（翌日に、1 日でどれだけ増えたかを見て、見積もりと比べる）。開発者パネルの「ログ」が、上げる前と同じように読めて絞れる | 表に行が無いなら、各アプリの `<名前>.log` に `ログを DB の表 app_log へ送れずに捨てました` が出ていないか（`sycs_runtime` が無い・届かない）。パネルはファイルを読むので、見た目は変わらない |
| DJAudio のリンクが DB から流れる | 監視チャンネルに URL を貼り、返ったリンクを開いて落とせる。`cdn.log` に `配信: guild=… token=… → …（DB 0-<大きさ>/<大きさ>）`。ブラウザの開発者ツールで、答えに `Accept-Ranges: bytes` と `X-Accel-Buffering: no` が付き、`X-Accel-Redirect` が無い。上げる前に作ったリンク（期限内）も開ける（こちらは今までどおり `X-Accel-Redirect`）。期限が過ぎたリンクを開くと 410 の案内で、1 分ほどで Bot がリンクのメッセージを消す | 503 の案内（`いまファイルの置き場に届きません`）なら、配信が `sycs_runtime` に届いていない（`cdn.log` に `DJAudio の置き場（DB）に届きません`。compose の配信の `POSTGRES_*`・`shared_secrets` を見る）。Bot が `処理失敗 … 置き場（DB）に入れられませんでした` なら、Bot が届いていない |
| **読み上げ（Style-Bert-VITS2）** | 読み上げを有効にしたチャンネルで発言し、Bot が VC で Style-Bert-VITS2 の声で喋るのを聞く。100 文字を超える発言（句点で区切った長い文）は、途中で切れずに最後まで順に読む。/tts default_voice の補完に「モデル名」「モデル名/スタイル」が出る。管理画面の設定パネル（TTS 読み上げ）の声の選択肢にも同じ名前が出る（声を選んでいないサーバーは、声の欄に「既定の声」と出る） | Bot のログ（カテゴリ `tts`）に「読み上げを合成できませんでした」・「読み上げのモデルの一覧を取れませんでした」が出るなら `TTS_BASE_URL`（tts-01 に届くか）。「読み上げの API に断られました … 422」なら、本文の頭の `detail` で声の名前（`TTS_DEFAULT_VOICE`・`TTS_VOICES`）か `TTS_MAX_CHARS` を見る。500 が続くなら tts-01 の GPU のメモリ（`TTS_VOICES` で声を絞る）。TROUBLESHOOTING.ja.md の「TTS が動かない」 |

## 4. Python のころと違うところ

2026-11-30 に、管理画面・Web・配信を Python から Rust に切り替えました（[付録 C][wiki-upgrade]）。Python のときとの違いです。
ふつうに使う分には、答えそのものは変わりません。

**nginx が前に立つことで変わること。**

- 管理画面の静的ファイル（`/static/`）と、Web の画面（`/`・`/index.html`・`/sw.js`・`/manifest.webmanifest`）・
  `/static/` は、nginx が焼き込んだものを返す（見出し・キャッシュの扱い・圧縮は Python と同じ。index.html と sw.js の
  中身も同じなので、ブラウザのキャッシュは作り直されない）。`/static/…` の `ETag` の値が nginx の形になり、
  `/manifest.webmanifest` には `ETag` が付かなくなる（どれも再検証が 1 回起きるだけ）
- nginx が返す管理画面の静的ファイルは、管理画面のセッションの期限を延ばさない（Python は静的ファイルを返すたびにも
  Cookie を書き直していた）
- Web の `HEAD` の要求に、`/`・`/sw.js` などが 200 で答える（Python は 405）
- **Web の、存在しない URL（`/fdfsdfd` など）が 404 と案内のページになる**（eac15a2 から。[付録 D][wiki-upgrade]。Python は、どんな URL にも画面を返して
  いた。その画面は API の場所を取り違えて、`Unexpected token '<', "<!doctype "... is not valid JSON` と出していた）。
  画面が開くのは `/` と `/index.html` だけ
- **Web の `/docs`・`/redoc`・`/openapi.json`（FastAPI が自動で出していた API の文書）が 404 になる**（出さないと決めた）
- 管理画面と Web に、nginx を通さずに届く道は無くなった（ホストに口を出すのは nginx だけ）

**配信（`/dlaudio/`）。**

- Rust の配信がリンクを確かめ、ファイルそのものは nginx が置き場から送る。答え（期限切れ・別のサーバー・壊れた情報・
  ファイル名の書き方・案内のページと JSON）は Python と同じ。ファイルの `ETag` の値は nginx の形になる
- 配信の数（`sycs_requests_total`・`sycs_http_responses_total`）が `app="admin"` から `app="cdn"` に移る。管理画面の TPS
  （`sycs_admin_request_tps`）とインシデント一覧には、配信の要求が入らなくなる（5xx は数と `cdn.log` に残る）
- 配信のログが `admin.log` から `cdn.log`・`cdn.jsonl` に移る（カテゴリはいままでと同じ `cdn`。置き場を読むところは `djaudio`）
- 配信の経路に、回数の制限は無い（Python でも、管理画面の既定の 1 分 300 回は、この経路には効いていなかった。
  基準で確かめて、Rust も数えないことにした）
- 配信のリンクは、Python が出したものも、そのまま開ける（置き場も形も同じ）

**管理画面。**

- **ログインは切れない**（同じ秘密鍵で、同じ形の Cookie を読み書きする）
- 回数の制限（ログインの試行など）を、Valkey ではなく管理画面のプロセスの中で数える（管理画面を作り直すと 0 に戻る）
- Postgres が落ちていて設定を読めないとき、Python は入力欄 1 つごとに最長 30 秒待ち、その間は管理画面の全部が止まって
  いた。Rust は 1 回の要求で 1 回だけ待ち、ほかの要求は止めない（出る誤りの文は同じ）
- `/health` が 200 を返す（Python は 404）
- 開発者パネルで外へ出られなかったとき（P2P地震情報・ニュース・Discord）の理由の文の後ろ半分が、Python のものと違う
  （前置きの「接続できません（…」は同じ）
- SQL エディタで、複合型・範囲型・幾何の型・`bit` の列は、Postgres が書く文字のまま出る（Python は別の書き方だった）。
  数・文字・日付・JSON・配列などは同じ

**Web。**

- **通知の購読は切れない**（相場・予測・購読は同じ表を、VAPID の鍵は同じファイルを、キャッシュと回数の制限は同じ Valkey の
  鍵を、そのまま使う。配る公開鍵が同じなので、ブラウザは登録し直さない）
- 1 プロセスで動く。監視の Web の系列は `web-1` の 1 つになる（2. の「古い心拍を消す」）
- 起動のたびの仕事（その日の相場の取り込み・予測）のあいだも、要求に答える（Python は、担当のワーカーが終わるまで
  要求を受けなかった）
- **表は、空の DB のときだけ作る。直さない。** Python の Web は起動のたびに移行（Alembic）を流していた。Rust の Web は、
  `alembic_version` が `0005` なら読むだけで何も書かず（いまの本番）、表が 1 つも無い DB には `0005` と同じ形の表を
  作って `0005` を入れる。版が違う・表が一部だけの DB には触らない（3. の「表の形が合っている」）。Postgres に
  届かない・版が違うときも、Web は起動して `/health` に答える（定期の仕事だけが止まり、60 秒ごとに確かめ直す）。
  Python は起動しなかった
- Postgres が再起動しているあいだ（接続を断られるあいだ）、相場の API は最長 `DB_POOL_TIMEOUT`（既定 30 秒）、
  Postgres が起きてくるのを待ってから答える（起きてこなければ 500。Python はすぐに 500 を返していた）
- `APP_PUBLIC_PATH` が `/` 以外・`APP_ROOT_PATH` が空でない・VAPID の鍵が P-256 でない・予測の時刻
  （`FORECAST_REFRESH_EXTRA_HOURS_JST`・`FORECAST_REFRESH_MINUTE_JST`）が読めないときは、理由をログに書いて起動しない
- 予測の材料の取り方の細部: 為替とニュースの取得で、1 回の読み取りごとの上限（Python は 20 秒から）は付けていない
  （全体の上限と接続の上限は同じ。止まったときは Python と同じく「材料なし」で予測を作る）。AI の答えの JSON が
  200 段より深ければ読まない（Python はもっと深くまで読む。読めないときは、どちらも「AI の判定なし」で予測を作る）
- 通知の署名（VAPID の JWT）は、同じ中身なら毎回同じ値になる（Python は毎回違う値。どちらも同じ公開鍵で確かめられ、
  Push サービスから見て違いは無い）。送るときの失敗のログは、文だけになる（Python は呼び出しの跡〔traceback〕つき）
- uvicorn が書いていた 1 要求ごとの行（`docker logs` の `"GET /api/… HTTP/1.1" 200`）は出なくなる。要求の行は
  nginx のログ（`docker logs sycs-voldemort-nginx`）にある

**外のサービスへ名乗る名前（User-Agent）が変わる。** 相手には害が無い。Groq へは管理画面が `sycs-bot (groq)`・Web が
`sycs-web (groq)`（Python は groq の SDK の名前）、MetalpriceAPI と Push サービスへは付けない（Python は aiohttp・
`python-requests` の名前）。管理画面が Discord・P2P地震情報・ニュースへ名乗る名前も変わる。Web が為替（Frankfurter）と
ニュース（Google News）へ名乗る名前は Python と同じ。

## 5. 戻し方

**ひとつ前の版に戻す**（上げたら調子が悪い、というときの戻し方）。イメージの版を決め打ちにして
再デプロイする（6. の表）。例: `WEB_IMAGE=ghcr.io/sycs-development/sycs-voldemort-web-rs:sha-<ひとつ前のコミット>`。
直ったら `:main` に戻すのを忘れないこと（決め打ちのままだと、次に上げても古い版のまま）。

**Python（9d8e163）へ戻す。** Rust に切り替えたこと自体をやめるときの戻し方は、[付録 C の「9d8e163 へ戻すとき」][wiki-python]（Wiki）。
1dc7f0b から先で表の形や設定の形を変えたら、そこに書き足すこと（いまは変えていないので、そのまま戻せる。鍵の表
`admin_session_secret`・`web_vapid_key` は、古い版は読まずに残るだけ。鍵のファイルは消していないので、同じ鍵のまま戻る）。

**DJAudio を表へ移した版（1. の DJAudio の行）から戻すとき**: 上げたあとに作ったリンクは表にしか無いので、古い版の配信
では開けない（410 の案内）。上げる前に作ったリンクは、古い置き場に残っていれば開ける。表（`djaudio_entry`・
`djaudio_chunk`）は古い版は読まずに残るだけ（消すなら `DROP TABLE djaudio_chunk, djaudio_entry`。古い版では誰も消さない）。

## 6. 版の決め打ちと、GHCR に届かないとき

本番が取ってくるイメージは、既定では `:main`（`main` に何か入るたびに、CI が作り直して置き直す）。再デプロイすると、
そのときの `main` の版になる。CI は、lint とテストが全部通り、イメージごとの確かめ（本番の CPU のふりでの起動・本番の
compose と同じ付け方での起動）と、全部を一緒に起こす確かめ（本番と同じ `docker-compose.yml` で Bot のほかを起こし、
nginx を通して管理画面・Web・配信・`/metrics`・バックアップに届くこと）が通ってから置く。

| サービス | イメージを選ぶ環境変数 | 既定 |
|---|---|---|
| Bot | `BOT_IMAGE` | `ghcr.io/sycs-development/sycs-voldemort-bot-rs:main` |
| 管理画面 | `ADMIN_IMAGE` | `ghcr.io/sycs-development/sycs-voldemort-admin-rs:main` |
| Web | `WEB_IMAGE` | `ghcr.io/sycs-development/sycs-voldemort-web-rs:main` |
| 配信 | `CDN_IMAGE` | `ghcr.io/sycs-development/sycs-voldemort-cdn-rs:main` |
| nginx | `NGINX_IMAGE` | `ghcr.io/sycs-development/sycs-voldemort-nginx:main` |
| バックアップ | `BACKUP_IMAGE` | `ghcr.io/sycs-development/sycs-voldemort-postgres-backup:main` |
| 稼働状況ページへ送る係 | `STATUSPAGE_IMAGE` | `ghcr.io/sycs-development/sycs-voldemort-statuspage-report:main` |

- **版を決め打ちにする**: 名札を `:sha-<コミットの 40 桁>` にする（どのコミットにも、この名札がある）。全部を同じ版に
  揃えるなら、7 つとも同じコミットにする
- **GHCR に届かないとき**（取る途中で止まる・GitHub が落ちている）: 急ぎで上げ直すだけなら、`BOT_PULL_POLICY` などの
  `*_PULL_POLICY` を `missing` にすると、サーバーにもうある版のまま上げ直せる（新しい版は取りに行かない）。済んだら消して
  `always`（既定）に戻す
- 使わなくなった古い版のイメージは、サーバーに溜まる。ときどき `docker image prune -a`（動いていないイメージを全部消す）

---

## 付録

上げ終えた版の表（付録 A〜D）は [Wiki][wiki-upgrade] に移しました。

[wiki-upgrade]: https://github.com/SYCS-Development/SYCS-Voldemort/wiki/本番の上げ方の記録
[wiki-python]: https://github.com/SYCS-Development/SYCS-Voldemort/wiki/本番の上げ方の記録#9d8e163-へ戻すとき
