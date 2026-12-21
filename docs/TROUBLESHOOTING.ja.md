# 詰まったときは

[← README.ja.md に戻る](../README.ja.md)

---

## 9. よくある詰まりどころ

### DJAudio が動かない
- `/djaudio channel` で監視チャンネルを設定済みか
- `DJAUDIO_BASE_URL` が外部アクセス可能な URL か（返ってくるリンクの頭になる）
- `DJAUDIO_FFMPEG_PATH` を設定しているなら、不正なパスになっていないか（イメージには ffmpeg・yt-dlp・deno が
  入っているので、ふつうは設定しない）
- Bot のコンテナの `/tmp` が `exec` つきで付いているか（compose の `tmpfs: - /tmp:exec`）。yt-dlp は起動のたびに
  中の部品を `/tmp` に書き出して読み込むので、`noexec` だと `libz.so.1: failed to map segment from shared object` で
  全部失敗する（2026-11-29 に本番で起きた）
- リンクは開けるのに落とせないなら、配信（`sycs-voldemort-cdn`）と nginx のログ（`cdn.log`・
  `docker logs sycs-voldemort-nginx`）

### TTS が動かない
- `TTS_BASE_URL` が合成の API（Style-Bert-VITS2。本番は tts-01 の `:5000`）を指しているか（前の Mac の API の
  `:8080` のままだと、全部の発言が「読み上げを合成できませんでした」になる）
- 合成の API が起動しているか（`GET /status` が 200。`GET /models/info` にモデルが並ぶか）
- Bot のログ（カテゴリ `tts`）に `読み上げの API に断られました … 422` が出ているなら、本文の頭（FastAPI の
  `detail`）を見る。`model_name=… not found`・`style=… not found` は声の名前が違う（`TTS_DEFAULT_VOICE`・
  `TTS_VOICES` に一覧に無い名前を書いていないか）。文が長すぎる（`String should have at most …`）なら、
  `TTS_MAX_CHARS` が tts-01 の `config.yml` の `server.limit` より大きい
- 500 が続くなら tts-01 の GPU のメモリを疑う（モデルを使うたびに読み込むので、`TTS_VOICES` で使う声を絞る）
- `/tts enable` / 管理 UI で TTS が有効になっているか
- `/tts vc` または管理 UI で VC チャンネルが設定されているか
- `/tts add_watch` または管理 UI で読み上げチャンネルが設定されているか
- Bot に VC への接続権限があるか
- Bot のログ（開発者パネルのログ。Bot の `tts` と `voice` のカテゴリ）に、合成や VC への接続の失敗が出ていないか
  （読み上げは、合成の API が返した wav をそのまま鳴らす。ffmpeg は使わない。ffmpeg を使うのは DJAudio だけ）

### 管理 UI にログインできない
- `DISCORD_CLIENT_ID/SECRET/REDIRECT_URI` が一致しているか
- Discord Developer Portal の Redirect URL と同じか

### ログイン後にサーバー選択でログイン画面に戻る
- `ADMIN_FLASK_SECRET_KEY` を設定していない場合は、`admin.log` に `セッションシークレットの表に届かず…一時キーを使用します` の警告が出ていないか確認（Postgres に届かないまま起動すると、その場限りの鍵になり、再起動のたびにログインが切れる。届くようになってから管理画面を起こし直す）
- `data/` ディレクトリ（`SETTINGS_DIR`）が書き込み可能か確認（Docker では `app_data` ボリュームのマウントを確認）

### コマンドが見えない
- Bot は、起動のたびにスラッシュコマンドの定義を Discord に登録し直す（`BOT_SYNC_COMMANDS`。既定は真）。偽に
  していないか。失敗していれば、Bot のログに `スラッシュコマンドを登録できませんでした` が出る
- 古いコマンド名（旧命名）を使っていないか

### 開発者パネルの「ログ」が古い・出ない
- 開発者パネルは、`sycs_runtime` の表 `app_log` にそのプロセスの行があれば表を読み、無い・3 秒で読めなければ
  `data/logs/<名前>.jsonl` を読む（どちらも同じ絞り方。[DESIGN.ja.md](DESIGN.ja.md) の 2.2）。表から読んでいるかは、
  `/admin/api/dev/logs` の答えの `path` が `app_log:<名前>` かで分かる
- 表に新しい行が入っていないなら、そのプロセスの `<名前>.log` に `ログを DB の表 app_log へ送れずに捨てました` が
  出ていないか（`sycs_runtime` が無い・届かない・遅い）。ファイルには全部書いてあるので、`tail -f data/logs/<名前>.log`
  で追える
- 配信（cdn）のログは、まだ表へ送っていない（パネルはファイルを読む）
- 表は台（`instance`。`HOSTNAME`）を区別して持つが、パネルではまだ絞れない（全部の台の行が時刻の順に並ぶ）

---

---

## 10. ディレクトリ概要

アプリは全部 Rust です（`rust/` の下。中身の地図は [rust/README.ja.md](../rust/README.ja.md)、設計は
[DESIGN.ja.md](DESIGN.ja.md)）。

