# デプロイと環境変数

[← README.ja.md に戻る](../README.ja.md)

---

## 4. Docker Compose

```bash
docker compose up -d
```

イメージは全部、作り済みのものを取ってくる（このサーバーでは何も作らない）。Bot・管理画面・Web・配信・nginx・
バックアップは、CI が `main` に入るたびに作って GHCR に置いたもの（版の決め打ちの仕方と、GHCR に届かないときの
扱いは [UPGRADE.ja.md](UPGRADE.ja.md) の 6.）。

主要公開ポート（どちらも nginx が受けて、後ろの管理画面・Web・配信へ回す）:
- 管理 UI: `5001`
- Web トラッカー: `8001`

### プロセス間で共有する状態（Valkey）

`valkey` が、プロセス（Bot・管理画面・Web・配信）をまたいで共有したい状態を持ちます。ホストへポートは出しません。

| 用途 | 無いとどうなるか |
|---|---|
| メトリクス（死活と数） | 4 つのプロセスの死活と例外が、どこにも集まらない（管理画面の `/metrics` に `sycs_up` が出ない） |
| Web の API 応答のキャッシュ（二段目） | Web を作り直すたびに、キャッシュが空から始まる（一段目は Web のプロセスの中にある） |
| Web の公開 API のレート制限 | Web のプロセスの中で数える（Web を作り直すと 0 に戻る） |

**無くても動きます。** `VALKEY_URL` を空にすると、Web はプロセスの中のキャッシュと計数だけで
動きます（レート制限が消えるのではありません）。Valkey が動作中に落ちた場合も、遮断器が働いて
同じ状態へ落ちます（`rust/apps/web/src/shared.rs` の冒頭に、その決まりが書いてあります）。
`depends_on` を `service_healthy` にしていないのも同じ理由です。ただし、メトリクスは Valkey 経由
なので、落ちている間は死活が見えなくなります（[MONITORING.ja.md](MONITORING.ja.md)）。
管理画面のレート制限（ログインの試行など）は、Valkey を使わず、管理画面のプロセスの中で数えます。

| 変数 | 既定 | 意味 |
|---|---|---|
| `VALKEY_URL` | `redis://valkey:6379/0` | 空にすると共有キャッシュを使わない |
| `VALKEY_TIMEOUT_SECONDS` | `0.5` | 1操作の待ち上限。**長くしないこと**（応答しない Valkey を待つのは、無いより悪い） |
| `VALKEY_BREAKER_COOLDOWN_SECONDS` | `30` | 失敗したあと、次に試すまでの秒数 |
| `VALKEY_MAXMEMORY` | `256mb` | 上限に当たったら古いものから捨てる（`allkeys-lru`） |

### 監視

ホストの Netdata が管理画面の `/metrics`（Prometheus 形式）を読みます（nginx の 5001 を通して）。4 つの
プロセス（Bot・管理画面・Web・配信）の死活・例外・バックアップの鮮度が 1 つのエンドポイントから
出ます。設定と読み方は [docs/MONITORING.ja.md](MONITORING.ja.md) にまとめました。

管理画面は 1 プロセスで動きます（`ADMIN_WORKERS` を 2 以上にしても、起動のときに警告を 1 行出すだけで、
1 プロセスのままです）。

使う人に見せる公開の稼働状況ページ（Atlassian Statuspage）を持っているなら、`statuspage-report` が 1 分おきに
死活と応答時間を送ります。**`STATUSPAGE_API_KEY` を入れるまでは、測るだけで外へは何も送りません。** 入れる値と、
ここからは見えないもの（サーバーごと落ちたとき）は、同じ文書の 7. にあります。

### バックアップ

`postgres-backup` が毎日 4 時（JST）に Postgres の 2 つの DB と、Postgres に
入っていない VAPID の鍵・管理画面の秘密鍵などを取ります。設定値と戻し方は
[docs/BACKUP.ja.md](BACKUP.ja.md) にまとめました。

**取ったものはホスト内の `postgres_backups` ボリュームにしかありません。**
ホストの外へ運ぶ手順は同じ文書の 5. にあります。ここをやらない限り、ディスクが
死んだ日にバックアップも一緒に死にます。

---

---

## 5. 環境変数（最低限）

### 5.1 Discord Bot（`sycs-voldemort`。Rust の `rust/apps/bot`）

