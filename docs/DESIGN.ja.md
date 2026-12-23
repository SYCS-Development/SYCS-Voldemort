# 設計

[← README.ja.md に戻る](../README.ja.md)

この文書は「どう作られているか」と「なぜそう作ったか」を書く。
「何ができるか」は [FEATURES.ja.md](FEATURES.ja.md)、「どう使うか」は
[ADMIN.ja.md](ADMIN.ja.md) と [COMMANDS.ja.md](COMMANDS.ja.md)、
「どう建てるか」は [SETUP.ja.md](SETUP.ja.md)、「どう上げるか」は [UPGRADE.ja.md](UPGRADE.ja.md) にある。

アプリは全部 Rust で書いてある（`rust/` の下）。もとは Python（discord.py・FastAPI）で、2026-11 に機能ごとに
Rust へ移した。Rust のコードの説明に「Python の `services/xxx.py` の写し」とあるのは、その移し元を指す
（Python の最後の版は git のタグ `prod-9d8e163` にある）。

## 目次

- [1. 全体の形](#1-全体の形)
- [2. 状態をどこに置くか](#2-状態をどこに置くか)
- [3. プロセス間の連携](#3-プロセス間の連携)
- [4. Bot](#4-bot)
- [5. 設定の層](#5-設定の層)
  - [5.1 設定を書くときに、ほかの仕事を止めない](#51-設定を書くときにほかの仕事を止めない)
- [6. 管理画面](#6-管理画面)
- [7. 音声](#7-音声)
- [8. 音源の取り込みと配信（DJAudio）](#8-音源の取り込みと配信djaudio)
- [9. セキュリティ機能](#9-セキュリティ機能)
- [10. ユーザー状態監査](#10-ユーザー状態監査)
- [11. 通知系の機能](#11-通知系の機能)
- [12. 貴金属トラッカー](#12-貴金属トラッカー)
- [13. 外部サービスとの付き合い方](#13-外部サービスとの付き合い方)
- [14. 全体を貫く約束](#14-全体を貫く約束)
- [15. 検証](#15-検証)
- [16. 分かっている限界](#16-分かっている限界)

---

## 1. 全体の形

4 つのアプリ（Bot・管理画面・Web・配信）と、その前に立つ nginx が、1 つのデータディレクトリ・2 つの
データベース・Valkey を共有する（3 つ目のデータベース `sycs_runtime` は、受け渡しの置き場として作ってあるが、
まだ誰も使っていない。→ 2.2）。

```
Discord ──▶ Bot（rust/apps/bot）
              ├─ 設定・利用者の状態・依頼の表 ──▶ Postgres（user_state_audit）
              ├─ 死活と数 ─────────────────────▶ Valkey
              ├─ DJAudio のファイル ────────────▶ Postgres（sycs_runtime）
              └─ ログ ─────────────────────────▶ /app/data

ブラウザ ──▶ nginx :5001 ─┬─▶ 管理画面（rust/apps/admin） ──▶ Postgres（user_state_audit）・Valkey
                          ├── /static/ は nginx が返す（イメージに焼き込んだ webapp_admin/static）
                          └─▶ /dlaudio/ … 配信（rust/apps/cdn）がリンクを確かめ、Postgres（sycs_runtime）の
                                          表から流す（DB へ移す前のリンクは、nginx が /app/data/djaudio_cache から送る）

ブラウザ ──▶ nginx :8001 ─┬─▶ /api/…・/health … Web（rust/apps/web） ──▶ Postgres（metal_prices）・Valkey
                          └── /・/static/・/sw.js・/manifest.webmanifest は nginx が返す
```

| プロセス（コンテナ） | 入口 | 役割 |
|---|---|---|
| Bot（`sycs-voldemort`） | `rust/apps/bot`（`src/main.rs` → `src/handler.rs`） | Discord のイベント処理、スラッシュコマンド、常駐の仕事 |
| 管理画面（`sycs-voldemort-admin`） | `rust/apps/admin`（`src/main.rs` → `src/app.rs`・`src/routes.rs`） | 設定画面、利用者の状態、監視と `/metrics`、開発者パネル、SQL エディタ |
| Web（`sycs-voldemort-web`） | `rust/apps/web`（`src/main.rs` → `src/app.rs`・`src/background.rs`） | 貴金属価格トラッカー（公開 PWA）の API、日次の取り込み・週次予測・Web Push の定期の仕事 |
| 配信（`sycs-voldemort-cdn`） | `rust/apps/cdn` | `/dlaudio/` のリンクを確かめ、`X-Accel-Redirect` で nginx にファイルを送らせる |
| nginx（`sycs-voldemort-nginx`） | `docker/nginx/` | ホストの口（5001・8001）を受け、静的ファイルと Web の画面を返し、ほかを上の 3 つへ回す |

`docker-compose.yml` で立つのは上の 5 つと Postgres・Valkey・日次のバックアップ（`postgres-backup`）・
公開の稼働状況ページへ死活と応答時間を送る係（`statuspage-report`。[MONITORING.ja.md](MONITORING.ja.md) の 7.）、
それに初期化ジョブが 2 つ（`postgres-secret-init` がパスワードを作り、`postgres-user-state-init` が
`user_state_audit` と `sycs_runtime` のデータベースを作る。→ 2.2）。どのサービスも、CI が作って GHCR に置いたイメージを取ってくる
だけで、本番のサーバーでは何も作らない（イメージの選び方は [UPGRADE.ja.md](UPGRADE.ja.md) の 6.）。
ホストに口を出すのは nginx だけで、管理画面（5001）・Web（8000）・配信（5002）には、compose の中の
ネットワークからしか届かない。

### なぜプロセスを分けるか

Bot は Discord のゲートウェイに常時つながっていて、落とすと再接続に時間が
かかる。管理画面の再起動や重いクエリで Bot を巻き込みたくない。逆に、
Discord へ送る・VC へ繋ぐといった操作は Bot にしかできない。そこで
**「状態は共有し、操作は依頼で頼む」**形にしている（→ [3節](#3-プロセス間の連携)）。
Rust に移しても、この分け方は変えていない。

Web（貴金属トラッカー）は Discord を知らない。公開ページなので、Bot や
管理画面の都合で落ちてほしくない。`metal_prices` を読み書きするのは Web
だけで、Bot はそこを見ない（Bot の `/metal` は MetalpriceAPI を直接引く。Web の日次の取り込みも同じ
土台の `sycs_core::metal` を通るので、価格の取り方は 1 か所にまとまっている）。

### なぜ前に nginx を立てるか

- **中身がイメージを作るときに決まるものは、nginx が返す。** 管理画面の CSS・JS・アイコン、Web の
  `/static/` と画面（`index.html`・`sw.js`）がそれにあたる。Web の `index.html` と `sw.js` に入る版
  （`?v=` と `CACHE_NAME`）は、イメージを作るときに `docker/nginx/web_assets.sh` が中身のハッシュから
  書き込む（→ 12.5）。Rust のアプリは `/api/…`・画面の HTML・判断の要るものだけを返す
- **DJAudio のファイルは nginx が送る。** 配信（`rust/apps/cdn`）はリンクの印・期限・サーバーを確かめるだけで、
  中身は `X-Accel-Redirect` で nginx の内側の場所を指して送らせる（Range・大きいファイル・つなぎ直しは nginx に任せる）
- Web の圧縮（gzip）も nginx がする（`docker/nginx/sycs-web-gzip.conf`）

nginx が返すものも、もとの Python のアプリと同じ見出し・同じ答えにしてある（`docker/nginx/sycs.conf.template` の
冒頭。わざと違えたところは [UPGRADE.ja.md](UPGRADE.ja.md) の 4.）。

### 依存の向き
compose（いまの本番、1 台）と k8s（k3s。複数のノードへ分けるとき）は、同じ nginx のイメージを使い、環境変数だけを
変える（既定は compose の値。compose は渡さない）。入口の `docker/nginx/15-sycs-env.envsh` が、テンプレートを埋める前に
決め直して確かめる（[SETUP.ja.md](SETUP.ja.md) の 5.5）:

- **上流の名前を引く DNS**（`SYCS_RESOLVER`）: 既定は Docker の 127.0.0.11。k8s では `auto` を渡し、`/etc/resolv.conf`
  の最初の nameserver（クラスターの DNS）を使う。**nginx の resolver は resolv.conf の `search` を使わないので、k8s では
  上流（`SYCS_ADMIN_UPSTREAM` など）を FQDN で書く**（`sycs-voldemort-admin.<名前空間>.svc.cluster.local:5001`。短い名前は
  引けずに 502）。上流の名前はリクエストのたびに引く（上流が落ちていても nginx は起きる）のは compose と同じ
- **働き手の数**（`SYCS_WORKER_PROCESSES`。既定 `auto`）: k8s で CPU の上限を付けるなら、上限に合わせた数を渡す
  （`auto` はノードの CPU を数える）
- **死活の確かめ口**（`SYCS_HEALTH_PORT`。既定 8081）: `/_nginx_health` に 204 を返すだけの口（上流には尋ねず、
  アクセスログにも出さない）。k8s の probe 用で、compose ではホストに出さない
- **信じるプロキシの帯域**は nginx には書いていない（`real_ip` は使わず、`X-Forwarded-For` に直の相手を足して渡すだけ。
  決めるのはアプリの `TRUSTED_PROXY_CIDRS`・`METRICS_ALLOWED_CIDRS`）。k8s では nginx の Pod の帯域（k3s の既定
  10.42.0.0/16）が既定の 172.16.0.0/12 に入らないので、アプリの側に足す


```
  apps/bot   ──▶  sycs-core, sycs-text, sycs-imaging
  apps/admin ──▶  sycs-core, sycs-web
  apps/web   ──▶  sycs-core, sycs-web
  apps/cdn   ──▶  sycs-core, sycs-web
  sycs-web   ──▶  sycs-core
```

どれも `rust/` の下の 1 つの cargo のワークスペース（`rust/Cargo.toml`）。アプリ同士は依存しない
（Bot と管理画面は Postgres の表でつながる）。例外は 1 つだけで、管理画面は Bot のソースのうち serenity を
使わない 3 つのファイル（`rust/apps/bot/src/email_date.rs`・`html_unescape.rs`・`news_source.rs`）を `#[path]` でそのまま読む
（開発者パネルのニュースの試し送りが使う。同じものを 2 つ持たないため）。

土台の crate に置くのは、**どのプロセスから呼んでも同じであるべきもの**に限っている。

| 土台 | 中身 | 使う側 |
|---|---|---|
| `sycs-core` | 環境変数の読み方（`env`）・接続先（`db`）・ログ（`log`）・心拍と数（`metrics`）・ギルドごとの設定（`settings`）・依頼の表（`signals`）・利用者の状態の表の形（`user_state`）・URL の安全確認（`url_safety`）・期限つきキャッシュ（`ttl_cache`）・Cloudflare Workers AI（`workers_ai`）・Groq（`groq`）・MetalpriceAPI（`metal`）・ホストの CPU とメモリ（`host`）・Python の値の書き方の写し（`python_*`・`pyfloat`） | 4 つのアプリ全部 |
| `sycs-web` | HTTP の待ち受けと止め方・信頼するプロキシ（`TRUSTED_PROXY_CIDRS`）・パスの戻し方・要求の数・`/health`・`Host` の読み方・自分に 1 回尋ねる道具 | 管理画面・Web・配信 |
| `sycs-text` | 地震の画像の文字（Pillow 13.0.0 と画素まで同じ）と最大震度の札 | Bot |
| `sycs-imaging` | 図形・重ね合わせ・縮小・ぼかし（Pillow 13.0.0 の C のコードの写し） | Bot（震度の地図） |

`sycs-text` と `sycs-imaging` を Bot と別の crate にしてあるのは、画素を 1 つずつ回すので、テストのビルドでも
この 2 つだけ最適化を効かせるため（`rust/Cargo.toml` の `[profile.dev.package.*]`）。

---

## 2. 状態をどこに置くか

### 2.1 データディレクトリ

| 置き場 | 中身 | 読み書きする側 |
|---|---|---|
| `data/djaudio_cache/` | DB へ移す前に作った、配信するファイルと `<token>.json` の情報（新しいものは `sycs_runtime` の `djaudio_entry`・`djaudio_chunk` 表。→ 2.2・8節） | 期限まで、配信が確かめて nginx が送る。期限切れは Bot が消す。開発者パネルが一覧・削除。もう誰も書かない（DJAudio のその 2 で、nginx と配信のマウントごと外す） |
| `data/admin_monitor/heartbeat.json`・`incidents.jsonl` | 管理画面の死活とインシデントの写し（正は `sycs_runtime` の `monitor_heartbeat`・`admin_incident` 表。→ 2.2・6.6） | 管理画面（書き続ける。表に行が無い・届かないときと、古い版へ戻したときに読まれる。最初の巡回で 1 回だけ表へ取り込む） |
| `data/.admin_session_secret` | セッション署名キーの写し（正は `user_state_audit` の `admin_session_secret` 表。→ 2.2） | 管理画面（表が空なら取り込む。無ければ表の鍵で作る。古い版へ戻すときに読まれる） |
| `data/logs/` | 各プロセスのログ（日付で1日1ファイル・既定10年保管・回した分は gzip。`sycs_core::log`）。Bot・管理画面・Web は同じ JSONL の行を `sycs_runtime` の `app_log` 表へも送る（→ 2.2） | それぞれ |
| `data/settings.json` | 2026-11-25 より前の設定の置き場の名残。**どのプロセスも読まない**（→ 2.3） | — |

`data/` は Docker のボリューム `app_data` で、Bot・管理画面・Web・配信に `/app/data` として付く（nginx と
バックアップには読み取り専用で）。場所の解決は必ず `SETTINGS_DIR` を通す。Web Push の VAPID の鍵のファイルだけは
別のボリューム `shared_secrets` の `/shared/vapid` にある（正は `metal_prices` の `web_vapid_key` 表。→ 2.2・12.5）。

### 2.2 Postgres

**`metal_prices`**（Web が所有）

| テーブル | 中身 |
|---|---|
| `metal_price_daily` | 日次スナップショット（金・銀・プラチナの円/g） |
| `weekly_forecast_meta` | 週次予測1回ぶんのメタ（モデル種別、為替の出所、材料） |
| `weekly_forecast_daily` | その予測の日ごとの中心値と区間 |
| `forecast_accuracy_log` | 答え合わせ用。予測・実勢・区間に入ったか・ベースライン |
| `forecast_signal_log` | 予測のたびの材料（為替・ニュース・AI の判定）と、使った重み（Alembic の外の表。→ 12.4） |
| `push_subscription` | Web Push の購読 |
| `notification_dispatch` | 通知の送信記録（重複送信を防ぐ） |
| `alembic_version` | 表の形の版の印（いつも `0005`。下記） |
| `web_vapid_key` | Web Push の VAPID の鍵（1 行。Alembic の外の表。→ 2.4） |

**`user_state_audit`**（Bot と管理画面が共有）

| テーブル | 中身 |
|---|---|
| `user_state_current` | ユーザーごとの現在の状態（在籍 / 退出 / BAN 済み、ロール、権限） |
| `user_state_event` | 状態が変わった出来事の履歴（参加・退出・BAN・KICK・ロール変化） |
| `dev_signal` | 管理画面から Bot への依頼（→ 3節）。Bot が取り出すと消える |
| `bot_settings_guild`・`bot_settings_state` | ギルドごとの設定（→ 2.3） |
| `admin_session_secret` | 管理画面のセッションの秘密鍵（1 行。→ 2.4） |

**`sycs_runtime`**（プロセスをまたいで受け渡す状態。名前は `RUNTIME_POSTGRES_DB` で変えられる）

コンテナ同士がファイル（`app_data` のボリューム）で受け渡しているものを、1 つずつここへ移していく置き場。
ファイルの受け渡しは、全部のコンテナが同じホストの同じボリュームを付けていることが前提で、同じアプリを
何台にも分けて別のノードで動かす（k3s）と成り立たない。Postgres なら、どのノードからも同じものが見える。
いまの compose（1 台）でも、そのまま動く。

- 表は、移すものごとに、使うアプリが無ければ作る（上の 3 つと同じ決まり）。いまあるのは `bot_leader`
  （ゲートウェイにつなぐ Bot の担当の記録。1 行だけ。→ 4.5）と、管理画面の監視の控え（→ 6.6）:
  `monitor_heartbeat`（心拍。1 行）・`admin_incident`（インシデント。`incidents.jsonl` の 1 行を `line` にそのまま。
  `seq` の順に最後の 2000 行）・`backup_run`（バックアップ 1 回の結果。`status.json` と同じ文字を `status` に）・
  `runtime_import`（ファイルからの最初の取り込みを済ませた印）。移す予定のものは、DJAudio の音声
  （`djaudio_entry`・`djaudio_chunk`）・ログ（`app_log`。日ごとに分けた表）など
- 置くのは `metal_prices`・`user_state_audit` と同じクラスタ。つなぎ方は共通の `POSTGRES_*`（ユーザー名・
  パスワード・ホスト・ポート）と `RUNTIME_POSTGRES_DB`（`rust/crates/sycs-core/src/db.rs` の `runtime_url`・
  `runtime_pool`。束は 3 本と小さい）。`USER_STATE_POSTGRES_*` は見ない
- `user_state_audit` に入れない理由: あちらは消えると作り直せないもの（設定・利用者の履歴）の置き場で、毎日
  全部をバックアップする。受け渡しのものは大きく（音声・ログ）、消えても困らないものが多い。DB を分けておけば、
  大きさと消えてよさで扱いを分けられる
- **バックアップは、大きくて消えてよい表の中身を外す**（`docker/postgres-backup.sh`。表の形は取る）。
  `djaudio_chunk`・`djaudio_entry`（数日で消える音声。また作れる）と `app_log*`（ログ。保持が長く巨大）。
  ファイルだったころ、置き場の `djaudio_cache/` と `logs/` をバックアップから外していたのと同じ理由で、
  DB へ移しても毎日のダンプを膨らませない。戻したあとは、その表が空になるだけ（[BACKUP.ja.md](BACKUP.ja.md) の 1.）
- **ログ `app_log`**（`rust/crates/sycs-core/src/log_db.rs`）: Bot・管理画面・Web が、`data/logs/<名前>.jsonl` に書くのと
  同じ 1 行を `row` にそのまま入れて送る（ほかに `time`・`id`・`source`〔ファイルの名前〕・`instance`〔`HOSTNAME`〕・
  `level`・`level_no`・`category`・`logger`）。**ファイルにも書き続ける。** UTC の日ごとに区分けし（`app_log_pYYYYMMDD`。
  境目に当たらない行は `app_log_default`）、索引は `(source, time DESC, id DESC)`。期限を過ぎた日は区分けごと落とす
  （行を 1 つずつ消すより軽く、表が膨らんだまま残らない）。書く側は上限つきの列（1 万行）に入れるだけで待たず、
  背景の書き手が 1 秒ごと・500 行ごとにまとめて足す（`UNNEST`）。あふれた分と、3 回試して届かなかった分は捨てて、
  1 分に 1 回まで知らせる（ファイルにだけ出る）。**書き手自身と sqlx のログは送らない**（DB が落ちたときに、
  書けないという知らせで自分を詰まらせない）。束ができる前のログは列に溜める。今日と明日の区分けを作るのと、
  `LOG_DB_RETENTION_DAYS`（既定 30）日より前の日を落とすのは、管理画面の担当 1 台（advisory lock。鍵 721045801）が
  1 日 1 回（区分けを作るときに、その日の行を `app_log_default` から移す。管理画面が止まっていても、行は
  `app_log_default` に入るので失われない）。開発者パネルは、表にその `source` の行があれば表の新しい 20000 行を
  古い順に並べ直し、ファイルの行と同じ読み方・絞り方に通す（無い・3 秒で読めなければファイル）。台（`instance`）では
  まだ絞れない。配信（cdn）は、まだ送らない（DB の設定を持っていない）

- **DJAudio `djaudio_entry`・`djaudio_chunk`**（`rust/crates/sycs-core/src/db/djaudio.rs`）: 配信するファイル。札
  （`djaudio_entry`。いままでの `<token>.json` の項目〔印・`guild_id`・題・元の URL・ファイル名・拡張子・種類・期限・
  リンクを載せたメッセージ〕と、大きさ・塊の大きさ・作った時刻）と、本体を 1MiB ずつに切った塊（`djaudio_chunk`。
  `ON DELETE CASCADE`・`STORAGE EXTERNAL`）。Bot が札と塊を 1 つの取引で入れ、配信が読み、**消すのは Bot の担当だけ**
  （期限切れと、合計の上限 `DJAUDIO_CACHE_MAX_TOTAL_BYTES` を超えた分。→ 8節）。表を作るときの advisory lock の鍵は
  721045901

担当を 1 つに決める仕組み（advisory lock。→ 3.2）は `sycs_core::leader` にあり、Web のほかのアプリも
同じ形で使える（Bot はこれで、ゲートウェイにつなぐのを 1 つにしている。→ 4.5）。

データベースそのものは compose が作る（`postgres` の `POSTGRES_DB` と、`postgres-user-state-init`）。
表は、それを使うアプリが**無ければ作る**。

| 表 | 作る所 | いつ |
|---|---|---|
| 相場の 6 表と `alembic_version` | Web（`rust/apps/web/src/schema.rs`） | 起動のとき、表が 1 つも無い DB にだけ |
| `user_state_current`・`user_state_event` | Bot と管理画面（`rust/crates/sycs-core/src/user_state.rs` の `DDL`） | 最初に使うとき。表が消えたなどの失敗でも作り直して 1 回やり直す |
| `dev_signal` | Bot（依頼の巡回の最初）と管理画面（`sycs_core::signals::ensure_table`） | 同上 |
| `bot_settings_guild`・`bot_settings_state` | Bot と管理画面（`sycs_core::settings::ensure_tables`） | 起動して設定を読む前 |
| `admin_session_secret` | 管理画面（`rust/apps/admin/src/secret.rs`） | 起動のとき（環境変数の鍵が無ければ） |
| `web_vapid_key` | Web（`rust/apps/web/src/push/vapid_table.rs`） | 起動のとき（環境変数の鍵が無く、自動で作るとき）。`IF NOT EXISTS` |
| `forecast_signal_log` | Web（`rust/apps/web/src/forecast/learning.rs`） | 予測を作り直すとき。`IF NOT EXISTS` |
| `app_log`・`app_log_default`（`sycs_runtime`） | Bot・管理画面・Web（`sycs_core::log_db` の `ensure_schema`） | 最初にログを書くとき。`IF NOT EXISTS` を、取引の advisory lock（鍵 721045802）の中で。日ごとの区分け（`app_log_pYYYYMMDD`）は管理画面の担当（鍵 721045801）が 1 日 1 回、今日と明日の分 |
| `djaudio_entry`・`djaudio_chunk`（`sycs_runtime`） | Bot・配信・管理画面（`sycs_core::db::djaudio` の `Store::ensure_schema`） | 最初に使うとき。`IF NOT EXISTS` を、取引の advisory lock（鍵 721045901）の中で。塊の列は、まだ EXTERNAL でなければ `SET STORAGE EXTERNAL` |
| `monitor_heartbeat`・`admin_incident`・`backup_run`・`runtime_import`（`sycs_runtime`） | 管理画面（`rust/apps/admin/src/monitor/runtime.rs`）。`backup_run` はバックアップ（`docker/postgres-backup.sh`）も | 最初に使うとき。`IF NOT EXISTS` を、取引の advisory lock（鍵 721045602）の中で（同時に作りに行っても落ちない）。`backup_run` の文は 2 か所にあり、同じであることを管理画面のテストが確かめる |

どのアプリも、ほかのアプリを待たずに立ち上がれるようにするため（Bot だけを別ホストで動かす構成でも、
空の DB から立てても動く）。作る文は 1 か所にだけ置き、テストの表も同じ文で作る（同じ表の文を 2 か所に置くと
食い違う）。

**表の形を変える仕組み（移行）は持たない。** 相場の DB の表は、もとの Python が使っていた Alembic の
`0001〜0005` を順に流したあとと列の並びまで同じ形で作り、版の印 `alembic_version` に `0005` を入れる
（Python の版に戻しても、Alembic が「もう最新」と読めるように）。`alembic_version` が `0005` の DB
（いまの本番）には 1 行も 1 列も書かない。版が違う DB・表が一部だけの DB には触らず、定期の仕事を止めて
ログに残す（API は答える）。`0005` より新しい形が要るときは、`schema.rs` に足す（足す口はまだ無い）。
ただし Alembic の外の表 `web_vapid_key`（→ 2.4）と `forecast_signal_log`（→ 12.4）は、`0005` の DB にも Web が足す。版の確かめが数えるのは
Alembic の表の名前だけなので、この表があっても「空の DB」「表が一部だけ」の見分けは変わらない（Python に戻しても、
知らない表は読まれずに残るだけ）。
相場の DB には、もとの Alembic の `0002` が作っていた `user_state_current`・`user_state_event` は作らない
（どのアプリもこの DB の 2 つを使っていない）。

### 2.3 ギルドごとの設定の置き場（Postgres）

設定は「ギルドごとの入れ子の辞書（JSON）」で、更新は人の操作の速さでしか起きない。
それに対して読み出しはメッセージのたびに走る。そこで全体をメモリに持ち、他のプロセスが
書いたら読み直す。実装は `rust/crates/sycs-core/src/settings.rs`（`SettingsCache`）で、
Bot と管理画面が同じものを使う。

以前は「DB を1つ増やさずに済む」ので `settings.json` に置いていた。それは Bot と
管理画面が同じボリュームを見ている間しか成り立たず、コンテナを別のホストへ
分けると設定が黙って食い違う。そこで、Bot と管理画面の両方が接続できる
`user_state_audit` へ移した（2026-11-25）。

| 表 | 中身 |
|---|---|
| `bot_settings_guild` | ギルドごとに1行（`guild_key`, `data` JSONB）。書いたときは変わったギルドの行だけを更新する |
| `bot_settings_state` | 1行だけ。版番号（書くたびに 1 増える）、guilds 以外のトップレベルのキー、取り込み元の記録 |

- 書き込み（`SettingsCache::transact`）は `pg_advisory_xact_lock` で1人に絞り、表から読み直してから書き換える
  （手元の写しは、他のプロセスの直前の変更を知らないことがある）。何も変わらなければ書かず、版番号も上げない。
  鍵（`LOCK_KEY`）は**変えないこと**。版の違うプロセスが並ぶ再デプロイの途中で別々の鍵を取ると、後から書いた方が
  先の変更を消す
- 排他を待つのは `SETTINGS_LOCK_TIMEOUT_SECONDS`（既定10秒）まで。待ちきれなければ何も書かずに誤りを返す
- 書いたトランザクションが `NOTIFY bot_settings_changed, '<版番号>'` を出し、
  各プロセスは LISTEN で受けて読み直す（数十ミリ秒で届く）。LISTEN の接続が
  切れていた間の書き込みは、`SETTINGS_PG_POLL_SECONDS`（既定30秒）ごとの
  版番号の確認で拾う。**管理画面の変更が Bot にすぐ届くのは、この通知による**
- 最初の読み込みが済むまで読む側は待つ（`SETTINGS_LOAD_TIMEOUT_SECONDS`、既定 30 秒）。**空の設定で
  動き出すことはしない。** Bot は設定を読めるまで Discord につながず、読めなければ止まる（つないでから
  設定が空だと、セキュリティの機能が全部切れたように振る舞い、誰も気づかない）。管理画面は起動では待たず、
  裏で読めるまで繰り返し、読めていないあいだの要求は待ってから誤りを返す。一度読めたあとは、Postgres が
  落ちても手元の写しで読み続ける
- 表が無ければ、最初の読み込みの前に作る（`ensure_tables`。書き込みと同じ鍵で直列にする）。版の行が無ければ
  空の設定（版 1）から始める。**`settings.json` からは取り込まない**（取り込みは 6c61884 から上げるときだけの
  もので、Python にしか無かった）
- 設定をファイルに置く形（もとの Python の `SETTINGS_BACKEND=file`）は無い。Rust は Postgres だけを読み、
  `SETTINGS_BACKEND` を読まない（管理画面は `postgres` 以外が来たら警告して Postgres を読む）

null を落とすことと「最後に触られた時刻」（`_updated_at`）を押すことは、どちらも
書き込みの中（`sycs_core::settings::apply_mutation`）で行う（→ 5節）。

### 2.4 鍵の置き場（Postgres）

管理画面のセッションの秘密鍵と、Web Push の VAPID の鍵は、もとはボリュームのファイルにあった。ファイルのままだと、
管理画面や Web を複数のノードに並べたとき（k3s など）、台ごとに別の鍵を作ってしまう（ログインが台ごとに切れる・
通知が届かない端末が出る）。そこで、どちらもそのアプリが使う DB の 1 行だけの表に置く（eac15a2 の次の版から）。

| 鍵 | 表 | 実装 |
|---|---|---|
| 管理画面のセッションの秘密鍵 | `user_state_audit` の `admin_session_secret`（`secret`・`origin`） | `rust/apps/admin/src/secret.rs` の `resolve_shared` |
| VAPID の鍵 | `metal_prices` の `web_vapid_key`（`private_key_pem`・`public_key`・`origin`） | `rust/apps/web/src/push/vapid_table.rs` |

決める順は、どちらも同じ:

1. 環境変数（`ADMIN_FLASK_SECRET_KEY`・`VAPID_PUBLIC_KEY` と `VAPID_PRIVATE_KEY`）。表には触らない。
   `VAPID_AUTO_GENERATE` が偽なら、通知は無効（表には触らない）
2. 表の鍵
3. 表が空で、ファイル（`data/.admin_session_secret`・`/shared/vapid/private_key.pem` と `public_key.txt`）に鍵が
   あれば、それを表へ置く（`INSERT … ON CONFLICT DO NOTHING`）。配る公開鍵は `public_key.txt` の中身のまま。
   **本番の既存の鍵は、こうして引き継ぐ**
4. どちらも無ければ作って表へ置く

3.・4. は置いたあと必ず読み直す。何台が同時に起きても、表の 1 行に決まる。表の鍵に決まったとき、ファイルが無ければ
同じ鍵でファイルも作る（古い版へ戻したとき、古い版はファイルを読むので、同じ鍵のまま戻せる）。**あるファイルは
書き換えない・消さない。**

**Postgres に届かないとき**（1 回 3 秒まで・2 秒おきに 3 回。13 秒ほどで諦める）は、**新しい鍵を作って使い始めない**
（あとで表の鍵と食い違い、ログインが切れる・その間に登録した端末に通知が届かなくなる）:

- ファイルに鍵があれば、それで動く（表の鍵はファイルから取り込んだものなので、同じ鍵）
- 無ければ、管理画面はその場限りの鍵で動く（再起動でログインが切れる。ファイルにも書かない）。Web は通知を無効の
  まま起動する（`/api/push/public-key` は `enabled: false` と無効の理由。ほかの API は止めない）
- どちらも警告を出す。Postgres に届くようになってから起こし直せば、表の鍵になる

ファイルが読めない（管理画面: UTF-8 でない。Web: 秘密鍵が PEM として読めない）ときは、表に触る前に起動を止める
（もとと同じ）。表の VAPID の秘密鍵が読めないときも起動を止める。

---

## 3. プロセス間の連携

### 3.1 依頼（管理画面 → Bot）

管理画面から「通知をテスト送信」「地震をリプレイ」を押したとき、その処理は Bot に
しかできない。管理画面が `user_state_audit` の `dev_signal` 表に1行置き、Bot が30秒
ごとに取り出して実行する。表と置き方・取り出し方は `rust/crates/sycs-core/src/signals.rs`、
Bot の巡回は `rust/apps/bot/src/signals.rs`、管理画面の置き口は `rust/apps/admin/src/dev/signals.rs`。

```
管理画面  ──▶  dev_signal（task, dedupe_key, payload）  ──▶  Bot
                    （payload に guild_id / channel_id）
```

以前は `data/_dev_signals/` にファイルを置いていた。これは Bot と管理画面が同じ
ボリュームを見ているあいだしか成り立たず、コンテナを別のホストへ分けた瞬間に
「キューに追加しました」と出るのに何も届かない形で壊れる。Bot と管理画面の両方が
接続できるデータベースは `user_state_audit` だけなので、そこに置いた。Valkey に
しなかったのは、Valkey には消えても作り直せるものしか置かない約束だから。
（ファイルの置き場に残った依頼を表へ移す処理は、6c61884 から上げるときだけのもので、Rust には無い。）

依頼は2種類ある。

| 種類 | 用途 | 例 |
|---|---|---|
| `per_guild=False` | 何度実行しても結果が同じもの。溜める意味が無いので、`dedupe_key` に用途名を入れて1行に畳む | `news_feeds`, `sticky`, `djaudio_cache`, `earthquake_reconnect`, `user_state_repair` |
| `per_guild=True` | 対象が payload の中にしかないもの。畳むと別の対象宛が消えるので、`dedupe_key` を NULL にして1回ずつ別の行にする | `eq_replay`, `test_*` |

後者を用途名だけで1件にまとめていたときは、2つのサーバーの管理者が30秒以内に
操作すると先の1件が黙って消えていた。押した側には「キューに追加しました」と出た
ままで、ログにも残らない。

取り出しは `DELETE ... WHERE id IN (SELECT ... FOR UPDATE SKIP LOCKED) RETURNING`
の1文で行い、**取り出すと同時に消す。** 処理の途中で Bot が落ちればその依頼は
失われるが、二重に実行されるよりはよい（テスト通知や地震リプレイが2回飛ぶ）。
行ロックを取るので、Bot を複数動かしても同じ依頼を2つが拾うことはない。処理は
**置かれた順**（id）で、1 件ずつ別のタスクで走らせて終わるのを待つ。1 件が途中で落ちても（パニック）、
巡回は止めずに次の依頼へ進む（巡回ごと終わると、Bot を再起動するまで依頼がどれも実行されなくなる）。

どの分岐にも当たらなかった依頼は、必ず警告を出す。黙って消えると
「受信」「完了」のログだけが残り、何も実行されないまま成功に見える。

依頼を置けなかったとき（データベースに届かないとき）は、管理画面が 503 を返す。
「キューに追加しました」とは言わない。Bot 側で取り出せなかったときは警告を
出してその巡回を終え、次の巡回で取り直す（取り出しと削除が同じ文なので、依頼は表に残っている）。
巡回を回すのは `BOT_DEV_SIGNALS_ENABLED` が真（既定）のプロセスだけ。

**制約**: 反映まで最大30秒。押した瞬間に結果は返らないので、UI は
「キューに追加しました」と伝えて状況を数秒おきに取り直す。即時性が要る操作を
ここに載せてはいけない。

### 3.2 定期の仕事の重複起動を防ぐ

Web は 1 プロセスで動くが、同じ DB につないだ Web を複数起こすことはできる（入れ替えの途中で古い Web と
新しい Web が並ぶときも）。定期の仕事（日次スナップショット、予測の更新、
Push 通知）が全部で走ると多重送信になり、MetalpriceAPI の無料枠も倍に使うので、**Postgres の
session-level advisory lock** を取れたプロセスだけが定期の仕事を持つ（`rust/apps/web/src/background.rs`。
ロックの取り方・見張り・外し方は、ほかのアプリも使えるように `rust/crates/sycs-core/src/leader.rs` に置き、
Web は鍵と「担当になったら動かす・降りたら止める」だけを渡す）。

ロックは取得に使った接続を開きっぱなしにして保つ。**その接続が途中で切れると、
ロックは Postgres 側で外れるのに、持っていたプロセスは定期の仕事を動かし続ける。**
次に起動したプロセスが空いたロックを取るので、定期の仕事が2本並んで走る。そのため
各プロセスが `WEB_SCHEDULER_LOCK_CHECK_SECONDS`（既定60秒）ごとに見張る。

- 持っているプロセス … 接続へ `SELECT 1` を投げ（30 秒で見切る。答えない接続を生きているとみなすと、
  他が引き継いだあとも担当を名乗り続ける）、失敗したら**先に定期の仕事を止めてから**接続を捨てて取り直す。
  接続は束へ返さずに閉じる（返すと、万一生きていたセッションがロックを抱えたまま使い回される）
- 持っていないプロセス … 取りに行く。担当が死んだときに引き継ぐのはこちら
- 取り直し・引き継ぎのときは起動時の仕事を走らせない（同じ日の取得が重なる）
- 起動のときに DB に届かなくても、Web は止めない（見張りが取りに行き続ける。API は答える）

### 3.3 管理画面は 1 プロセス

管理画面は 1 プロセスで動く。メトリクス（TPS）・回数の制限（ログインの試行など）はプロセスの中で数えるので、
複数動かすと表示値がズレる。監視の巡回は、担当の 1 台だけが回す（`sycs_runtime` の advisory lock。→ 6.6）ので、
何台並べても多重には走らない。もとの Python には
ワーカー数（`ADMIN_WORKERS`）と、回数の制限を Redis で共有する口があったが、Rust には無い（`ADMIN_WORKERS` を
2 以上にしても、起動のときに警告を 1 行出すだけ）。複数のコンテナにするなら、セッション署名キー
（`ADMIN_FLASK_SECRET_KEY`）を全部で同じにすること（[SETUP.ja.md](SETUP.ja.md) の 5.4）。

---

## 4. Bot

### 4.1 構成

```
  src/main.rs         ログ、設定の読み込み（読めるまで Discord につながない）、ゲートウェイにつなぐ担当の決め方
                      （担当になれるまでつながない。→ 4.5。src/gateway_leader.rs）、serenity の Client と
                      songbird（音声）の組み立て、止め方（SIGTERM・Ctrl+C でシャードを閉じる）
    └─ src/handler.rs   イベントの受け口（serenity の EventHandler）と、常駐の仕事の始め方。
                        AppState が全部の部品（設定・DB・メトリクス・各機能の状態）を持つ
         ├─ src/commands/   スラッシュコマンド（定義・振り分け・返事・権限・打たれた記録）
         └─ 機能ごとのモジュール（security.rs・message_security.rs・tts.rs・earthquake*.rs・news.rs …）
  src/lib.rs          部品をライブラリとして出す（テストと基準の突き合わせから直に呼ぶため）
```

機能ごとのモジュールは、Discord への書き込みや外のサービスを「口」（trait）の向こうに置き、
判断する部分を Discord なしで呼べる関数にしてある。テストで、記録するだけの偽物に差し替えて、
もとの Python と同じことをしたかを比べるため（→ 15節）。

スラッシュコマンドの定義は `src/commands/definitions.json` に全部持つ（17 グループ・58 コマンド）。
登録は全体の置き換えなので、**一部だけ送ると残りが Discord から消える。** 起動のたびに登録し直すのは
`BOT_SYNC_COMMANDS` が真のときだけ（compose の既定は真）。

| 置き場（`rust/apps/bot/src/`） | 中身 |
|---|---|
| `commands/mod.rs` | 振り分け（`dispatch`・`component`・`autocomplete`）と登録（`sync`） |
| `commands/settings.rs`・`overview.rs`・`picker.rs` | /log・/chat・/trusted・/bypass・/bot と、複数選んでから確定する画面 |
| `commands/server/` | /greeting・/vcnotify・/sticky・/reactionrole・/news |
| `commands/quake.rs`・`info.rs`・`metal.rs`・`tts.rs`・`djaudio.rs` | /quake・/info・/metal・/tts と /voice と /dict・/djaudio |
| `commands/reply.rs`・`guards.rs`・`activity.rs` | 返事の文言と上限、権限、打たれた記録 |

### 4.2 イベントと常駐の仕事

| イベント（`handler.rs`） | 主な処理 |
|---|---|
| `message` | セキュリティ検査、AI の会話、DJAudio の URL 検知、スティッキー、TTS。**並べて走らせる**（VirusTotal や AI の待ちで、ほかを遅らせない） |
| `message_delete` / `message_update` | 監査ログ（控えは全体で直近 1000 件。`message_cache.rs`） |
| `voice_state_update` | VC 通知、VCレイド検出、TTS の入退室読み上げと自動の参加・退出、入室時間の記録 |
| `guild_member_addition` / `guild_member_removal` | ウェルカム / グッバイ、状態監査 |
| `guild_member_update` | ニックネーム・ロール・タイムアウトの変化の監査 |
| `guild_ban_addition` / `guild_ban_removal` | 監査（監査ログから実行者を引く） |
| `reaction_add` / `reaction_remove` | リアクションロール |
| `interaction_create` | スラッシュコマンド・画面の部品・引数の補完 |
| `guild_create` | そのサーバーの全メンバーを読み込む（読み込まないと、起動してから一度も見ていない人が抜けたときに、退出のログもお別れも出せない） |

どれも Discord につないでから（ready のあとで）始める。担当を待っている Bot（→ 4.5）は、どれも動かさない
（心拍〔Valkey の `hb:bot:<台>`〕も書かない）。下の「全部」は、Discord につないだ Bot の全部のこと。

| 常駐の仕事 | 間隔 | 動かすプロセス |
|---|---|---|
| 心拍と数（`report_metrics_forever`） | `METRICS_REPORT_INTERVAL_SECONDS`（既定 30 秒） | 全部 |
| ステータス欄（`status.rs`） | `BOT_STATUS_INTERVAL_SECONDS`（既定20秒・下限 5。Discord のプレゼンス更新は20秒あたり5回までなので、変わったときだけ送る） | 全部（`BOT_ONLY_GUILD_ID` を付けたプロセスは書き換えない） |
| スティッキーの指示 | 30秒 | `BOT_BACKGROUND_WORKER` が真 |
| ニュース | 5分 | 同上 |
| 地震 WebSocket | 常時接続（切れたら再接続） | 同上 |
| DJAudio の期限切れの掃除 | 60秒 | 同上 |
| ユーザー状態の同期 / 整合性修復 | 起動の 20 秒後 + 180 秒後から30分間隔 | 同上 |
| 管理画面からの依頼 | 30秒 | `BOT_DEV_SIGNALS_ENABLED` が真 |

ready は再接続のたびに来るので、常駐の仕事を始めるのは 1 回目だけ（毎回始めると同じ仕事が並んで走る）。
serenity の ready はサーバーの情報が届く前に来るので、チャンネルを確かめる仕事は、全サーバーを読み終えて
から（来なければ 10 秒で見切って）始める。

`BOT_BACKGROUND_WORKER=false` にすると常駐の仕事を持たない Bot にできる。担当を決める（4.5。既定）なら、
Discord につなぐのは担当の 1 つだけなので、Bot を並べても全部真のままにする（偽の Bot が担当になると、どこでも
常駐の仕事が動かない）。担当を決めずに（`BOT_LEADER_ELECTION=false`）並べるときに、片方だけが定期処理を
担当する構成を作るためのもの。

### 4.3 付随処理で本筋を止めない

1 つのイベントには、ログ・記録・歓迎のように別々の処理がぶら下がる。イベントの受け口から呼ぶ処理は、
どれも誤りを自分の中でログに残して終わり、受け口へ返さない（`handler.rs` の `log`・`record_state` など）。
1 つが失敗しても、同じイベントのほかの処理を巻き込まない。

ニュースの巡回と依頼の 1 件は、さらに別のタスクで走らせて、途中で落ちても（パニック）巡回そのものは
止めない（取得先が一時的におかしいだけで、配信が止まったままにならないように）。

### 4.4 スラッシュコマンドの共通処理

`rust/apps/bot/src/commands/mod.rs`・`reply.rs` に集約している。

- **最初の応答とあとからの送信**: 考え中（defer）のあとの送信は、最初の応答とは別の送り方
  （あとからの送信）になる。考え中を返すコマンド（`/metal`・`/djaudio`・`/tts` の一部）は、
  いまどちらの段にいるかを自分で持って送り分ける
- **`cap_list_for_message`**: 一覧を**文字数**で打ち切る。件数だけで切ると、
  1件あたりの長さが可変な入力（検索クエリ、辞書の読み）では上限超過を防げない
  （実際に `/news list` で発生した）。Discord の上限は名前を付けて集約して
  ある（`MESSAGE_BUDGET` 2000 / `EMBED_DESCRIPTION_BUDGET` 4096 /
  `EMBED_FIELD_BUDGET` 1024）。省略行（"…他N件"）自身の長さも予算に含める
- **失敗の受け皿**: 権限不足・条件不一致・実行時エラーを受け、決まった文を返して、ログに 1 行残す
- **打たれた記録**（`activity.rs`）: 誰が・どのコマンドを・どのサーバーで・何ミリ秒で・成功したかを
  ログに 1 行。**引数の中身は書かない**（読み上げの辞書やチャットの本文が、ログの保管期間のあいだ残るため）

権限判定は `commands/guards.rs`。サーバーの持ち主か、持っているロール・@everyone のどれかに
管理者の権限があれば管理者とみなす（discord.py の `guild_permissions.administrator` と同じ決め方）。

### 4.5 ゲートウェイにつなぐ Bot は 1 つ

同じトークンで 2 つの Bot がゲートウェイにつなぐと、どちらにも同じイベントが届き、ログ・通知・措置が二重になる。
Bot を複数のノードに置き（k3s。片方が止まれば、もう片方が代わる）、入れ替えの間に古い Bot と新しい Bot が並んでも
二重にならないよう、**つなぐ前に担当を 1 つに決める**（`rust/apps/bot/src/gateway_leader.rs`。いまの compose の
Bot 1 つでも、そのまま動く）。決め方は、Web の定期の仕事（3.2）と同じ advisory lock（`sycs_core::leader`。鍵は
`721045701`。DB は `sycs_runtime`）と、前の担当の記録（表 `bot_leader`。1 行だけ）。

```
bot_leader(id smallint PRIMARY KEY CHECK (id = 1), holder text, renewed_at timestamptz, released boolean)
```

1. 設定を読めたら（それまではつながない。→ 4.1）、ロックを取りに行く。**取れるまではつながない**（5 秒おきに
   取り直す。`sycs_runtime` に届かない間も同じで、届かないことをログに出し続ける）
2. 取れたら `bot_leader` を読む。前の担当が「下りた」（`released`）と書いて抜けていれば、すぐつなぐ。書かずに、
   最後の確かめ（`renewed_at`）から `BOT_LEADER_GRACE_SECONDS`（既定 45 秒）経っていなければ、前の担当は落ちた・
   殺されたか、**DB の接続が切れただけで、ロックを取り直しに来るところ**かもしれない。だから**ロックをすぐ離して**、
   1. に戻る（5 秒おきに見直し、45 秒経てば、すぐつなぐ）。前の担当が生きていれば、その間に取り直して続ける

   以前は、ロックを持ったまま 45 秒の残りを待っていた。CloudNativePG の本体が入れ替わる（2 台の Postgres の切り替え）
   と、担当と控えのロックが両方切れ、5 秒おきに取りに来る控えが先に新しい本体で取って待ち始めるので、担当は取り直せず
   35 秒で抜け、控えが 45 秒のあとでつなぐまで Bot が約 40 秒 Discord から外れた（2026-12-21 のメンテで 2 回）
3. つなぐ直前に、自分（`holder`。`HOSTNAME`。compose はコンテナの ID、k8s は Pod 名）を書く
4. つないでいる間は 10 秒ごとに確かめる（ロックの接続が生きているか〔切れていたら取り直す〕と、`renewed_at` を
   書き直せたか）。**（`BOT_LEADER_GRACE_SECONDS` − 10 秒）のあいだ確かめられなければ、Discord から抜けて
   プロセスを終える**（終了コード `3`。compose・k8s が起こし直し、1. に回る）。表の持ち主が自分でなくなって
   いたら、すぐ抜ける
5. 止める合図（SIGTERM）では、ゲートウェイを閉じる → 「下りた」と書く → ロックを外す、の順。次の Bot は待たない

**二重を防ぐ側に倒してある**（本人の決め）。`sycs_runtime` に届かないと担当が確かめられないので、Postgres が
止まっている間は Bot も止まる（Postgres が短く再起動した・本体が入れ替わっただけなら、35 秒のうちに取り直せれば
止まらない。控えは前の担当の記録が新しい間はロックを離すので、担当が取り直せる）。担当は
最後に確かめが通った時刻から 35 秒で抜け始め、次の担当はその確かめの `renewed_at` から 45 秒経つまでつながないので、
抜けるのに 10 秒使える。

待たずにつなぐのは、記録が無い（初めて。いまの本番から上げた最初の起動）・「下りた」と書いてある・前の担当が
自分と同じホスト名（同じコンテナ・Pod の前のプロセスで、もう居ない。compose の `restart` で起き直したとき）・
`renewed_at` から 45 秒以上経っている、のとき。だから compose の上げ直し（止める合図で「下りた」と書く）でも、
落ちて起き直したとき（同じコンテナ）でも、Bot は余計に待たない。待つのは、前の担当が「下りた」と書けずに
殺され（`docker stop` の 10 秒を過ぎた・`kill -9`）、別のコンテナ・Pod として起きたときだけ。

- 常駐の仕事（4.2）と管理画面からの依頼の巡回は、どれも Discord につないでから始めるので、担当だけが動かす。
  待機している Bot は、設定を読み込んで（変更も受け取り続けて）待つだけで、心拍も書かない
- `BOT_ONLY_GUILD_ID`（本番の Bot のトークンで手元から確かめる柵）を付けた Bot は、担当の決め方に加わらない
  （本番と同じ `sycs_runtime` につながっていると、担当を取り違える）。`BOT_LEADER_ELECTION=false` でも切れる
- 同じホスト名の Bot を並べてはいけない（「同じホスト名＝前のプロセスはもう居ない」とみなすため）。compose は
  `container_name` で Bot を 1 つにしているので、並べるのは k8s（Pod 名は別）

---

## 5. 設定の層

```
  スラッシュコマンド（rust/apps/bot/src/commands/） ──┐
                                                     ├──▶ sycs_core::settings（SettingsCache::transact）──▶ Postgres
  管理画面の設定パネル（rust/apps/admin/src/apps/）──┘
```

**保存の規則は 1 か所に置く。** 排他・読み直し・null を落とす・時刻を押す・変わった行だけを書く・
通知、は `sycs_core::settings` だけが持ち、Bot と管理画面はどちらも `transact` に「どう書き換えるか」を
渡すだけにしている。管理画面のテスト用の置き場（Postgres を使わない）も同じ `apply_mutation` を通すので、
書いたあとの形（鍵の並びまで）がテストと本番で同じになる。

**どの鍵に何を書くか**は、Bot のコマンド（`rust/apps/bot/src/commands/` と `tts.rs`・`djaudio/settings.rs` など）と、
管理画面の設定パネル（`rust/apps/admin/src/apps/getters.rs`・`setters.rs`）が別々に持つ。もとは Python の同じ関数
（`settings_store.py`・`tts_store.py`・`logging_service.py`）で、どちらもその関数の写しとして書き、同じ Python から作った
基準と突き合わせてある（→ 15節）。**片方の読み方・書き方を変えたら、もう片方も直すこと。** 例えば DJAudio の
数の範囲は、管理画面は宣言（`schema.json`）の `min`・`max` で検証し、Bot は読むときに
`djaudio/settings.rs` で丸める。

**null は保存しない。** 解除（`None`）は鍵ごと消し、`None` を消して空になった
入れ子も消す。読み出し側はどれも「無ければ既定値」の形なので、null が
残っていると既定値が効かず、数として読めずに落ちたりログのレベルが `"NONE"` に
なったりする。書き込みはすべて `transact` を通るのでそこで落とし、書き換えの
起きないギルドに残った古い null は Bot の起動時に `drop_stored_nulls()` がまとめて
落とす。後者は「最後に触られた時刻」を押さない（形を揃えただけで、利用者は
触っていない。押すと、放棄された設定の掃除が「最近触られた」と読んで永久に動かなくなる）。

読み上げ（TTS）の設定は、`watch_channel_ids` の int 化など、決まった形を守る読み書きの関数
（Bot は `rust/apps/bot/src/tts.rs`、管理画面は `setters.rs` の TTS の分）を通す。設定の JSON を直接触ると壊れる。

### 5.1 設定を書くときに、ほかの仕事を止めない

設定の書き込みは排他を取る（advisory lock）。空くのを待つ間、既定で最大10秒
（`SETTINGS_LOCK_TIMEOUT_SECONDS`）待つ。Bot と管理画面は別プロセスで同じ設定を書くので、
競合は実際に起きる。

もとの Python では、書き込みの関数が同期で、`async` の中から直に呼ぶと、待つあいだ
イベントループ全体が止まった（Bot なら Discord のハートビートと全ギルドのイベント処理が、
管理画面なら全部の HTTP 応答が固まる）。そのためスレッドへ逃がす決まりと、それを構文木で
見張る検査を置いていた。

Rust では、書き込み（`transact`）そのものが非同期で、排他を待つのは Postgres への問い合わせの
待ちなので、待っている間もほかのイベントや要求は進む（どのアプリも tokio のマルチスレッドの
実行器で動く）。逃がす決まりは要らなくなった。ただし `transact` に渡す書き換えは**排他を持ったまま**
呼ばれるので、その中で待つ処理（Discord への問い合わせなど）を書かないこと（他の書き手を全員待たせる）。
読むのは手元の写し（`snapshot()`）で、待ちは無い。

---

## 6. 管理画面

### 6.1 スキーマ駆動

「管理UIにどんな設定が存在するか」の単一の情報源は、設定パネルの宣言
`rust/apps/admin/tests/fixtures/schema/schema.json`。管理画面はこれをビルドのときに焼き込み
（`rust/apps/admin/src/apps/schema.rs`）、ここから、

- フォームの描画（クライアント。宣言を JSON のまま返す）
- 入力値の検証（サーバ。`apps/validation.rs`）
- API の受け口（`apps/mod.rs`・`apps/write.rs`）
- スタートメニューのタイルと並び順
- [ADMIN.ja.md](ADMIN.ja.md) の設定表

が決まる。個別に定義しない。値を出し入れする関数は、宣言の中に名前で書いてあり、Rust の側は
その名前で引く表（`apps/getters.rs` の `GETTERS`・`apps/setters.rs` の `SETTERS` ほか）を持つ。
宣言に入力欄を足したのに読む関数・書く関数・検証の規則が無ければ、テスト
（`every_schema_function_has_a_rust_getter`・`every_schema_function_has_a_rust_setter`・
`every_field_of_the_schema_has_a_rule`）が落ちる。

宣言は、もとは Python の `webapp_admin/schema/panels/*.py` から作っていた。Python を消したので、
**いまは `schema.json` を手で直す。** ADMIN.ja.md の設定表は、宣言から道具が作る
（`tools/generate_admin_docs.py`。CI の Format が作り直してブランチに積み、ずれていれば
`tests/test_docs_match_declarations.py` が落とす）。表を手で書き足さない。

宣言の形（`schema.json` の中）:

| 場所 | 役割 |
|---|---|
| `panels[]` | 1画面。`id` と、画面に渡す形の `wire`（題・アイコン・グループ・窓の大きさ・旧URL・節）、タイルの `tile` |
| `wire.sections[]` | パネル内の区切り。入力欄（`fields`）と一覧（`collections`）を持つ |
| 入力欄 | 設定1項目。画面に渡す側に `widget` / `default` / `min` / `max` / `help`、パネルの `fields[]` に値を出し入れする関数の名前（`get` / `set`） |
| 一覧 | ニュースフィード、辞書など。パネルの `collections[]` に関数の名前（`list` / `add` / `update` / `remove`） |
| `widget` | 入力欄の種類。`text` `textarea` `int` `duration` `bool` `select` `channel` `voice_channel` `role` `checklist` `snowflake` |
| `choice_source` | 実行時に解決する選択肢の供給元。`channels` `voice_channels` `roles` `tts_voices` |

使える種類と供給元の一覧は、`schema.json` の `vocabulary` にある（Rust の側の型は `apps/schema.rs` の
`Widget`・`ChoiceSource`）。

検証（`apps/validation.rs`）の規則は**宣言だけから導く**。画面ごとに
`if` を書き分けない。エラーはフィールド単位で返し、クライアントは該当入力欄の
直下に出す。

選択肢の解決（`apps/choices.rs`）は、1リクエストにつき必要な供給元だけを
1回ずつ、並べて取得してまとめて返す。**取得に失敗した供給元は空リスト**になり、
呼び出し側は「選択肢が空」を異常ではなく通常の状態として扱う（TTS API 停止時の
声一覧など）。画面はそのとき手入力へ切り替える。チャンネルの一覧はサーバーごとに 60 秒使い回し、
Discord が 429 を返したら `Retry-After` のあいだ取りに行かない。

期間（`duration`）は保存は秒のまま、入力と表示だけ単位を付ける。30日を秒で
書くと 2,592,000 になり、この桁を利用者に数えさせるのもドキュメントに
「60〜2592000」と載せるのも無理がある。入力欄・エラー文・ドキュメントの
三箇所が同じ単位表記を使う（単位は `schema.json` の `vocabulary` にある）。

スキーマから描けない画面（監視、SQL エディタ、開発者パネル、
ユーザー状態監査）は、宣言に「タイルとしての情報」だけを置き、中身は
`webapp_admin/static/js/apps/*.js` が専用の API を読んで描く。並び順を1箇所で
管理するため、これらも同じ宣言に載せる。

### 6.2 バックエンドの構成

```
  src/main.rs                  起動（環境変数・秘密鍵・テンプレートの読み込み・監視の巡回）
  src/app.rs                   層の組み立て（セッション → 回数の制限 → セッションの見張り →
                               セキュリティの見出し → 数 → 経路）とエラーの答え
  src/routes.rs                経路の表と、パネルの旧 URL
    ├─ src/views.rs、auth.rs     Discord OAuth のログイン / ログアウト、シェルとギルド選択、公開ページ
    ├─ src/apps/                 スキーマ駆動の設定 API（読む側・書く側・検証・選択肢）
    ├─ src/users/                ユーザー状態監査（絞り込み・ページ送りはサーバ側）
    ├─ src/dev/                  開発者パネル（DEV_USER_ID 限定）
    ├─ src/sql/                  SQL エディタ（DEV_USER_ID 限定）
    └─ src/monitor/              監視の API と、Netdata が読む /metrics
  src/templates/               HTML のページ（webapp_admin/templates/ の 10 枚を minijinja で描く）
```

`/static/` と `/dlaudio/` は管理画面には無い（nginx と配信が受ける。→ 1節）。

`apps/` は画面ごとの action 分岐を持たない。何を受け付けるかは
宣言だけが決める。

`users/` は一覧の絞り込みとページ送りをサーバ側で行う。以前は全件を
HTML に描画してからクライアントで分割していて、件数が増えるほど重くなって
いた。表示用のラベル（状態・イベント種別・権限）と JST 整形もサーバでやり、
クライアントは受け取った文字列を並べるだけにする。

テンプレートは、もとの Python と同じファイル（`webapp_admin/templates/`）を起動のときに読み、Jinja2 と
同じ書き方のまま minijinja で描く（エスケープ・未定義・改行の扱いを Jinja2 に合わせてある）。読めなければ
起動で止まる。

### 6.3 JSON に ID を数値で入れない

Discord の ID（スノーフレーク）は19桁ある。JavaScript の数値は 2^53−1
までしか正確に扱えないので、JSON に数値として入れると読み込んだ時点で桁が
落ちる。

```
1234567890123456789  →  1234567890123456800
```

実際にこれで、実在するチャンネルを指定しているのに管理画面のプルダウンが
「一覧にありません」になった。値そのものが別物になっていたため、一覧と
突き合わせても一致しない。`rust/apps/admin/src/jsonsafe.rs` が、出口で、安全な
範囲を超える整数を文字列にして返す。ID は計算に使わないので文字列で困らない。

### 6.4 認証・認可

- **ログイン**: Discord OAuth（`rust/apps/admin/src/auth.rs`）。`identify` と `guilds` を取り、Bot が居て
  かつ本人が管理者権限を持つギルドだけを選択肢に出す
- **セッション**: 署名付き Cookie（`session.rs`）。キーは `ADMIN_FLASK_SECRET_KEY`、無ければ
  `user_state_audit` の `admin_session_secret` 表（表が空なら `data/.admin_session_secret` を取り込む。→ 2.4。
  `secret.rs`）。Cookie の形はもとの Python
  （starlette と itsdangerous）と同じにしてあるので、版を入れ替えてもログインは切れない
- **CSRF**: 書き込み系は `X-CSRFToken` ヘッダ（かフォームの `csrf_token`）必須。トークンはページの
  `<meta name="csrf-token">` に埋め、`lib/api.js` が自動で付ける（`security.rs`）
- **レート制限**: エンドポイントごとに個別に掛ける（`ratelimit.rs`。プロセスの中で数える。→ 3.3）
- **セキュリティヘッダ**: `FLASK_SECURE_COOKIES` で Secure 属性と HSTS を制御
  （値の解釈は `sycs_core::env` の真偽の読み方。以前ここだけ `== "true"` の手書き
  判定だったため `FLASK_SECURE_COOKIES=1` が黙って無効になっていた）
- **権限の再確認**: ログイン後に権限が外れていないかを、Bot のトークンで Discord に問い合わせて確かめる
  （`auth.rs` の `user_still_admin` の写し）

### 6.5 開発者専用の面

`DEV_USER_ID` に一致するユーザーだけが開発者パネルと SQL エディタを開ける。
**未設定なら 404**（存在しないものとして扱う）。「設定されているか」と「この人は開発者か」の判定は
`rust/apps/admin/src/security.rs` の `check_dev`・`is_dev_user` に一本化してある（以前は
別々の読み方をしていて、`DEV_USER_ID=" "` のときだけ 404 ではなく 403 になっていた）。

**開発者パネル**（`src/dev/`）:
定期タスクの手動実行、通知テスト、地震イベントのリプレイ、設定の
エクスポート/インポート、ログ閲覧、キャッシュ一覧、環境変数の状態表示
（秘密は先頭4文字だけ）、メッセージの送信・転送、ニュースの即時送信。

通知テストの原則は2つ。**本番と同じ関数・同じ既定値を使う**（テストが本番と
違うものを出すと確認の意味が無い。実際ウェルカムのテストだけ独自の既定文面を
持っていた）。**`channel_id` を指定したら本番のチャンネル設定を一切見ずに
そこへ送る**（本番設定を作らないとテストできない状態にしない）。送るのは Bot で、中身は
`rust/apps/bot/src/dev_test_notify.rs` にある（歓迎・お別れ・スティッキー・読み上げは、本番と同じ部品を呼ぶ）。

**SQL エディタ**（`src/sql/`）の安全側の既定:

- 読み取り専用トランザクション。**SQL の文字列判定ではなく** Postgres 側で
  `BEGIN READ ONLY` を宣言し、成功しても必ず `ROLLBACK` するので抜け道が無い
- 接続先はアプリ自身が持つ DSN のみ。画面から変えられるのは「同じサーバ上の
  データベース名」だけで、ホストや資格情報は差し替えられない
- `statement_timeout` を掛け、手元でも時間を見切る。行は上限（最大 5000 行）まで
- 接続はリクエストごとに開いて閉じる（アプリ本体の接続の束とは別なので、重い
  クエリで管理画面を止めない）。Postgres とのやりとりは自前で書いてある（`sql/wire.rs`）
- 実行した SQL は利用者IDつきで warning ログに残す
- `VACUUM` のようにトランザクション内で実行できない文は、書き込みモードで
  1文だけ投げられたときに限りトランザクション無しで流す（pgAdmin の自動
  コミットに相当する逃げ道）
- `;` での文の分割は、文字列・引用付き識別子・ドル引用・コメントの中では
  切らない（`sql/split.rs`）

### 6.6 監視

`src/metrics.rs` がリクエスト数（TPS）と 5xx・拾えなかった例外のインシデントを、`src/monitor/` がホストの
CPU / メモリ（`sycs_core::host`。psutil と同じ読み方）・SLA・Netdata が読む `/metrics` を持つ。
監視の巡回（`monitor/watch.rs`。tokio のタスク）が定期的にサンプルを取り、閾値を超えたら「インシデント」
として記録し、死活（心拍）を書く。

心拍とインシデントは `sycs_runtime` の表（`monitor_heartbeat`・`admin_incident`。→ 2.2）に置く
（`monitor/runtime.rs`）。管理画面を何台並べても、どの台の 5xx も 1 か所に揃い、どの台が答えても同じ SLA になる:

- **巡回は担当の 1 台だけ**（`sycs_core::leader`。鍵 721045601。間隔ごとに担当かを確かめ、担当が止まればほかの台が
  引き継ぐ）。担当になったときに、前の心拍（表）からの空白が猶予を超えていれば停止を書く。つまり停止は「どの台も
  巡回していなかった長さ」。`sycs_runtime` に届かない間は、どの台も巡回しない
- 5xx と例外は、要求を受けた台が書く（ファイルにはその場で、表へは背景の書き手が。書けなければ警告だけ）
- **読む側は、表の行（`ORDER BY seq`）を改行でつないだ文字を、ファイルを読んでいたときと同じ関数に通す**ので、
  答えは変わらない。表に行が無い・届かない（3 秒）ときはファイルを読む。ファイルにも書き続ける（`data/admin_monitor/`。
  古い版へ戻したときの読み先）
- 最初の取り込み: 担当が、表 `runtime_import` に印が無ければ、`incidents.jsonl`（最後の 2000 行を順のまま。取り込んだ
  行は `seq` を負にして、取り込みより前に表へ書かれた行の前に並べる。同じ `id` は 1 回）・`heartbeat.json`・
  バックアップの `status.json` を 1 回だけ表へ移す（印と中身は同じ取引。ファイルは消さない）。ファイルが無くても
  印は入れる（compose の 1 台で済ませてから何台にも広げる）
- バックアップの結果（`/metrics` の `sycs_backup_*`）も、`backup_run` 表に行があれば表を読む
  （[MONITORING.ja.md](MONITORING.ja.md) の 3.）

TPS と回数の制限はプロセスの中の値なので、管理画面を複数動かすと値がズレる（→ 3.3）。
`/metrics` の出し方は [MONITORING.ja.md](MONITORING.ja.md)。

### 6.7 フロントエンド

ビルド工程は無い。素の ES モジュールをそのまま配る（`webapp_admin/static/`。nginx が返す）。

```
  static/js/
    main.js            起動。タイル一覧を取り、前回の配置を復元し、ディープリンクを開く
    wm/desktop.js      ウィンドウマネージャ。開閉・重なり順・タスクバー・
                       スタートメニュー・配置の保存
    wm/window.js       ウィンドウ本体。移動・リサイズ・最大化・閉じる確認
    wm/specular.js     見た目（光沢）
    forms/panel.js     スキーマからウィンドウの中身を描く
    forms/widgets.js   入力欄の実装
    lib/api.js         管理API の薄いラッパー。CSRF を自動で付ける
    lib/dom.js         el() / clear() / append() など
    lib/tabs.js, toast.js, motion.js, choices.js
    apps/*.js          専用画面（monitor / user_state / dev / sql / guild_data）
```

ウィンドウの中身は iframe ではなく DOM。**未保存の変更を持ったまま閉じようと
したら確認できる**ようにするため。

- 設定の変更は**明示保存**（保存ボタンを押すまで反映しない）
- 一覧への**追加・削除は即時**（保存ボタンには含めない）

この2つを混ぜないのは、一覧の操作を保存待ちにすると「追加したのに消える」
事故が起きるため。保存の結果は応答で画面に反映する（リダイレクトもリロードも
しない）。

見た目は Tailwind CSS v4 と daisyUI 5 の class だけで付ける（自前の CSS は無い。決まりは
[DESIGN_SYSTEM.ja.md](DESIGN_SYSTEM.ja.md)）。画面が読む CSS は、`tools/tailwind/build.py` が
`webapp_admin/tailwind.css` から作る `css/app.css` の 1 本（リポジトリに入れる。CI の Format が作り直す）。アイコンは
bootstrap-icons の2,000個から実際に使うものだけを抜いた SVG スプライト
（`tools/build_icon_sprite.py` で再生成）。JS は nginx と管理画面のイメージを作るときに
`scripts/minify_assets.py` が再帰的に圧縮する（イメージを作る途中の段だけで使う Python の小道具。`css/app.css` は
Tailwind が最小化して作ったものなので、そのまま置く）。
管理画面は、ページに書く資産の URL の版を、同じ置き場のファイルから決める（`ADMIN_STATIC_DIR`）。

---

## 7. 音声

### 7.1 接続の管理

Discord の bot は1ギルドにつき音声接続を**1本**しか持てない。

```
  TTS ──▶ rust/apps/bot/src/tts_voice.rs ──▶ voice_session.rs ──▶ songbird
             いつ・どこで・何を鳴らすか          接続の所有          （送信のみ）
```

- 接続の所有は `voice_session.rs`（songbird の管理役）に集約する。TTS はここ経由で取りにくる
- 音声の E2EE（DAVE）は songbird の版が受け持つ。版は `rust/tools/voice-check`（DAVE 必須の VC で音が届くかを
  人の耳で確かめる道具）で確かめたものに固定してある。serenity・songbird を上げるときは、まずこの道具で確かめる
- 音は、合成の API（Style-Bert-VITS2 の `/voice`）が返した wav のバイト列を、取りに行かずにそのまま songbird
  （symphonia の wav）で鳴らす。ffmpeg は使わない（もとの Python は ffmpeg に URL を渡していた）
- 監視の数 `sycs_bot_voice_clients` は、songbird の接続の数

### 7.2 読み上げ（TTS）

```
  メッセージ ──▶ 整形 ──▶ 辞書 ──▶ 合成(HTTP) ──▶ キュー ──▶ 再生
```

- 合成は Style-Bert-VITS2（litagin02/Style-Bert-VITS2 の `server_fastapi.py`。`TTS_BASE_URL`。本番は CT tts-01 の
  GPU。認証なし）に HTTP で頼む。2026-12-21 に Mac 専用の「OSX TTS API」から替えた
  - 合成は `POST /voice`。値は全部問い合わせ（クエリ）に付ける（`text`・`model_name`・`style`・`length`・
    `language=JP`）。答えは wav のバイト列そのもの。名前・スタイルの違いや長すぎる文は 422 で、その発言は読まない
  - 声の名前は「モデル名」か「モデル名/スタイル」。モデルの一覧は `GET /models/info` から取り、5 分覚える
    （合成のたびに取りに行かない。取れなければ 30 秒あけて取り直す）。/tts の補完と管理画面の選択肢は、
    「モデル名」と Neutral 以外のスタイルごとの「モデル名/スタイル」（`sycs_core::tts_voices`。Bot と管理画面が
    同じ一覧を出す）。`TTS_VOICES` で絞れる（モデルは最初に使うときに GPU に読み込まれ、全部だと VRAM が足りない）
  - 空・一覧に無い声（前の Mac の `Kyoko` など）・`TTS_VOICES` の外の声は、エラーにせず既定の声で読む
    （`TTS_DEFAULT_VOICE` → `TTS_VOICES` の最初 → 番号 0 のモデル）。設定は書き換えない
  - 速さの設定（`rate`。Mac の 1 分あたりの語数。既定 200）は意味を変えず、`length = 200 / rate`（0.5〜2.0）に直す
  - 1 回に送る文は `TTS_MAX_CHARS`（既定 100。tts-01 の `server.limit`）まで。長い発言は文の切れ目で分けて順に
    合成し、できたかたまりから順に積む。合成はサーバーごとに 1 つの発言ずつ（ほかの発言のかたまりが間に入らない）。
    途中のかたまりの合成に失敗したら、残りは積まない
- 整形は URL・メンション・チャンネル参照・ロール・絵文字を読める語に置き換え、
  上限を超えたら「、以下省略」で切る（`tts.rs`）。Python の `re` の `\w`・`\d`・`\s` と同じ文字を
  見るため、正規表現は使わず、Python 3.13 の文字の判定の表（`sycs_core::python_chars`）で左から読む
- 辞書は**1回の走査**で置き換える。1語ずつ置換を重ねると前の
  規則の出力に次の規則が当たり、「鈴木→すずき」と「すずき→スズキ」を別々に
  登録しただけで「鈴木さん」が「スズキさん」になる（しかも結果が登録順に
  依存する）。同じ位置に複数当たるときは長い語を採る
- 再生はギルドごとに係が 1 つで、積まれた順に 1 件ずつ鳴らし、鳴り終わってから次へ（`tts_voice.rs`）。
  鳴らす前にその VC に人間が居なければ飛ばす（合成の前にも確かめる）。つながらなければ 2 秒おきに 3 回まで
  やり直し、それでもだめならその 1 件を捨てる（1 件でキュー全体を止めない）。声と速度はユーザーごとに
  上書きできる
- 一時的な VC 指定（`/tts join`）は temp override として持ち、設定より優先する

---

## 8. 音源の取り込みと配信（DJAudio）

```
  設定チャンネルへ URL 投稿
        │
        ▼
  djaudio/site.rs             受け付けるドメインか・落とせないサービスか。
        │                     yt-dlp の info.json から媒体を判定
        ▼
  yt-dlp + ffmpeg             mp3 に変換（djaudio/download.rs）
        │
        ▼
  djaudio_meta.rs             Deezer の公開 API でメタデータを補完し、ID3 タグを書き直す
        │                     （ISRC があれば完全一致、無ければ媒体別クエリ）
        ▼
  djaudio/mod.rs（Service）   トークン発行、guild_id と TTL を紐づけ、sycs_runtime の表へ入れる
        │                     （札と 1MiB の塊を 1 つの取引で。sycs_core::db::djaudio）
        ▼
  /dlaudio/files/<guild_id>/<token>   配信（rust/apps/cdn）が確かめ、表から塊ずつ流す
```

Bot のイメージには apt の ffmpeg と、GitHub から取った yt-dlp（Python ごと固めた実行ファイル）と deno が入る
（`docker/bot-rs.Dockerfile`）。yt-dlp は起動のたびに中の部品を `/tmp` に書き出して読み込むので、compose の
Bot の `/tmp` は `exec` つきにしてある（`noexec` だと全部失敗する。2026-11-29 に本番で起きた）。

**置き場は `sycs_runtime` の表**（`djaudio_entry`・`djaudio_chunk`。→ 2.2）。同じアプリを別のノードに置いても、
どの配信からも同じものが見える（ボリュームを分け合わなくてよい）。

- **入れる（Bot）**: できた MP3 を一時ファイルから 1MiB ずつ読み、札と塊を 1 つの取引で入れて、一時ファイルを消す。
  1 ファイルの上限（`DJAUDIO_MAX_FILE_BYTES`。既定 200MiB）を超えるものは入れず、「⚠️ ファイルが大きすぎて配信
  できぬ（上限 200MB）。…」と返す（yt-dlp の `--max-filesize` は使わない。変換の前の大きさで見るので、できる MP3 の
  大きさと合わない）。リンクを載せたメッセージは、送ったあとで札に書き足す（UPDATE）
- **流す（配信。`rust/apps/cdn`。Bot に依存しない）**: 確かめの順は 印の形（404）→ 札（無ければ古い置き場へ）→
  期限（410）→ guild_id（403）。塊を 1 つずつ短い問い合わせで読んで流す（遅い相手でも DB の接続を持ち続けない）。
  見出しは Content-Type・Content-Disposition・Content-Length・`Accept-Ranges: bytes`・ETag（nginx と同じ形
  `"<作った時刻の16進>-<大きさの16進>"`）・Last-Modified・`X-Accel-Buffering: no`（nginx に溜めさせない）。Range は
  1 区間（`a-b`・`a-`・`-n`。範囲の外は 416 と `Content-Range: bytes */<大きさ>`。複数の区間は 200 で全部）、
  If-None-Match・If-Modified-Since で 304、If-Range も見る。HEAD は 405（Python の配信と同じ）。
  **期限切れでも消さない**（410 を返すだけ）。`sycs_runtime` に届かなければ、古い置き場に無いリンクは 503 の案内
- **消す（Bot の担当だけ）**: 60 秒ごとに、期限を過ぎた札と、合計が `DJAUDIO_CACHE_MAX_TOTAL_BYTES`（既定 5GiB）を
  超えた分（期限の遠いものから数えて、収まらない期限の近いもの）を、リンクを載せた Discord のメッセージを先に消して
  から消す（塊は CASCADE）。回すのは Discord につないだ Bot（担当。→ 4.5）だけ。開発者パネルの「期限切れを掃除」は、
  表の分を依頼（`djaudio_cache`）で Bot へ回す。合計の上限は 60 秒ごとに見るので、その間に入れた分だけ超えうる
- **古い置き場**（`DJAUDIO_CACHE_DIR`。DB へ移す前に作ったリンク）: 期限まで、配信が `<token>.json` を読んで確かめ、
  `X-Accel-Redirect` で nginx に送らせる（中身は送らない。→ 1節）。期限切れは Bot が消す。古いリンクが全部切れたら
  （その 2）、nginx の `/_sycs_djaudio/` と `app_data` のマウントを外す

アクセス制御はトークン（uuid4）と guild_id の照合。期限切れは 410、別ギルドは
403、そもそも無いものは 404 を返す。

---

## 9. セキュリティ機能

### 9.1 メッセージの検査

流れは `rust/apps/bot/src/message_security.rs`、部品は `security.rs`・`virustotal.rs`・`moderation.rs`。

```
  message
     │
     ├─ Bot / DM なら何もしない
     ├─ AI 応答チャンネルで、リンクも添付も無いなら検査しない
     ├─ 管理者（オーナーも）・信頼ユーザー・バイパスロール → ログファイルにだけ書いて通す
     │
     ├─ スパム判定（同じ内容を 60 秒に 3 回・内容を問わず 10 秒に 8 回）
     ├─ リンク数過多・文字の向きの細工
     ├─ VirusTotal（URL / 添付ファイル）      → 10 以上で DANGEROUS
     ├─ AI 判定（Workers AI → Groq。尋ねる理由がある投稿だけ） → DANGEROUS / SUSPICIOUS / SAFE
     ├─ 新規参加者（7日以内）・新しいアカウント（作って 7 日未満）なら材料に足す
     └─ VC にいれば VC の荒らしの数に入っているか
```

判定の材料は積み上げ式で、最終判断は LLM に委ねる。VirusTotal で悪性判定が
出た時点で LLM を待たずに危険と決める（`MALICIOUS_THRESHOLD`）。

LLM に尋ねるのは、リンクか添付がある・文字の向きの細工がある・スパムの条件に当たった・新規参加者か新しい
アカウントの投稿だけ（`moderation::worth_asking`）。前からいる人のふつうの発言は尋ねず、結果は `NOT_ASKED` になる。
本文が空の画像だけの投稿も、渡す材料が無いので、新規参加者などでなければ尋ねない（画像は VirusTotal が見る）。
Groq の無料枠は 1 日 100 回で、全部の発言を尋ねていると使い切る（2026-12-21 の夜に 43 件が判定なしで通った）。

尋ねる順は、Cloudflare Workers AI の Clef 2（`WORKERS_AI_API_TOKEN` を設定したときだけ）→ Groq → Groq の別のモデル。
どれも駄目なら `UNKNOWN`（判定なしで通す。ほかの検査は効いている）。Clef 2 は文を作らない判定専用のモデルで、
3 つの判定の確からしさを返す。無料枠が 1 日に約 2,000 件ぶんあり、荒らしがまとめて来ても使い切りにくい。
DANGEROUS でも確からしさが 0.55（`moderation::DANGER_THRESHOLD`）に届かなければ SUSPICIOUS にする（危険とした投稿は
消してタイムアウトにするので）。確からしさは `bot.log` に出るので、境目を直すときはそれを見る。

措置は取った形で決める。危険なら投稿を消して 24 時間のタイムアウト（タイムアウトを使わないサーバーでは
全ロールを外す）、スパムだけなら消して 10 分のタイムアウト（使わないなら消すだけ）。タイムアウトを使うのは、
サーバーの設定（`security_timeout_enabled`、既定は無効）で有効にしてあり、Bot に権限があるときだけ。
秒・回数・日数は環境変数（`SECURITY_TIMEOUT_*`・`SPAM_*`・`VC_RAID_*`・`NEW_ACCOUNT_THRESHOLD_DAYS`）。

措置すると、`bot.log` に INFO で 1 行残る（投稿の本文と利用者の名前は出さない）。消せなかった投稿があれば、
1 件ごとに `投稿を消せませんでした … guild=… ch=…: <Discord の答え>` も WARNING で出る。

```
メッセージの検査で措置しました guild=… user=… ch=… 理由=VT_DANGEROUS,GPT:DANGEROUS 判定=DANGEROUS 措置=危険 消した=1 消せなかった=0 人への措置=タイムアウト 24 時間
メッセージの検査で措置しました guild=… user=… ch=… 理由=SPAM,GPT:SAFE 判定=SAFE 措置=スパム 消した=2 消せなかった=1（ch=…: Missing Permissions） 人への措置=タイムアウトできなかった（権限不足）
```

進捗は逐次メッセージを更新して見せる（検査に時間がかかるため）。結果の Embed は Discord の上限
（項目 25・説明 4096・全体 6000 文字）に収める。

### 9.2 バイパス判定を3状態にしない理由

もとの Python は、バイパスの判定を「通す / 通さない / 判定できなかった」の 3 つに分けていた。
「判定できなかった」を「バイパスなし」と同じ扱いにすると、設定を読めなかっただけで
全ロール剥奪（元に戻せない）まで進んでしまうためで、判定できなかったときは措置を見送っていた。

Rust の設定は起動時に読み終えてメモリから引くので（→ 2.3）、バイパスの判定が失敗することはない。
そのため 3 つ目の状態は持ち込んでいない（`security.rs`・`message_security.rs` の冒頭に理由がある）。
設定を読めないときは、Bot がそもそも動き出さない。

### 9.3 スパム / レイド検出

どちらもプロセス内のメモリだけで動く簡単なもの（`security.rs`）。

- **スパム**: `(guild_id, user_id)` ごとに直近の投稿を持ち、「同じ内容を 60 秒に 3 回」
  （全角と半角・大文字と小文字の違いは同じとみなす。NFKC と casefold。チャンネルをまたいでも数える）か
  「内容を問わず 10 秒に 8 回」でスパム。当たった条件と回数を LLM の材料にする
- **VCレイド**: チャンネルごとに直近20秒の入室を持ち、**入って間もない人**（入って 24 時間未満か、
  アカウントを作って 7 日未満）が5人集まったらレイド。数に入った全員に措置する。VC の中での発言は数えない

どちらも辞書が増え続けないよう、一定回数ごとに期限切れを間引く。

### 9.4 URL の検査

外から取ってきた URL は `rust/crates/sycs-core/src/url_safety.rs` の
`validate_public_http_url()` を通す。内部ネットワーク（プライベートアドレス、
ループバック、リンクローカル、マルチキャスト）へのリクエストを踏ませないため。名前を引いたアドレスが
**1 つ残らず**公開アドレスであるときだけ通す（DNS を握られていれば公開と内部を混ぜて返せるので、
多数決にしない）。ニュースの
フィード URL、DJAudio の URL、VirusTotal へ渡す URL など、利用者が指定できる URL は
すべてここを通る。

名前解決は tokio の非同期の解決（`tokio::net::lookup_host`）なので、待つあいだほかの仕事は止まらない
（もとの Python では同期の解決を直に呼ぶと、DNS が返るまでイベントループ全体が固まった。本番で 509ms /
720ms の停止として観測された）。限界（DNS リバインディング）は残る: 確かめたあとに取りに行く側が名前を
引き直すので、DNS を握られていれば、確かめたときと取りに行くときで別のアドレスを返せる。

---

## 10. ユーザー状態監査

「いま在籍しているか」と「いつ何があったか」を長期に残す。Discord の監査ログは
保持期間が限られていて、退出した人の履歴も追えないため。

```
  user_state_current   ユーザーごとに1行。現在の状態・ロール・権限・最終更新
  user_state_event     出来事ごとに1行。参加 / 退出 / BAN / KICK / ロール変化
```

- **イベント記録**（`rust/apps/bot/src/user_state.rs`）: 参加・退出などのイベントから呼ぶ。履歴と最新状態は
  1 つのトランザクションで書く。BAN / KICK は Discord の監査ログ（直近 50 件・20 秒の枠）を引いて実行者を
  特定する。退出のときは、ログとお別れを先に出してから監査ログを読む（読む待ちで退出のログが遅れないように）。
  いま BAN 中の人の退出は、BAN を残す（BAN すると Discord は BAN と退出の 2 つを送り、退出があとに届く）
- **同期**（`user_state_sync.rs`）: 起動の 20 秒後に全ギルドのメンバーと BAN 一覧を取り、現在の状態を合わせる。
  メンバー一覧が取れなければキャッシュで代わりにし、そのときは退出の突き合わせをしない（一覧が全部とは限らない）
- **整合性修復**（`user_state_repair.rs`）: 30分ごとに、イベントの
  履歴と現在の状態の食い違いを直す。同期で見つけた違い（記録に無かった人・BAN・
  抜けていた人）は、既定で履歴にも書く（`USER_STATE_AUTO_REPAIR_WRITE_EVENTS`。
  以前の既定は書かないで、取りこぼした退出が履歴に残らなかった）。同期と修復は 1 つの錠で囲み、
  同時に走らない（開発者パネルの「今すぐ実行」も同じ錠を通る）
- **保持期間**: 既定3650日（10年）。`USER_STATE_RETENTION_DAYS` は
  **伸ばす方向にしか受け付けない**（下限 3650）。誤って短い値を入れた
  だけで監査履歴が消える事故を防ぐため。期限を過ぎた履歴の掃除は、6 時間に 1 回、記録のついでにする

DB エラーは「直せるもの」（表が無いなど。Postgres の誤りの番号が 42 で始まるもの。
`sycs_core::user_state::is_repairable`）だけを選んで、テーブルの作り直しを1回試す。

---

## 11. 通知系の機能

### 11.1 地震アラート

P2PQuake の WebSocket に常時つながり、届いたイベントをギルドごとの設定
（通知チャンネル、最小震度、通知種別）に従って配る。受け取りは `rust/apps/bot/src/earthquake_feed.rs`、
電文の読み方・送り先の判定・Embed は `earthquake.rs`。

| コード | 種別 |
|---|---|
| 551 | 地震情報（確定） |
| 552 | 津波情報 |
| 554 | 緊急地震速報（警報の検出） |
| 556 | 緊急地震速報（予報） |

同じ電文が何度か配信されるので、`id` で重複を弾く（新しい順に 500 件覚え、つなぎ直しても持ち越す）。
20 秒何も届かなければ ping を送り、さらに 10 秒何も届かなければ切れたとみなして 10 秒後につなぎ直す。
**送り先を先に決め**、誰も受け取らないなら、リンクも画像も作らない。送り先の判定は 1 か所
（`evaluate_guild`）にまとめ、届かなかった理由を文にしてログに出す。1 つの送り先の失敗で他を止めない。

開発者パネルから過去のイベントをリプレイできる（`eq_replay`）。送信先を
明示指定すれば、地震アラートの設定を持たないギルドでも確認できる。

#### 震度分布の画像

震度の札は `rust/crates/sycs-text/src/badge.rs`、地図は `rust/apps/bot/src/earthquake_map/`。どちらも、もとの
Python（Pillow 13.0.0）と**画素まで同じ**絵を出す（文字は `sycs-text`、図形とぼかしと縮小は `sycs-imaging`。
→ 1節）。フォントは apt の `fonts-noto-cjk`。描くのは別のスレッド（`spawn_blocking`）で、地図のタイルが取れない・
描けないときも、通知そのものは出す。

一目で読めることを最優先にしてある。

- **観測点は「角丸＋震度の数字」の札**。色だけの丸にしていたころは、震度4(黄)
  と5弱(橙)が色相で隣り合うため、Discord に縮小されて届くと見分けられなかった。
  凡例と同じ形・同じ読み方に揃えてある。
- **札の大きさは震度で変える**（震度1で18px、6弱以上で34px）。色が読めなくても
  視線が強い方へ落ちる。
- **揺れた県は面でも塗る**。点だけでは「県のどこか1点が揺れた」ようにしか
  見えず、震央からどちらへ強く伝わったのかが分からない。
- **重なったら弱い方を落とす**。ただし最大震度の札は無条件で置く。見出しに
  出す震度が地図に無いと、画像と本文が食い違って見える。
- **震源印は札より先に描く**（札の下）。輪と十字なので札の外へはみ出して
  見える。震央と県庁所在地がほぼ同じ場所の内陸地震で、震源印が最大震度の札を
  覆って数字が読めなくなるのを避ける。
- **最大震度の札は地図の中に持たない**。埋め込みには最大震度だけの画像が
  サムネイルとして付くので、地図の右上にも置くと同じ札が
  ひとつの吹き出しに2つ出る。地図側は見出しの文字列（「最大震度 4」）で足りる。

県の輪郭は `rust/apps/bot/assets/jp_prefectures.json`（ビルドのときに焼き込む。リポジトリの直下の
`assets/jp_prefectures.json` と同じ中身）。**地球地図日本 第2.1版 行政界
（国土地理院）**を `tools/build_pref_polygons.py` で加工したもので、市区町村
ポリゴン 2914 件を都道府県ごとに束ね、0.004度（約400m）で間引いてある。
同じ県を同じ色で塗るため県の内側に境界線は出ず、図形を融合する計算をせずに
済ませている。差分の整数列で持たせて 1.2MB → 395KB。

利用条件は**公共データ利用規約（PDL1.0）**で、出典の記載と、加工した旨の
記載が条件（画像の左下に入れている）。

### 11.2 ニュース

Google ニュースの RSS をギルドごとに購読し、5分ごとに新着を配る（`rust/apps/bot/src/news.rs`）。既読は
フィードごとに URL のハッシュで持ち、**保存側で直近300件に切る**
（設定が際限なく膨らまないよう、切るのは書く側の責任にしてある。以前の 100 件では、Google News が
1 回に 100〜106 件返すフィードで古い記事の印が押し出され、同じ記事を送り直し続けた）。
**送るのは、信用できる媒体の記事だけ**（配信元〔RSS の `<source url>`〕のドメインで決める。既定の一覧は
`rust/apps/bot/src/news_source.rs` の `DEFAULT_TRUSTED_DOMAINS`。全国紙・通信社・在京テレビ局・海外の通信社・
経済誌・公的機関など。足し引きは `NEWS_TRUSTED_DOMAINS_ADD`・`NEWS_TRUSTED_DOMAINS_REMOVE`）。一覧に無い記事は
送らず、「送った」にも入れない（一覧を足せば次の番から送る）。

「記事の概要」は、**記事の媒体が自分で書いた説明（`og:description` など）をそのまま載せる**（Groq は使わない）。
以前は RSS の見出しと配信元だけを Groq に渡して要約させていたので、見出しから推し量った文になっていた
（2026-12-21 に本人が決めて変えた）。RSS のリンクは Google の転送用（`CBMi…`）なので、転送用ページの署名で
Google に元の URL を尋ね（巡回ごとにまとめて 1 回）、元の記事が信用できる媒体ならページを取って説明を読む
（安全確認・転送 3 回まで・10 秒・1MB まで。`NEWS_PROXY` を通す）。取れなければ概要なしで送る。取った材料は
6 時間覚える。Google が WARP（`NEWS_PROXY`）の出口を 429 で断ったら、RSS と同じく家の回線から取り直し、その回の
残りも家の回線で尋ねる。家の回線でも 429 なら、その回の残りは尋ねない（続けると制限が延びる）。429 で尋ねられなかった
記事は概要なしで先に送り、10 分後・30 分後・1 時間後に取り直して、取れたら送ったメッセージに概要を付け足す
（`news::add_late_summaries`。待っている記事はメモリの上だけなので、Bot を起こし直すと概要なしのまま）。記事のページを
媒体のサイトが WARP からは断ったとき（403・429。毎日新聞など）も、家の回線から 1 回だけ取り直す（2026-12-21 に本人が了承）。
ページは、見出しの `charset`（無ければ `<meta charset>`）に書かれた文字コードで読む（Shift_JIS・EUC-JP も。官公庁の
サイトにまだ多い。2026-12-21 に本人が了承。知らない名前の文字コードのページは読まない）。ファビコンは配信元のドメインから引く。管理画面の開発者パネルの「ニュースの試し送り」も同じ決まり
（信用できる媒体の最初の記事・媒体の説明。同じ `news_source.rs` を `#[path]` で読む）。

RSS は**バイト列のまま受けて、XML のパースは別のスレッドでやる**（`spawn_blocking`）。
記事100件ぶんのパースと HTML の除去を非同期の仕事の上で回すと、その間その
スレッドがほかの仕事を受けられない。地図の描画を別のスレッドへ逃がしているのと同じ形。
壊れた設定のフィードは、巡回ごと止めずにそのフィードだけ飛ばす。

### 11.3 スティッキーメッセージ

チャンネルの一番下に固定したいメッセージ（`rust/apps/bot/src/sticky.rs`）。新しい投稿が来たら、古い
スティッキーを消して貼り直す。チャンネルごとに 1 人ずつにし（錠）、連投で二重に貼らない
ようにする。管理画面は「貼る・消す」の指示（`pending`）を立てるだけで、実際の投稿・削除は
Bot が 30 秒ごと（と、管理画面からの依頼 `sticky`）に片付ける。

### 11.4 ウェルカム / グッバイ、VC通知、リアクションロール

- **ウェルカム / グッバイ**（`welcome.rs`）: テンプレートに `{user}` `{username}` `{server}`
  `{count}` を埋める。既定の文面はコードに持つ（通知テストも同じものを使う）
- **VC通知**（`vc_notify.rs`）: 誰かが VC に入ったら知らせる。ロールメンションを付けられるが、
  連投を防ぐためギルドごとに 10 分に 1 回まで。フィルターのロールから見える VC の出入りだけを
  通知し、**ロールが見つからなければ通知しない**（消えたロールで絞り込みが外れ、非公開の VC の
  出入りが全員に漏れるのを防ぐ）
- **リアクションロール**（`reaction_roles.rs`）: 保存構造は `message_id → {emoji: role_id}` の入れ子。
  一覧では `"<message_id>:<emoji>"` を項目IDとして平坦化して扱う

### 11.5 ログ

`rust/apps/bot/src/log_channel.rs` が、ギルドごとのログチャンネルとレベル
（`NONE` / `ERROR` / `INFO` / `DEBUG`）を読み、`log_action()` で Embed を送る。
どのイベントをどのレベルで出すかは呼び出し側が決める。チャンネルは**ログのギルドの中だけ**から探す
（設定に別のサーバーのチャンネルが入っていても、そこへ書かない）。Embed の色は作者のアバターの代表色
（`colorthief.rs`）。

---

## 12. 貴金属トラッカー

Discord を知らない独立した Web アプリ（`rust/apps/web`）。金・銀・プラチナの円/g を追い、
7日先の予測レンジを出し、PWA として通知も送る。

### 12.1 データの流れ

```
  MetalpriceAPI ──▶ ingest.rs ──▶ metal_price_daily
  （sycs_core::metal）                 │
                            ┌─────────────────┼─────────────────┐
                            ▼                 ▼                 ▼
                   forecast/series.rs  forecast/signals.rs    repair.rs
                     （欠損に強い       （為替・ニュース・  （欠損の穴埋め）
                       リターン系列）      LLM のシグナル）
                            │                 │
                            └────────┬────────┘
                                     ▼
                             forecast/models.rs
                             （予測区間の組み立て）
                                     │
                                     ▼
                     weekly_forecast_meta / _daily（forecast/store.rs）
                                     │
                                     ▼
                          forecast_accuracy_log（答え合わせ）
                          forecast_signal_log（使った材料）
```

定期の仕事（JST。`rust/apps/web/src/jobs.rs`。時計は `scheduler.rs`）:

| 仕事 | いつ |
|---|---|
| 日次スナップショット + 答え合わせ + 予測 | 00:00 |
| 予測の再計算 | 6 / 12 / 18時（`FORECAST_REFRESH_EXTRA_HOURS_JST`）の `FORECAST_REFRESH_MINUTE_JST`（既定 5）分 |
| Push 通知（変動の大きい金属） | `PUSH_NOTIFY_HOUR_JST`（既定 11 時） |
| データ整合性の自動修復 | 30分間隔（`METAL_AUTO_REPAIR_INTERVAL_MINUTES`） |

どれも、取りこぼした回は 1 回にまとめ、同時には 1 つしか走らせない（もとの Python の APScheduler と
同じ決まりを写してある）。起動時の仕事は「取り込み → 修復 → Push の配信（11:00 より前なら何もしない）」の
順で、並べ替えない（取り込みより先に配信すると、その日のぶんが無い状態で送る）。起動時の仕事のあいだも、
要求には答える。仕事が DB の誤りで落ち、それが直る見込みのある誤りなら、表を揃え直して 1 回だけやり直す。

### 12.2 なぜ点予測をやめたか

本番の実データでウォークフォワード検証したところ、旧 SARIMAX モデルは
「7日後も今日と同じ価格」と言うだけのランダムウォークより**明確に劣っていた**。

```
    平均絶対誤差      モデル 5.51%  /  naive 3.37%  /  trend 3.94%
    方向的中率        モデル 40.6%（コイン投げ以下）
    naive に勝った割合 18.6%
```

さらに102回中102回すべてマイナス予測で、実質「標本期間内のドリフトの外挿」で
しかなかった。ドリフト減衰係数λを較正すると **λ=0（＝現在価格をそのまま中心に
する）が最良**で、λを上げるほど単調に悪化した。

そこで点予測をやめ、**「現在価格を中心とし、過去の値動きから求めた区間で幅を
示す」**モデル（`interval_rw_v1`）に置き換えた。外部シグナル（為替・ニュース・
AI判定）は履歴を再現できず有効性が未検証なので、中心をわずかに傾ける tilt と
してのみ残し、`FORECAST_TILT_MAX_PCT_PER_DAY`（既定 0.15%/日 = 7日で約±1.05%）で
厳しく制限している。

予測の計算（`forecast/`）は、もとの Python と**ビットまで同じ**数を出す（Python の float の丸め・
`Decimal`・JSON の書き方まで写してある。→ 15節）。

### 12.3 欠損に強い系列を作る

本番データには収集ジョブの停止による毎月10〜11日の欠損があり、その多日ぶんの
変動が「1日分のリターン」として扱われていた。通常±1%の系列に6〜10倍の外れ値が
混入し、ボラティリティを実測で約2倍（silver 1.50% → 3.07%/日）に見せていた。
`forecast/series.rs` が経過日数を考慮した系列を組み立てる。

### 12.4 常時、自分を測る

区間予測にとって被覆率は最も本質的な品質指標で（名目80%なら実測も80%であるべき）、
これが無いと精度を評価できない。そこで予測のたびに、

- 予測値と区間の上下限
- **傾きを掛けない予測（＝予測時点の現在価格）**

を一緒に記録し、7日後に実勢価格と突き合わせる（`forecast_accuracy_log`）。
2つ目があることで、「外部シグナルによる傾きが本当に予測を良くしているか」と
「予測が何もしないより良いか」を本番で常時測れる。

測った結果は、次の予測に使う（`forecast/learning.rs`）。予測のたびに、材料（為替・ニュース・AI 判定）ごとの
寄与と AI に見せた中身を `forecast_signal_log` に残す。次の予測では、直近 90 日の材料を 7 日後の値段と比べ、
**当たっていた材料だけを使う**。金属と材料ごとに 0〜1 の重みを掛け、逆を言っていた材料は 0、当たり続けた材料は
1 に近づく。実績が少ないうちは控えめに使う。重みは画面の根拠に「実績の重み 25%」のように出る。

- 重みが 0 でも、材料は残し続ける。当たり始めれば、重みも戻る
- 材料ごとの記録が無い古い予測は、`forecast_accuracy_log` にある合計の傾きで測る
- 実績を読めないときは、傾けずに予測を作る

こうしたのは、2026-12-22 に測ると、直近 14 日は傾けたほうが誤差が大きかったため（金 13.2%・銀 3.3%・
プラチナ 6.4%）。過去の値段と作り物の材料で試すと、逆を言う材料の害（誤差が 18% 増える）はほぼ無くなり、
当たる材料の効き（誤差が 13% 減る）は 12% ぶん残った。

ニュースは、金属の名前が題に入った直近 7 日の記事だけを読む（`signals.rs` の `NEWS_QUERY_BY_METAL`）。検索で絞った
うえで、記事の日付も確かめる。2026-12-23 までは日付で絞っておらず、読んだ記事のうち 30 日より前のものが、金は 18 件中
6 件、銀は 18 件中 9 件、プラチナは 5 件すべてだった。プラチナは、題に「stock price」が入った記事も除く（鉱山会社
Platinum Group Metals の株価予想が混ざるため）。

モデルを変えたときの合格基準は、
**MAE が naive を上回らないこと**と**名目80%区間の実測被覆率が70〜90%に
収まること**。ウォークフォワードで確かめる道具は Python にあった（`tools/backtest_forecast.py`）が、
Python と一緒に消した。Rust には無いので、モデルを変えるときは作り直すこと。

### 12.5 PWA と Push

- **キャッシュバスティング**: `index.html` の `?v=` と `sw.js` の
  `CACHE_NAME` を手で更新する運用だと、忘れたときに「コードは新しいのに配信は
  古いまま」になる（実際に一度起きた）。nginx のイメージを作るときに `docker/nginx/web_assets.sh` が
  ファイルの内容のハッシュを埋め込み、中身が変われば必ず URL とキャッシュ名も変わる状態を
  機械的に保証する（リポジトリのファイルは書き換えず、焼き込む写しだけを書き換える。
  [TROUBLESHOOTING.ja.md](TROUBLESHOOTING.ja.md) の 11.）
- **Web Push**（`push/`・`webpush/`）: VAPID の鍵は環境変数で渡すか、`metal_prices` の `web_vapid_key` 表に置く
  （表が空なら `VAPID_KEYS_DIR` のファイルを取り込み、どちらも無ければ生成する。→ 2.4）。**一度作った鍵は作り直さない**（購読は購読したときの公開鍵に結びついているので、作り直すと全員に
  届かなくなる）。購読エンドポイントは `PUSH_ALLOWED_ENDPOINT_SUFFIXES` で絞れる。
  Push サービスが 404・410 で断った購読は消す
- **重複送信の防止**: `notification_dispatch` にその日の枠を取ってから送る（取れなければ、ほかのプロセスが
  送った・送っている）

### 12.6 公開面の守り

`rust/apps/web/src/` に、

- **セキュリティの見出し**（`security.rs`）: CSP、`X-Frame-Options: DENY`、HSTS、
  `Referrer-Policy: no-referrer`、COOP / CORP、`frame-ancestors 'none'` など
- **レート制限**（`ratelimit.rs`）: `/api/` だけ。IP ごとの 60 秒の移動窓。Valkey が使えればそこで数え、
  使えなければプロセスの中で数える（Valkey が落ちた瞬間に制限が無くならないように）。プロキシ配下の実 IP は
  `TRUSTED_PROXY_CIDRS` に載っている相手からの見出しだけ信じる
- **許すホスト**（`hosts.rs`）: `ALLOWED_HOSTS`

nginx が自分で返す画面と `/static/` にも、同じ見出しと許すホストの確かめを nginx の設定で付ける
（`docker/nginx/sycs-web-security-headers.conf`・`sycs-web-guard.conf`）。**GZip** は nginx。

---

## 13. 外部サービスとの付き合い方

| 相手 | 使う機能 | 集約先 |
|---|---|---|
| Cloudflare Workers AI | 会話AI / モデレーション / 週次予測 | `rust/crates/sycs-core/src/workers_ai.rs` |
| Groq (LLM) | 上と同じ 3 つの控え | `rust/crates/sycs-core/src/groq.rs` |
| Discord API | Bot のゲートウェイと送信（serenity）、管理画面のログイン・チャンネル・ロールの一覧 | `rust/apps/bot`、`rust/apps/admin/src/auth.rs`・`apps/choices.rs` |
| P2PQuake | 地震情報（WebSocket）、開発者パネルの一覧 | `rust/apps/bot/src/earthquake_feed.rs`、`rust/apps/admin/src/dev/remote.rs` |
| 気象庁 | 地震の詳細ページのリンク | `rust/apps/bot/src/earthquake_feed.rs` |
| 国土地理院 | 地理院タイル（白地図）、地球地図日本（県の輪郭） | `rust/apps/bot/src/earthquake_map/tiles.rs`、`rust/apps/bot/assets/jp_prefectures.json` |
| VirusTotal | URL とファイルの検査 | `rust/apps/bot/src/virustotal.rs` |
| MetalpriceAPI | 貴金属の価格 | `rust/crates/sycs-core/src/metal.rs` |
| Frankfurter (ECB) | USD/JPY。Stooq は 2026年8月頃から bot 検証が入って CSV を直接取れなくなった | `rust/apps/web/src/forecast/signals.rs` |
| Google News RSS | ニュース配信と予測の材料 | `rust/apps/bot/src/news.rs`、`rust/apps/admin/src/dev/news.rs`、`rust/apps/web/src/forecast/signals.rs` |
| Deezer | 音源のメタデータ補完（認証不要の公開 API） | `rust/apps/bot/src/djaudio_meta.rs` |
| TTS サービス | 音声合成と声の一覧 | `rust/apps/bot/src/tts.rs`、`rust/apps/admin/src/apps/voices.rs` |
| Push サービス | Web Push の送信 | `rust/apps/web/src/webpush/send.rs` |

AI を使うところは、どれも Cloudflare Workers AI に先に尋ね、失敗したら再試行せずに Groq へ回す。Workers AI の設定が
無ければ Groq だけに尋ねる。モデルは仕事で分ける。

| 仕事 | モデル | 1 回に使う Neurons |
|---|---|---|
| 投稿の判定（9.1） | Clef 2 | 約 5 |
| 相場の予測の判定 | Clef 2 | 約 28 |
| 会話 | gpt-oss-120b | 14〜50（履歴が長いほど多い） |
| 予測の根拠の要約 | gpt-oss-120b | 約 50 |

Clef 2 は判定専用で、選択肢ごとの確からしさだけを返す（文章は書けない）。予測の判定は、金属ごとの向きを 5 段階で
答えさせ、段階の平均を -1〜1 のスコアに、答えの確かさを確信度にする。画面の「AI判定所見」には確からしさの内訳を出す。

無料枠は 1 日 10,000 Neurons で、アカウントの全部の用途が分け合う（00:00 UTC に戻る）。使い切った答え（コード 3036）が
来たら、戻るまで（上限 1 時間ごとに確かめる）プロセスの中のどの用途からも送らず、Groq に尋ねる。

Groq は API キーを 3 つの機能で共有している。呼び出し側同士に調整が無いと、ある
サービスのバーストが他を巻き込んでレート制限（429）を誘発する。そこで
**用途ごと（bucket）に同時実行数と最小呼び出し間隔を制御する共通の口**を
1つ置き、プロセスの中の全員がそこを通る（プロセスをまたいでは数えない）。429 のときは `Retry-After` を見て
待ち（上限 `GROQ_MAX_RETRY_AFTER_SECONDS`）、1 回の呼び出しで送るのは `GROQ_MAX_RETRIES` + 1 回まで。

Groq の回数の上限は**組織 × モデルごと**（gpt-oss 系は 1 日 100 回・1 分 10 回・1 分 8K トークン・1 日 200K
トークン）。1 日の上限に当たった 429（本文に `per day`）や、待ちの指示が上の上限より長い 429 は、待っても
通らないので**再試行せずに諦め、そのモデルを言われた待ちのあいだ（上限 1 時間）呼ばない**（止めている間は送らずに
失敗にする。用途ではなくモデルで止めるのは、上限がモデルごとだから）。2026-12-15 から本番で gpt-oss-120b の
1 日の上限に当たり続け、ニュースの要約が 1 件ごとに 30 秒 × 2 回待ってから諦めていた（配信が遅れた）ので入れた。
用途ごとの Groq のモデルは環境変数で分けられる（会話 `CHAT_MODEL`・投稿の判定 `MODERATION_MODEL`・相場の予測
`FORECAST_LLM_MODEL`）。投稿の判定は、上限に当たると別のモデル（`MODERATION_FALLBACK_MODEL`）に尋ね直す（9.1）。
答えが返るたびに 1 日の残りを INFO のログに出し（`Groq に尋ねました … 1 日の残り=57/100`）、Bot は回数と残りを
`/metrics` にも出す（MONITORING.ja.md の 3.）。ニュース（Bot の配信と、管理画面の開発者パネルの試し送り）は、2026-12-21 から Groq を
使わない（11.2。`NEWS_SUMMARY_MODEL` は消した）。

外部サービスは落ちる前提で書く。取れなかったら既定値・空リスト・要約なしで
続け、機能全体は止めない。

### ffmpeg の解決

1. `DJAUDIO_FFMPEG_PATH` の明示指定
2. システムの `ffmpeg`（PATH。Bot のイメージには apt の ffmpeg が入っている）

もとの Python にあった、`imageio-ffmpeg` で自動で取ってくる段は無い（Rust のイメージは apt の ffmpeg を使う）。

---

## 14. 全体を貫く約束

コードの中で繰り返し守っている規則。新しく足すときもここに合わせる。

### 同じ判定を2箇所に書かない

片方だけ直して取りこぼす、が実際に何度も起きた。判定は1つの関数に寄せ、
関連する2つの問い（「開発者パネルは存在するか」と「この人は開発者か」など）が
別々の読み方をしている状態を作らない。プロセスをまたいで同じであるべきものは土台の crate
（`sycs-core`・`sycs-web`）に置く（→ 1節）。

### 設定は読む側まで通す

保存できて画面にも出るのに、送る側が一度も読んでいない、という設定が実際に
あった（当時あった VC録音の通知チャンネル）。設定を足したら、それを**使う**場所まで
繋がっていることを確かめる。管理画面の宣言に足した入力欄に、読む関数・書く関数・検証の規則が
揃っていることはテストが確かめる（→ 6.1）が、**Bot がその鍵を読んでいるかは、機械では確かめていない。**

### 黙って何もしない分岐を作らない

条件に当たらなかったとき、依頼だけ消えて「受信」「完了」のログが残り、
何も実行されないまま成功に見える、という状態を避ける。理由を1つに特定して
ログへ残す。

誤りを捨てるときも、必ず理由を残す。「捨ててよい」と判断した根拠を
コメントに書く。

### 既定は安全側・不明は出さない・不都合も隠さない

- 設定を読めないまま動き出さない（空の設定はセキュリティの機能を全部切ったのと同じに見える）
- 監査履歴の保持期間は伸ばす方向にしか変えられない
- 予測は「何もしないより良いか」を本番で常時測る

### 環境変数は sycs_core::env を通す

`X=`（空文字で宣言だけ）や壊れた値で、起動ごと落ちたり、空文字がカレント
ディレクトリになって書く側と読む側で場所がずれたりしないように、環境変数は
`rust/crates/sycs-core/src/env.rs` で読む。未設定・空文字・空白だけはどれも「未設定」、
**読めない値は panic せず**理由を警告に残して既定値へ倒す。範囲のクランプも警告に残す
（黙って値が変わらないように）。小数の NaN と無限大は弾く。

### 非同期の仕事の中で重い同期の処理をしない

どのアプリも tokio のマルチスレッドの実行器で動くので、1 つの処理が長くかかっても、ほかの要求やイベントは
別のスレッドで進む（もとの Python は 1 本のイベントループで全部を回していたので、どこか 1 か所が止めると
全部が止まり、止まった場所を名指しで残す見張り〔`stall` のカテゴリ〕が要った。Rust には無い。
[ADMIN.ja.md](ADMIN.ja.md) の「動作が重いときに読むところ」）。それでも、画素を回す・大きいファイルを
読み書きする・大きい XML を読むといった重い同期の処理は、`tokio::task::spawn_blocking` で専用のスレッドへ
逃がす（地震の札と地図、アバターの代表色、ニュースの RSS、DJAudio のファイルの扱いと ID3 の書き込み）。
非同期の仕事のスレッドを長く占めると、そのスレッドに載っているほかの仕事が待たされる。

### 数値の桁を落とさない

Discord の ID は19桁で、JavaScript の数値では正確に扱えない。JSON へ入れる
ときは文字列にする（→ 6.3）。

### 表示のための処理はサーバでやる

一覧の絞り込み・ページ送り・ラベル化・JST 整形はサーバ側に置き、クライアントは
受け取った文字列を並べるだけにする。件数が増えるほど重くなる形を作らない。

---

## 15. 検証

DB も Discord も要らない範囲で、機械的に確かめられるものは全部確かめる。
**手元の PC では回さない。** 全部 GitHub Actions で回す（何がいつ回り、落ちたら何をするかは
[CI.ja.md](CI.ja.md)）。

| 何を | どう |
|---|---|
| Rust の整形と lint | rustfmt と clippy（警告も落とす）。`unsafe` はワークスペースで禁止、公開するものには説明が要る（`missing_docs`） |
| Rust のテスト全部 | 本番の CPU（Sandy Bridge）のふりで回す。本物の Postgres 16 を立て、Postgres が要るテストは `#[ignore]` を付けて CI が `--include-ignored` で必ず回す（SQLite で代用しない。LISTEN/NOTIFY と `FOR UPDATE SKIP LOCKED` が無く、効いているかを確かめられない） |
| イメージ | 作ったイメージを本番の CPU のふりで起動し、本番の compose と同じ付け方で起こす。全部を一緒に起こし、nginx を通して管理画面・Web・配信・`/metrics`・バックアップに届くことと、バックアップから戻す手順（[BACKUP.ja.md](BACKUP.ja.md)）を通す（`docker/stack-smoke.sh`） |
| 変異テスト | 下の 15.2 |
| nginx が自分で返す答え | 作ったイメージに、基準（`rust/apps/web/tests/fixtures/static_files`・`web_shell`）を突き合わせる（`docker/nginx/smoke.sh`） |
| 文書と宣言 | [ADMIN.ja.md](ADMIN.ja.md) の設定表は、設定パネルの宣言（`schema.json`）から道具が作る。[COMMANDS.ja.md](COMMANDS.ja.md) は、Bot が登録する定義（`definitions.json`）と突き合わせ、定義が Discord の受け付ける形かも見る（`tests/test_docs_match_declarations.py`） |
| 残った Python（CI の道具） | ruff・black・unittest（compose・workflow・Dockerfile・nginx の設定の噛み合わせ） |

本番でしか確かめられないもの（本物の Discord・本物の外のサービス・本番のデータ）は、上げたあとに
人が確かめる（[UPGRADE.ja.md](UPGRADE.ja.md) の 3.）。

### 15.1 もとの Python と同じ答えを返すことの確かめ方（基準）

Rust に移すとき、移した機能ごとに、**本物の Python に同じ入力を与えて答えさせたもの**を基準として残し、
Rust のテストがそれと 1 例残らず突き合わせる形で確かめてきた。

- 基準は `rust/**/tests/fixtures/` の下（`expected.json` など）。突き合わせるテストは `tests/*_golden.rs`
- 純粋な関数だけでなく、流れも比べる。Discord・Groq・VirusTotal・配信元などを「記録するだけの偽物」に
  差し替えて Python の処理を回し、外への働きかけ（送ったもの・その順・書き戻した設定・鍵の並び）を基準にした。
  Rust の側も同じ偽物をテストの中に立てて、同じ並びになるかを見る
- Python と Rust で答えがずれやすい所（`re` の文字の種類・`str.lower()`・casefold・`repr()`・float の書き方・
  `Decimal`・JSON の書き方・Pillow の画素）は、Python の振る舞いを型と順のまま写し、Python 3.13 から作った
  表（`*.tsv`）を持つ
- わざと Python と違えたところは、そのモジュールの説明の「Python と違うところ」に理由つきで書いてある
- スラッシュコマンドの定義（`rust/apps/bot/src/commands/definitions.json`）と設定パネルの宣言
  （`rust/apps/admin/tests/fixtures/schema/schema.json`）も、もとは Python の定義から書き出したもの

**Python を消したので、基準はいまあるもので固定になった。** 基準を作った道具（`generate.py` と
`tools/fixtures/regen.py`）は Python のアプリと一緒に消え、CI が基準を作り直すことはもう無い。
これからは:

- 基準・`definitions.json`・`schema.json`・`*.tsv` の表は、**手で直す正本**。振る舞いを変えるときは、
  コードと基準を同じコミットで直し、なぜ答えが変わるのかをコミットに書く（基準の「Python と同じ」は、
  「決めた答え」に意味が変わる）
- 移し元を読みたいときは、Rust のコードの説明が指す Python のファイルを、タグ `prod-9d8e163`（と、消す前の
  コミットの履歴。基準を作った道具もそこにある）で読む

### 15.2 変異テスト

テストが本当に何かを守っているかを、コードを 1 か所ずつわざと壊して確かめる（`tools/mutate/`）。

- 一覧は `tools/mutate/lists/` の下に書く（壊し方の並び。**最初の 1 つは何も変えないもの**で、これが
  通らないと、ほかの結果は全部「落ちた」に見えて何も確かめていないことになるので、そこで止める）
- プルリクエストが一覧を足すか変えると、CI がその一覧を自動で回す。捕まらない変異（`SURVIVED`）が
  1 つでもあれば落ちる
- 塊ごとに一覧を足してきた（`*_rust.py`）。テストを書いたら、外すと落ちることを変異で確かめる

### テストの書き方の方針

- **「同じことがまた起きたら落ちる」形で書く**。直したバグには、その症状を
  再現するテストを足す
- 直した内容を外したコピーで、実際にそのテストが落ちることを確かめる（変異テスト）。
  落ちないテストは何も守っていない
- ブラウザの中でしか起きないこと（描画・レイアウト）は、いまは機械で確かめる道具が無い
  （もとは Python の playwright の道具 `tools/check_admin_ui.py` があった）。**再現できないものは「できない」と書く**
- テストの説明に「なぜこれを守るのか」を書く。何を確かめているかは
  コードを読めば分かるが、なぜ大事かは書かないと残らない

---

## 16. 分かっている限界

| こと | 内容 |
|---|---|
| 依頼の遅延 | 管理画面からの操作が Bot に届くまで最大30秒 |
| 管理画面は 1 プロセス | メトリクス・監視・レート制限がプロセスの中。複数動かすと表示値がズレ、監視が多重に走る。レート制限は管理画面を作り直すと 0 に戻る |
| 設定の書き込み | 排他で、競合すると最大10秒待つ。待つのは非同期の問い合わせなので、ほかの仕事は止まらない（[5.1](#51-設定を書くときにほかの仕事を止めない)）が、書き込みが稀であることは前提のまま |
| 表の形の変更 | 移行の仕組みが無い。相場の DB は Alembic の `0005` の形のまま（→ 2.2）。形を変えるときは、作る文と、既にある DB を直す手順の両方を足す必要がある |
| 基準が固定 | もとの Python に答えさせて基準を作り直すことはできない（→ 15.1）。振る舞いを変えるときは、基準を手で直す |
| スパム / レイド検出 | プロセス内のメモリだけで動く。Bot を再起動すると履歴が消え、複数インスタンスでは共有されない |
| 予測 | 時系列外挿に予測力が無いことは実証済み。外部シグナルが効くかはまだ分からないので、中心の傾きを厳しく制限し、当たった実績のぶんだけ使う。モデルを検証する道具は、いまは無い（→ 12.4） |
| 予測の材料の欠損 | 収集ジョブが止まると履歴に穴が空く。系列側で吸収しているが、穴が大きいほど区間は広がる |
| 監査ログからの実行者特定 | BAN / KICK の実行者は Discord の監査ログを引いて特定する。権限が無い、または反映が遅れると取れない |