```text
rust/               # アプリの本体（cargo のワークスペース）
  apps/bot/         #   Discord Bot（serenity）。スラッシュコマンドの定義は src/commands/definitions.json
  apps/admin/       #   管理 UI。設定の宣言（何が設定できるかの単一の情報源）は tests/fixtures/schema/schema.json
  apps/web/         #   Web トラッカーの API（/api・/health）と定期の仕事。相場の DB の表も作る
  apps/cdn/         #   DJAudio の配信（/dlaudio/）
  crates/           #   共有の土台（sycs-core・sycs-web・sycs-text・sycs-imaging）
  tools/voice-check/ #  VC で音が届くかを人の耳で確かめる道具
webapp_admin/       # 管理 UI のブラウザ側（イメージに焼き込む）
  static/js/        #   デスクトップUI（ウィンドウ管理 / フォーム生成）。nginx が返す
  templates/        #   HTML のひな形（管理 UI が起動のときに読む）
webapp/static/      # Web トラッカーの画面と静的ファイル（nginx が返す）
docker/             # イメージの作り方（*.Dockerfile）・nginx の設定（nginx/）・バックアップ・Netdata の設定・CI の確かめ（*-smoke.sh）
assets/             # 地震の地図の県の形（rust/apps/bot/assets/ に同じものを置いて焼き込む）
scripts/            # イメージを作るときに CSS・JS を最小化する道具
tools/              # 変異テスト（mutate/）・CI の分担（ci/）・アイコンと県の形を作り直す道具
tests/              # compose・nginx・CI の噛み合わせのテスト（Python）
docs/               # 文書
```

---

## 11. Web トラッカーのキャッシュ設計（Cloudflare 配下）

キャッシュ層は「ブラウザ / Cloudflare エッジ / Service Worker」の3段になっている。
更新が反映されない場合はこの表の想定と実際のレスポンスヘッダを突き合わせること。

| 対象 | origin が返す Cache-Control | 意図 |
|---|---|---|
| `/`, `/index.html` | `no-store, no-cache, must-revalidate, max-age=0` | 常に最新を配り、中の `?v=` で他アセットを制御する |
| 存在しない URL（`/fdfsdfd` など） | `no-store, no-cache, must-revalidate, max-age=0` | 404 と案内のページ（画面は返さない。`/api/` などの予約の先頭の下は、JSON の 404） |
| `/sw.js` | 同上 | Service Worker 自体が古いまま固定されるのを防ぐ |
| `/static/*?v=...` | `public, max-age=31536000, immutable` | 内容ハッシュ付きURLなので永久キャッシュしてよい |
| `/static/*`（クエリ無し） | `public, max-age=300, must-revalidate` | sw.js のプリキャッシュ等が使う素のURL |
| `/api/prices/history`・`/api/prices/calculate` | `public, max-age=20, s-maxage=20, stale-while-revalidate=20` | 20 秒（`API_RESPONSE_CACHE_SECONDS`）だけ、ブラウザと Cloudflare に持たせる |
| `/api/purity/options`・`/api/push/public-key` | 同じ形で 3600 秒 | めったに変わらない（`PURITY_OPTIONS_CACHE_SECONDS`・`PUSH_PUBLIC_KEY_CACHE_SECONDS`） |
| `/api/prices/forecast-weekly` | `no-store, no-cache, must-revalidate, max-age=0` | 予測は作り直した直後から新しいものを見せる |

### バージョンは自動生成される（手動更新は不要）

nginx のイメージを作るときに、`docker/nginx/web_assets.sh` が `static/app.js` と `static/styles.css` の内容から
SHA-256 の短縮ハッシュを計算し、以下を差し込む（返すのは nginx）。

- `index.html` 内の `static/app.js?v=...` / `static/styles.css?v=...`
- `sw.js` 内の `CACHE_NAME`

**リポジトリのソースファイル自体は書き換えず、イメージに焼き込む写しだけを書き換える。**
中身が1バイトでも変われば必ず URL とキャッシュ名が変わるため、「コードは新しいのに
配信は古いまま」という事故が構造的に起きない。逆に中身が同じならバージョンも変わらず、
不要な再ダウンロードも発生しない。

> 以前は `?v=YYYYMMDD-N` と `CACHE_NAME` を手作業で更新する運用だったが、更新漏れで
> 本番に旧アセットが配信され続ける事故が実際に発生したため自動化した。

### origin が Cache-Control を返さないと何が起きるか

Cloudflare は origin が Cache-Control を返さない場合、独自の TTL を勝手に付与する。
実際に `/static/*` で `max-age=300` が注入され、しかも `Age` がそれを超える
（= エッジ側の TTL は別物）という読めない状態になっていた。origin 側で明示することで
ブラウザ・CF 双方の挙動を確定させている。

### 反映されないときの切り分け

```bash
# 1. origin が意図した Cache-Control を返しているか
curl -sD - -o /dev/null https://<host>/static/app.js?v=test | grep -i cache-control

# 2. Cloudflare がクエリ文字列を区別しているか（未知の ?v= が MISS になれば正常）
curl -sD - -o /dev/null "https://<host>/static/app.js?v=bogus-$(date +%s)" | grep -i cf-cache-status

# 3. 実際に配信されている中身が最新か
curl -s https://<host>/static/app.js | grep -c "<期待する新しい識別子>"
```

3 が最新なのに画面が古い場合はブラウザ側（Service Worker 含む）が原因。
`Ctrl+Shift+R`、それでも直らなければ DevTools → Application → Service Workers → Unregister。