| 変数 | 必須 | 説明 |
|---|---|---|
| `DISCORD_BOT_TOKEN` | Yes | Bot トークン |
| `METALPRICE_API_KEY` | 推奨 | 金属価格 API |
| `GROQ_API_KEY` | 任意 | AI の控え。会話・投稿の判定・metalprice の週次予測で、Workers AI（下の `WORKERS_AI_*`）が使えないときに尋ねる（`sycs-voldemort-web`にも設定要） |
| `NEWS_TRUSTED_DOMAINS_ADD` | 任意 | Bot と管理画面（開発者パネルの「ニュースの試し送り」）が読む。ニュースを送ってよい媒体に足すドメイン（カンマか空白で区切る。そのドメインとサブドメインを許す）。既定の一覧は `rust/apps/bot/src/news_source.rs` の `DEFAULT_TRUSTED_DOMAINS`（全国紙・通信社・在京テレビ局・海外の通信社・経済誌・公的機関など。Yahoo! ニュースは個人の寄稿も載るので入れていない）。`*` を書くと絞らない |
| `NEWS_TRUSTED_DOMAINS_REMOVE` | 任意 | 既定の一覧から外すドメイン（書き方は上と同じ） |
| `CHAT_MODEL` | 任意 | AI の会話（応答チャンネル）に使う Groq のモデル（既定 `openai/gpt-oss-120b`）。Groq の回数の上限は組織 × モデルごと（gpt-oss 系は 1 日 100 回・1 分 10 回・1 分 8K トークン・1 日 200K トークン）なので、ほかの用途と枠を分けたいときに変える |
| `WORKERS_AI_API_TOKEN` | 任意 | Bot・Web。AI を使うところ（投稿の判定・会話・相場の予測）を、どれも Groq の先に Cloudflare Workers AI へ尋ねるための API トークン。Cloudflare の画面の「API トークン」で、権限を「アカウント / Workers AI / 読み取り」だけにして作る。空なら Groq だけに尋ねる。無料枠は 1 日 10,000 Neurons で、全部の用途で分け合う（日本時間の 9:00 に戻る。1 回に使う量は [DESIGN.ja.md](DESIGN.ja.md) の 13.）。使い切ったら Groq に尋ねる |
| `WORKERS_AI_ACCOUNT_ID` | 任意 | 上のトークンを作った Cloudflare のアカウント ID（16 進の 32 桁）。トークンと両方そろったときだけ使う |
| `MODERATION_WORKERS_AI_MODEL` | 任意 | 投稿の判定に Workers AI で使うモデル（既定 `@cf/cloudflare/clef-2`）。同じ形で答える Clef のモデルだけが使える |
| `CHAT_WORKERS_AI_MODEL` | 任意 | AI の会話に Workers AI で使うモデル（既定 `@cf/openai/gpt-oss-120b`） |
| `MODERATION_MODEL` | 任意 | 投稿の判定に使う Groq のモデル（既定 `openai/gpt-oss-20b`）。考え方は `CHAT_MODEL` と同じ。尋ねるのは、リンクか添付がある・文字の偽装がある・スパムの条件に当たった・参加 7 日未満か新しいアカウントの投稿だけ（[DESIGN.ja.md](DESIGN.ja.md) の 9.1）。Web の予測のモデルは `FORECAST_LLM_MODEL`（Web に設定する） |
| `MODERATION_FALLBACK_MODEL` | 任意 | `MODERATION_MODEL` が回数の上限に当たったときに、投稿の判定を尋ね直すモデル（既定 `qwen/qwen3.8-27b`。上限はモデルごとなので、別の 100 回を使う）。`MODERATION_MODEL` と同じモデルを書くと、尋ね直さない |
| `GROQ_MAX_CONCURRENT_REQUESTS` | 任意 | Groq呼び出しの用途別(会話/モデレーション/ニュース要約/metalprice予測)同時実行数上限（既定 `3`）。Bot・管理画面・Web が同じ読み方で使う（`rust/crates/sycs-core/src/groq.rs`） |
| `GROQ_MIN_REQUEST_INTERVAL_SECONDS` | 任意 | Groq呼び出しの用途別最小間隔秒（既定 `0.25`） |
| `GROQ_MAX_RETRIES` | 任意 | Groqが429(レート制限)を返した際の最大リトライ回数（既定 `2`）。**長い 429（1 日の上限〔本文に `per day`〕か、待ちの指示が `GROQ_MAX_RETRY_AFTER_SECONDS` を超えるもの）は再試行せず**、そのモデルを言われた待ちのあいだ（上限 1 時間）呼ばない。止めている間の呼び出しは送らずに失敗にする（プロセスごとに数える） |
| `GROQ_MAX_RETRY_AFTER_SECONDS` | 任意 | 429 の `Retry-After` に従って待つ長さの上限（秒、既定 `30`）。これより長い待ちの指示は、待たずに諦め、そのモデルを止める（上の行） |
| `GROQ_RETRY_BASE_DELAY_SECONDS` | 任意 | 429リトライの基準待機秒(指数バックオフ、`Retry-After`ヘッダが無い場合に使用、既定 `2.0`) |
| `GROQ_RETRY_MAX_DELAY_SECONDS` | 任意 | 429リトライ待機秒の上限（既定 `20.0`） |
| `GROQ_PROXY` | 任意 | Groq へ送るときだけ通すプロキシ（`http://ホスト:ポート`。既定は空＝直に送る）。本番のグローバル IP は Groq に断られる（鍵が無くても 403 `Access denied. Please check your network settings.`）ので、Cloudflare WARP のプロキシの HTTP の口を書く。`socks5://` は使えない。Discord など、ほかの外向きの通信は通さない。Bot・管理画面・Web の 3 つが読む。k3s の本番は `overlays/prod` が warp-proxy（wireproxy）に向けている（`docs/K8S.ja.md` の 3.5） |
| `NEWS_PROXY` | 任意 | Bot がニュース（Google News の RSS）を取るときだけ通すプロキシ（`http://ホスト:ポート`。既定は空＝直に取る）。本番の出口の IP は Google News に 429 で断られるので、k3s の本番は `overlays/prod` が warp-proxy に向けている。Bot は RSS をブラウザの名前で、フィードのあいだを 5 秒空けて取る。フィードごとに区切りから 0〜9 分ずらして取りに行く（同じ 1 分に重ならないように）。プロキシ経由で 429 のときは家の回線から 1 回だけ取り直し、それでも 429 ならその回の巡回を打ち切って次の巡回で取り直す。記事の概要を取るとき（Google への問い合わせと、記事のページ）もこのプロキシを通し、Google に 429、媒体のサイトに 403・429 で断られたら家の回線から取り直す |
| `TURNSTILE_SITE_KEY` | 任意 | Web。Push 通知の登録の前のボット除け（Cloudflare Turnstile）の公開のキー。秘密のキーと組で使う（k3s の本番は `overlays/prod` に入れてある） |
| `TURNSTILE_SECRET_KEY` | 任意 | Web。Turnstile の秘密のキー。**空なら確かめない**（公開のキーも画面へ渡さない）。入れると、`POST /api/push/subscribe` は見出し `X-Turnstile-Token` のトークンを Cloudflare の Siteverify に確かめてから登録する（無い・失敗は 403、確かめられなければ 503） |
| `VIRUSTOTAL_API_KEY` | 任意 | URL/ファイルスキャン |
| `VT_MAX_DOWNLOAD_BYTES` | 任意 | VTスキャン時の最大ダウンロードサイズ（既定 `20971520` = 20MB） |
| `SETTINGS_DIR` | 任意 | ログ（`logs/`）と DJAudio の置き場（`djaudio_cache/`）の親。compose では `/app/data`（ボリューム） |
| `SETTINGS_LOAD_TIMEOUT_SECONDS` | 任意 | 起動のときに、設定の最初の読み込みを待つ秒数（既定 `30`）。過ぎても読めなければ Bot は止まる（空の設定では動かない） |
| `SETTINGS_PG_POLL_SECONDS` | 任意 | 設定の版番号を確かめる間隔（既定 `30`）。通常は変更の通知が数十ミリ秒で届き、これは通知を取りこぼしたときの保険 |
| `SETTINGS_LOCK_TIMEOUT_SECONDS` | 任意 | 設定の書き込みの排他を待つ秒数（既定 `10`） |
| `BOT_BACKGROUND_WORKER` | 任意 | `true/false`。定期ジョブ（ニュース・スティッキー・地震監視・ユーザー状態の同期と定期修復など）の実行ノードかどうか（既定 `true`）。動かすのは Discord につないだ Bot（下の担当）だけなので、`BOT_LEADER_ELECTION` が真なら全部の Bot で `true` のままにする（`false` の Bot が担当になると、どこでも定期ジョブが動かない） |
| `BOT_LEADER_ELECTION` | 任意 | `true/false`。Bot を何台動かしても、Discord のゲートウェイにつなぐのを 1 つ（担当）にするか（既定 `true`。[DESIGN.ja.md](DESIGN.ja.md) の 4.5）。担当は `RUNTIME_POSTGRES_DB` の advisory lock と `bot_leader` 表で決める。**担当になれるまで・`sycs_runtime` に届かない間は、Discord につながずに待つ。** 担当は `sycs_runtime` で（`BOT_LEADER_GRACE_SECONDS` − 10 秒）確かめられないと、Discord から抜けて止まる（終了コード `3`。compose・k8s が起こし直す）。`BOT_ONLY_GUILD_ID` を付けた Bot は、これに関係なく加わらない |
| `BOT_LEADER_GRACE_SECONDS` | 任意 | 前の担当が「下りた」と書かずに居なくなったとき（落ちた・殺された）、次の Bot がつなぐまで空ける秒数（既定 `45`、下限 `30`・上限 `600`）。前の担当が自分から抜ける時間。前の担当が止める合図で行儀よく抜けた・記録が無い・同じホスト名・最後の確かめからこの秒数以上経っている、のときは待たない |
| `USER_STATE_POSTGRES_DSN` | 任意 | ユーザー状態監査DB接続先をDSNで直指定 |
| `USER_STATE_POSTGRES_HOST`/`USER_STATE_POSTGRES_PORT`/`USER_STATE_POSTGRES_DB`/`USER_STATE_POSTGRES_USER` | 任意 | ユーザー状態監査DB接続先（既定DB名: `user_state_audit`） |
| `USER_STATE_POSTGRES_PASSWORD` or `USER_STATE_POSTGRES_PASSWORD_FILE` | 任意 | ユーザー状態監査DBパスワード |
| `RUNTIME_POSTGRES_DB` | 任意 | プロセスをまたいで受け渡す状態の DB の名前（既定 `sycs_runtime`。英数字と `_` だけ。[DESIGN.ja.md](DESIGN.ja.md) の 2.2）。compose の初期化のコンテナ（`postgres-user-state-init`）が無ければ作り、バックアップが取る。つなぎ方は共通の `POSTGRES_*`（`USER_STATE_POSTGRES_*` は見ない）。いま使っているのは Bot だけ（ゲートウェイにつなぐ担当の決め方。`BOT_LEADER_ELECTION`） |
| `USER_STATE_SYNC_ON_READY` | 任意 | 起動時にDiscord状態をDBへ同期（既定 `true`。`BOT_BACKGROUND_WORKER=true` のノードだけが行う） |
| `USER_STATE_SYNC_DELAY_SECONDS` | 任意 | 起動時同期の遅延秒（既定 `20`） |
| `USER_STATE_SYNC_GUILD_PAUSE_SECONDS` | 任意 | ギルド間同期の待機秒（既定 `1.0`） |
| `USER_STATE_SYNC_MAX_MEMBERS_PER_GUILD` | 任意 | 同期時の取得メンバー上限（`0`で無制限） |
| `USER_STATE_AUTO_REPAIR_ENABLED` | 任意 | 定期自動修復ループを有効化（既定 `true`。`BOT_BACKGROUND_WORKER=true` のノードだけが行う） |
| `USER_STATE_AUTO_REPAIR_INTERVAL_SECONDS` | 任意 | 定期修復の実行間隔秒（既定 `1800`） |
| `USER_STATE_AUTO_REPAIR_START_DELAY_SECONDS` | 任意 | 起動後、最初の定期修復までの待機秒（既定 `180`） |
| `USER_STATE_AUTO_REPAIR_MAX_ROWS_PER_GUILD` | 任意 | 1ギルドあたりの整合性修復対象上限（既定 `50000`） |
| `USER_STATE_AUTO_REPAIR_WRITE_EVENTS` | 任意 | 定期の同期（30 分ごと）でも、見つけた違い（記録に無かった人・BAN・抜けていた人）を履歴に書く（既定 `true`。違いが無ければ書かない） |
| `USER_STATE_RETENTION_DAYS` | 任意 | 状態監査履歴の保持日数（既定 `3650` ＝10年）。**10年は下限でもあり、これより短くはできない**（監査履歴のため）。短い値を設定しても `3650` に丸められ、警告がログに出る |
| `USER_STATE_CLEANUP_INTERVAL_SECONDS` | 任意 | 古い履歴削除の実行間隔秒（既定 `21600`） |
| `GUILD_SETTINGS_ABANDONED_AFTER_DAYS` | 任意 | 放棄されたギルド設定を掃除するまでの日数（既定 `3650` ＝10年）。**Bot がそのサーバーに居ないこと**と併せて両方を満たしたときだけ消す。居るサーバーの設定は何年経っても消えない |
| `LOG_RETENTION_DAYS` | 任意 | `data/logs/` の保管日数（既定 `3650` ＝10年）。日付で1日1ファイルに回し、回した分は gzip で畳む。減らしても即座には消えず、次に日付が変わったときの掃除で超過分がまとめて消える |
| `LOG_DB_RETENTION_DAYS` | 任意 | （管理画面が読む）`sycs_runtime`（`RUNTIME_POSTGRES_DB`）の表 `app_log` に置くログの期限（日数。既定 `30`、下限 `1`）。Bot・管理画面・Web は、`data/logs/` に書くのと同じ JSONL の行を、この表へも送る（開発者パネルの「ログ」は表に行があれば表を読む。[DESIGN.ja.md](DESIGN.ja.md) の 2.2）。表は UTC の日ごとに区分けし、今日と明日の区分けを作るのと、これより前の日を区分けごと落とすのは、管理画面の担当 1 台が 1 日 1 回。ファイルの保管（`LOG_RETENTION_DAYS`）とは別。縮めると、次の手入れ（日付が変わってから最初の確かめ、または管理画面の起動）で超えた日がまとめて消える |
| `BOT_STATUS_INTERVAL_SECONDS` | 任意 | ステータス欄（Ping・CPU・MEM）を書き換える間隔（既定 `20`、下限 `5`）。変わったときだけ送る |
| `BOT_SYNC_COMMANDS` | 任意 | 起動のたびにスラッシュコマンドの定義を Discord に登録し直すか（既定 `true`） |
| `METRICS_REPORT_INTERVAL_SECONDS` | 任意 | 死活と数を Valkey へ置く間隔（既定 `30`、下限 `1`。管理画面・Web・配信も同じ変数） |
| `METRICS_INSTANCE` | 任意 | 死活の心拍（`sycs:metrics:hb:<app>:<台>`）の台の名前（管理画面・Web・配信も同じ変数）。無ければ `HOSTNAME`（compose はコンテナの ID、k8s は Pod 名）、それも無ければ前の版の名前（`bot`・`web-<PID>` など）。**compose・k8s では設定しない**。[MONITORING.ja.md](MONITORING.ja.md) の 3. |
| `TRUSTED_PROXY_CIDRS` | 任意 | （管理画面・Web・配信が読む。Bot は読まない）`X-Forwarded-For` を信じてよいプロキシの帯域（既定 `127.0.0.1/32,::1/128,172.16.0.0/12`）。既定に Docker のブリッジ帯域が入っているのは、compose 構成ではプロキシから見た接続元がブリッジゲートウェイ（`172.19.0.1` 等）になるため。**LAN でよく使う `192.168.0.0/16` と `10.0.0.0/8` は入れていません**（ポートを公開するので、同じ LAN から直接叩いて偽装できてしまうため）。その構成なら明示してください。信頼していない相手から `X-Forwarded-For` が来たときは、何を足せばよいかを1回だけ警告に出します。|
| `DJAUDIO_BASE_URL` | DJAudio時推奨 | MP3 配信 URL ベース。未設定時は `http://localhost:5001` になり配信リンクが外部から開けなくなるため、本番では必ず外部到達可能な URL を設定すること（未設定/localhostのままだと起動時ログと `/djaudio status` に警告が出る） |
| `DJAUDIO_FFMPEG_PATH` | 任意 | ffmpeg 実行ファイルを明示指定（イメージには apt の ffmpeg が入っているので、ふつうは要らない） |
| `DJAUDIO_MAX_FILE_BYTES` | 任意 | DJAudio の 1 ファイルの上限（バイト。既定 `209715200`＝200MiB、下限 `1`）。できた MP3 がこれを超えたら、配信に入れず「ファイルが大きすぎて配信できぬ（上限 …MB）」と返す |
| `DJAUDIO_CACHE_MAX_TOTAL_BYTES` | 任意 | DJAudio の置き場（`sycs_runtime` の表）の合計の上限（バイト。既定 `5368709120`＝5GiB、下限 `1`）。超えたら、Bot の 60 秒ごとの掃除で、期限の近いものから、リンクを載せた Discord のメッセージごと消す。`DJAUDIO_MAX_FILE_BYTES` より小さくしないこと |
| `TTS_BASE_URL` | TTS使用時必須 | （Bot・管理画面）読み上げの合成の API（[Style-Bert-VITS2](https://github.com/litagin02/Style-Bert-VITS2) の `server_fastapi.py`）の場所（既定 `http://localhost:5000`。本番は CT tts-01。例 `http://tts-01.prod.dc1.kawasaki-n3t.f5.si:5000`）。認証は無い（tts-01 は DC の VLAN の中に置く）。2026-12-21 に Mac 専用の「OSX TTS API」から替えた（前の `:8080` の API には対応しない）。合成は `POST /voice`、声の一覧は `GET /models/info` |
| `TTS_DEFAULT_VOICE` | 任意 | （Bot）既定の声。「モデル名」（model_assets の下のディレクトリの名前）か「モデル名/スタイル」。声の設定が無いサーバー・利用者と、一覧に無い声（前の Mac の `Kyoko` など。設定は書き換えない）は、この声で読む。空なら `TTS_VOICES` の最初、それも空なら番号 0 のモデルの `Neutral`（無ければ最初のスタイル） |
| `TTS_VOICES` | 任意 | （Bot・管理画面）使わせる声。カンマ区切りの「モデル名」か「モデル名/スタイル」（「モデル名」だけなら、そのモデルの `Neutral` だけ）。空なら全部。モデルは最初に使うときに GPU に読み込まれる（1.4〜3 秒）ので、全部を使わせると VRAM が足りなくなる。外の声は既定の声で読み、/tts の補完と設定パネルの選択肢にも出さない。Bot と管理画面で同じ値にする |
| `TTS_MAX_CHARS` | 任意 | （Bot）1 回に合成へ送る文字数の上限（既定 `100`、下限 `1`・上限 `1000`）。tts-01 の `config.yml` の `server.limit` と同じにする（超えると 422 で読めない）。長い発言は、文の切れ目（。！？!? と改行、無ければ 、や空白、それも無ければ上限の文字数）で分けて順に合成し、順に鳴らす。`server.limit` は 100 のままにする（200 文字を超えると tts-01 の GPU のメモリが足りず 500 になる） |
| `METALPRICE_CACHE_TTL_SECONDS` | 任意 | 金属価格APIの呼び出し結果をキャッシュする秒数（既定 `1800` = 30分）。無料枠APIの呼び出し過多を防ぐ |

ギルドごとの設定は、Postgres（`USER_STATE_POSTGRES_DB` の `bot_settings_guild` 表）にあります。表は、Bot か管理画面が
最初に起動したときに無ければ作ります。`SETTINGS_BACKEND`・`SETTINGS_LOCK_STALE_SECONDS`（設定をファイルに置いていた
ころの変数）は読まれません。

セキュリティの判定のしきい値（`SECURITY_TIMEOUT_*`・`SPAM_*`・`VC_RAID_*`・`NEW_ACCOUNT_THRESHOLD_DAYS`・
`VT_ANALYSIS_TIMEOUT_SECONDS`・`GROQ_MAX_RETRY_AFTER_SECONDS`）は、`docker-compose.yml` の `sycs-voldemort` の
ところに、既定と意味が書いてあります。

本番の Bot のトークンで、手元から 1 つのサーバーだけを相手に確かめるための変数もあります（**本番では設定しない**）:
`BOT_ONLY_GUILD_ID`（そのサーバーのイベントだけを扱う。ステータス欄も書き換えない。ゲートウェイにつなぐ担当の決め方にも加わらない）・`BOT_COMMANDS_ENABLED`・
`BOT_DEV_SIGNALS_ENABLED`・`BOT_PROCESS_NAME`。

### 5.2 管理 UI（`sycs-voldemort-admin`。Rust の `rust/apps/admin`）

| 変数 | 必須 | 説明 |
|---|---|---|
| `DISCORD_BOT_TOKEN` | Yes | Bot API 呼び出しに使用 |
| `DISCORD_CLIENT_ID` | Yes | OAuth クライアントID |
| `DISCORD_CLIENT_SECRET` | Yes | OAuth クライアントシークレット |
| `DISCORD_REDIRECT_URI` | Yes | OAuth リダイレクトURL |
| `DISCORD_OAUTH_PROMPT` | 任意 | `none` / `consent` を明示したい場合に指定（未指定時はDiscord既定挙動） |
| `ADMIN_FLASK_SECRET_KEY` | 任意 | セッション署名キー。未設定時は `user_state_audit` の `admin_session_secret` 表の鍵を使う（表が空なら `SETTINGS_DIR/.admin_session_secret` を取り込み、それも無ければ初回起動時に自動生成して表に保存。ファイルにも写す）。表に置くので、複数コンテナ構成でも全ノードが同じ鍵になる |
| `ADMIN_PORT` | 任意 | デフォルト `5001`（外からは nginx を通して届く。このコンテナはホストに口を出さない） |
| `FLASK_SECURE_COOKIES` | 推奨 | `true/false`（既定 `false`）。https で公開しているなら `true`（Cookie に Secure が付き、HSTS を出す）。配信と nginx にも同じ値が渡る |
| `TRUSTED_PROXY_CIDRS` | 任意 | 上の表を参照。nginx のコンテナの帯域が入っていること |
| `METRICS_ALLOWED_CIDRS` | 任意 | `/metrics` を読める接続元（既定 `127.0.0.1/32,::1/128,172.16.0.0/12`）。[MONITORING.ja.md](MONITORING.ja.md) の 5. |
| `METRICS_FORGET_AFTER_SECONDS` | 任意 | 最後の報告からこれより古い台の心拍を、監視の担当が Valkey から消す（既定 `3600`、下限 `60`）。app のいちばん新しい台は残す（`sycs_up` を 0 で見せ続けるため）。[MONITORING.ja.md](MONITORING.ja.md) の 3. |
| `USER_STATE_POSTGRES_DSN` | 任意 | ユーザー状態監査DB接続先をDSNで直指定 |
| `USER_STATE_POSTGRES_HOST`/`USER_STATE_POSTGRES_PORT`/`USER_STATE_POSTGRES_DB`/`USER_STATE_POSTGRES_USER` | 任意 | ユーザー状態監査DB接続先（既定DB名: `user_state_audit`） |
| `USER_STATE_POSTGRES_PASSWORD` or `USER_STATE_POSTGRES_PASSWORD_FILE` | 任意 | ユーザー状態監査DBパスワード |
| `DEV_USER_ID` | 任意 | 開発者パネル（`/admin/dev`）にアクセスできる Discord ユーザーID。**未設定時はパネル全体が 404 で無効化される** |

### 5.3 Web トラッカー（`sycs-voldemort-web`。Rust の `rust/apps/web`）

| 変数 | 必須 | 説明 |
|---|---|---|
| `WEB_PORT` | 任意 | デフォルト `8000`（外からは nginx を通して届く。このコンテナはホストに口を出さない） |
| `WEB_SCHEDULER_ENABLED` | 任意 | `true/false`。日次更新/Push通知ジョブを実行するか（既定 `true`） |
| `WEB_SCHEDULER_LOCK_CHECK_SECONDS` | 任意 | 定期ジョブの担当ロックを見張る間隔（秒、既定 `60`、最小 `5`）。担当の接続が切れたら取り直し、担当が居なくなったら、同じ DB につないだ他の Web が引き継ぐ |
| `METAL_AUTO_REPAIR_ENABLED` | 任意 | `true/false`。metalprice DBの定期自動修復を実行するか（既定 `true`） |
| `METAL_AUTO_REPAIR_INTERVAL_MINUTES` | 任意 | 自動修復の実行間隔（分、既定 `30`）。delta_from_previous・metal_codeの整合性チェックは外部APIを消費しない純粋なローカル計算のため、範囲を絞らず常に全履歴が対象 |
| `METAL_AUTO_REPAIR_FORCE_FORECAST_REFRESH` | 任意 | 各修復時に予測キャッシュ再生成を強制（既定 `false`） |
| `METAL_REPAIR_RETRY_COOLDOWN_HOURS` | 任意 | 本日分の価格データ欠損を検知した際、API再取得を再試行するまでのクールダウン時間（時間、既定 `6`）。MetalpriceAPIの無料枠(月100回)を無条件リトライで食いつぶさないための制限 |
| `FORECAST_REFRESH_EXTRA_HOURS_JST` | 任意 | 週次予測を日中に強制リフレッシュするJST時刻（カンマ区切り、既定 `6,12,18`）。0時分はJST 00:00の日次スナップショットジョブが既にカバーしているため対象外。以前は毎時(1日24回)リフレッシュしGroq/ニュースRSS/為替APIを浪費していたため間引いた |
| `FORECAST_WORKERS_AI_MODEL` | 任意 | 予測のAI判定に Workers AI で使うモデル（既定 `@cf/cloudflare/clef-2`）。Clef のモデルだけが使える。`FORECAST_LLM_*` のモデル・トークン上限・推論の深さは Groq に尋ねるときのもの |
| `FORECAST_SUMMARY_WORKERS_AI_MODEL` | 任意 | 「予測の根拠」の要約に Workers AI で使うモデル（既定 `@cf/openai/gpt-oss-120b`） |
| `FORECAST_LLM_WEIGHT` | 任意 | AI判定のスコア×確信度が予測日次リターンに反映される係数（既定 `0.008`）。heuristic_daily_returnのclamp(±4%/日)は別途維持される |
| `FORECAST_HISTORY_WINDOW_MIN_DAYS` | 任意 | 予測区間の推定に使う価格履歴の日数（既定 `120`）。重複ありの7日リターンを集めるため、長いほど経験分位点が安定する |
| `FORECAST_INTERVAL_PROB` | 任意 | 予測区間の名目確率（既定 `0.8` = 80%区間） |
| `FORECAST_TILT_MAX_PCT_PER_DAY` | 任意 | 中心値の傾きの上限（%/日、既定 `0.15`）。時系列外挿に予測力が無いと実測で判明したため、外部シグナルが中心を動かせる幅を厳しく制限する |
| `FORECAST_LEARN_WEIGHTS` | 任意 | `true/false`。為替・ニュース・AI判定を、過去に当たったぶんだけ予測に使うか（既定 `true`）。`false` なら、いつもそのまま使う。材料の記録はどちらでも残す |
| `FORECAST_WIDTH_REFERENCE_PCT` | 任意 | 信頼度を区間の狭さから求めるときの基準（既定 `12.0`）。7日の片側幅がこの%なら幅由来の寄与が0になる |
| `FORECAST_INTERVAL_WIDTH_MULTIPLIER` | 任意 | 予測区間の幅にかける補正係数の**上限**（既定 `1.35`、サンプルが少ない局面で適用）。重複ありの7日リターンは強く自己相関するため標本分位点が裾を過小評価する。本番実データ102点で較正し、補正なし66.7%→補正後81.4%の被覆率になった |
| `FORECAST_INTERVAL_WIDTH_MULTIPLIER_MIN` | 任意 | 同係数の**下限**（既定 `1.10`）。7日リターンが43本→150本と増えるにつれ上限からこの値まで逓減する。固定のままだとデータ蓄積に伴い被覆率が名目80%に対し91%まで広がってしまうため |
| `FORECAST_SUMMARY_ENABLED` | 任意 | `true/false`。「予測の根拠」の専門的な箇条書きをAIで平易な要約文に言い換えるか（既定 `true`）。scoring用の呼び出しとは別に、予測リフレッシュ1回につき+1回呼び出す |
| `FORECAST_SUMMARY_TIMEOUT_SECONDS` | 任意 | 上記要約呼び出しのタイムアウト秒数（既定 `20`） |
| `FORECAST_LLM_MAX_COMPLETION_TOKENS` | 任意 | AI判定呼び出しの生成トークン上限（既定 `3000`）。gpt-ossは推論モデルで**推論トークンもこの枠を消費する**ため、小さすぎるとcontentが空になりJSONパースが失敗する |
| `FORECAST_SUMMARY_MAX_COMPLETION_TOKENS` | 任意 | 根拠要約呼び出しの生成トークン上限（既定 `3000`）。同上 |
| `FORECAST_LLM_REASONING_EFFORT` | 任意 | Groq推論モデルの推論の深さ（既定 `low`）。空文字にするとパラメータ自体を送らずモデル既定に任せる |
| `FORECAST_FX_BETA_MIN_SAMPLES` | 任意 | 為替β（金属リターンのUSD/JPY感応度）を実データから推定するのに必要な最小サンプル日数（既定 `40`）。不足時は金属ごとのハードコード既定値へフォールバックする |
| `FORECAST_ACCURACY_GOOD_MAE_PCT` | 任意 | 直近平均絶対誤差がこの値以下なら信頼度を加点（既定 `1.5`) |
| `FORECAST_ACCURACY_BAD_MAE_PCT` | 任意 | 直近平均絶対誤差がこの値以上なら信頼度を大きく減点（既定 `6.0`) |
| `FORECAST_CONFIDENCE_CAP_WITHOUT_ACCURACY` | 任意 | 答え合わせ実績がまだ無い金属の信頼度上限（既定 `0.75`）。実績ゼロで高い信頼度を出す過信を防ぐ |
| `TRUST_CF_HEADERS` | 任意 | `true/false`。CFヘッダを信頼するか（既定 `false`） |
| `REQUIRE_CF_CONNECTING_IP` | 任意 | `true/false`。CFヘッダ必須化（既定 `false`） |
| `TRUSTED_PROXY_CIDRS` | 任意 | Forwardedヘッダを信頼するプロキシCIDR（既定 `127.0.0.1/32,::1/128,172.16.0.0/12`。上の表を参照） |
| `ALLOWED_HOSTS` | 推奨 | 受け付けるHost（例: `example.com,www.example.com`） |
| `PUSH_MAX_SUBSCRIPTIONS` | 任意 | Push購読上限（既定 `50000`） |
| `PUSH_ALLOWED_ENDPOINT_SUFFIXES` | 任意 | Push endpoint 許可ドメインサフィックス（カンマ区切り） |
| `POSTGRES_*` | 通常必要 | DB 接続設定 |

ここに無い環境変数は `docker-compose.yml` を参照してください（サービスごとに、渡しているものと既定が
書いてあります）。

metalprice 側の定期処理（日次更新/予測更新/自動修復/通知の配信）は、`sycs-voldemort-web` の中の
スケジューラで動きます。Web は 1 プロセスです。同じ DB につないだ Web を複数起こしても、PostgreSQL の
advisory lock を取れた 1 つだけが定期の仕事を受け持ちます（担当が止まれば、ほかが
`WEB_SCHEDULER_LOCK_CHECK_SECONDS` 以内に引き継ぎます）。定期の仕事を持たせたくないインスタンスは、
`WEB_SCHEDULER_ENABLED=false` にします。相場の表は、Web が最初に起動したときに無ければ作ります
（`WEB_SCHEDULER_ENABLED` に関係なく）。

### 5.4 マルチインスタンス運用の推奨

- Discord Bot を複数インスタンスで動かす場合:
  - 同じ `sycs_runtime` につないでいれば、Discord につなぐのは担当の 1 つだけ（`BOT_LEADER_ELECTION`、既定 `true`。
    ほかは待機して、担当が止まれば引き継ぐ）。定期ジョブも担当だけが動かすので、`BOT_BACKGROUND_WORKER` は全部 `true` のまま
  - **ホスト名（`HOSTNAME`）を Bot ごとに別にする**（compose のコンテナ・k8s の Pod は、もともと別。同じ名前の Bot を
    並べると、前の担当が「同じホスト名＝もう居ない」とみなされ、待たずにつなぐ）
  - `BOT_LEADER_ELECTION=false` で並べるなら、定期ジョブ担当 1 台だけ `BOT_BACKGROUND_WORKER=true`、それ以外は `false`
    （ゲートウェイには全部がつなぐので、同じイベントを台数ぶん扱う）
- Web トラッカーを複数インスタンス（別コンテナ/別ホスト）で動かす場合:
  - 同じ DB につないでいれば、定期の仕事は advisory lock を取れた 1 つだけが受け持つ（追加の設定は要らない）
  - 担当にしたくないインスタンスは `WEB_SCHEDULER_ENABLED=false`
- Reverse Proxy 配下で運用する場合:
  - `TRUSTED_PROXY_CIDRS` にプロキシCIDRを設定
  - Cloudflare 直下構成のみ `TRUST_CF_HEADERS=true` を有効化
  - 公開ドメインを `ALLOWED_HOSTS` に明示設定
- 管理UIは 1 つで動かす前提（1 プロセス。回数の制限と TPS をプロセスの中で数え、`/metrics` もそこから出る）。
  複数コンテナにするなら:
  - 全ノードで同じ `ADMIN_FLASK_SECRET_KEY` を明示設定（しないと、ノードごとに別の鍵になりログインが切れる）
  - 回数の制限は、ノードごとに数えることになる（上限が実質その倍通る）
- DJAudio-DL を複数ノードで使う場合:
  - ファイルは `sycs_runtime` の表にあるので、Bot・配信が同じ `sycs_runtime` につないでいれば、どのノードの配信からも
    開ける（配信は何台並べてもよい。期限切れを消すのは Discord につないだ Bot の担当だけ）
  - DB へ移す前に作ったリンク（`DJAUDIO_CACHE_DIR` の古い置き場）が残っている間だけは、nginx と配信を古い置き場の
    ボリュームと同じノードに置く（古いリンクが全部期限切れになれば要らない）
  - 配信（`sycs-voldemort-cdn`）は、Bot と同じ `POSTGRES_HOST`・`POSTGRES_PORT`・`POSTGRES_USER`・`POSTGRES_PASSWORD_FILE`
    と `RUNTIME_POSTGRES_DB` で `sycs_runtime` につなぐ（compose では渡してある）。届かなくても起動は止めず、その間は
    古い置き場に無いリンクに 503 の案内を返す

---
### 5.5 nginx（`sycs-voldemort-nginx`。`docker/nginx/`）

compose はふつう、上流の名前・許すホスト・HSTS だけを渡します（`docker-compose.yml` の `sycs-voldemort-nginx`）。
下の表の後ろの 3 つは、k8s（k3s）で動かすときのためのもので、**compose では渡しません**（イメージの既定が、いままでの
値です）。中身は `docker/nginx/sycs.conf.template` と `docker/nginx/15-sycs-env.envsh` の冒頭。

| 変数 | 既定 | 説明 |
|---|---|---|
| `SYCS_ADMIN_UPSTREAM`・`SYCS_WEB_UPSTREAM`・`SYCS_CDN_UPSTREAM` | `sycs-voldemort-admin:5001` など | 上流（名前:口）。compose では `NGINX_ADMIN_UPSTREAM` などから渡す。**k8s では FQDN で書く**（`sycs-voldemort-admin.<名前空間>.svc.cluster.local:5001`。nginx の resolver は resolv.conf の `search` を使わないので、短い名前は引けずに 502） |
| `SYCS_WEB_ALLOWED_HOSTS` | （compose は `ALLOWED_HOSTS` と同じ値） | nginx が自分で返す Web の答えで許すホスト |
| `SYCS_SECURE_COOKIES` | `false` | 管理画面の `FLASK_SECURE_COOKIES` と同じ値 |
| `SYCS_RESOLVER` | `127.0.0.11` | 上流の名前を引く DNS（Docker の中の DNS）。空か `auto` なら `/etc/resolv.conf` の最初の nameserver（IPv6 は `[ ]` で囲む）。k8s では `auto`。既定を `auto` にしないのは、compose の外（既定の bridge のネットワーク）で起こしたときに、ホストの DNS になってコンテナの名前が引けなくなるから |
| `SYCS_WORKER_PROCESSES` | `auto` | nginx の働き手の数（`auto` か 1 以上の数。ほかは起動しない）。k8s で CPU の上限を付けるなら、その数に合わせる |
| `SYCS_HEALTH_PORT` | `8081` | 死活の確かめ口（`GET /_nginx_health` に 204。上流には尋ねず、アクセスログにも出さない）。k8s の probe 用。1〜65535 で、5001・8000 以外。compose ではホストに出さない |

