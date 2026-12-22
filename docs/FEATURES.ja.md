# 機能の詳細

[← README.ja.md に戻る](../README.ja.md)

どの機能も Rust で動いています（Bot は `rust/apps/bot`、管理 UI は `rust/apps/admin`、Web トラッカーは
`rust/apps/web` と nginx）。作りと理由は [DESIGN.ja.md](DESIGN.ja.md)、コマンドの一覧は [COMMANDS.ja.md](COMMANDS.ja.md)。

---

## 1. 機能一覧（具体）

### 1.1 金属価格コマンド
- `/metal gold` `/metal silver` `/metal platinum` `/metal all`
- JPY ベースで価格取得し、グラム指定で合計額を表示
- Embed で見やすく出力

### 1.2 AI 会話（チャンネル制御あり）
- 指定チャンネルのみ AI 応答（`/chat set` / `/chat clear`）。応答は Cloudflare Workers AI、使えないときは Groq
- 人ごと・サーバーごとに会話の履歴（直近 20 件）を保持
- 応答チャンネルでも、リンクや添付のある発言はセキュリティ検査を通る
- どちらへの問い合わせも失敗したときは、決まった短い文だけを返す（誤りの中身はログにだけ残す）

### 1.3 監査ログ
- ログチャンネルとログレベルを設定可能（`NONE/ERROR/INFO/DEBUG`）
- 主な対象イベント:
  - メッセージ削除/編集
  - VC 参加/退出/移動
  - メンバー参加/退出
  - ニックネーム変更、ロール変更
  - タイムアウト、BAN/UNBAN

### 1.3.1 ユーザー状態監査DB（10年保持）
- `user_state_current`: 各ユーザーの最新状態（在籍/BAN/Timeout/ロール/権限）を保持
- `user_state_event`: 参加/退出、BAN/KICK、VC入退室、ロール変更などを時系列保存
- 保持期間は既定10年（`USER_STATE_RETENTION_DAYS=3650`）で、古い履歴は定期削除。
  10年は下限でもあるため、環境変数で伸ばすことはできても短くはできない
- 価格データDB（`POSTGRES_DB`）とは別DB（既定 `USER_STATE_POSTGRES_DB=user_state_audit`）で管理可能
- DB不整合時はテーブル再生成を試み、定期突合で同期ズレ（在籍/BAN/Timeout/JSON破損）を自動補正
- 管理UIの「ユーザー状態監査」アプリで検索・閲覧可能（旧URL `/admin/users/state` からも開けます）

### 1.4 ウェルカム / グッバイ
- 参加/退出時の自動メッセージ
- テンプレート変数対応: `{user}` `{username}` `{server}` `{count}`

### 1.5 VC 通知
- VC 参加/退出/移動を専用チャンネルへ通知
- 退出時は通話時間を表示
- ロールメンション通知（参加・移動時のみ。退出時はメンションしない。同じサーバーで 10 分に 1 回まで）

### 1.6 スティッキーメッセージ
- チャンネルごとに固定メッセージを維持
- 新規投稿に追従して再掲

### 1.7 リアクションロール
- メッセージID + 絵文字ごとにロール付与/解除
- Unicode 絵文字 / カスタム絵文字対応

### 1.8 Google News フィード
- キーワード検索を定期実行して新着を投稿
- 送るのは信用できる媒体の記事だけ（全国紙・通信社・在京テレビ局・海外の通信社・経済誌・公的機関など。環境変数 `NEWS_TRUSTED_DOMAINS_ADD`・`NEWS_TRUSTED_DOMAINS_REMOVE` で足し引き）
- 記事の媒体が自分で書いた説明（`og:description` など）を「記事の概要」として添付（AI の要約ではない。取れなければ付けない。Google の回数の制限で取れなかった分は、1 時間のうちに取り直して付け足す）
- フィード上限: 1サーバー最大10件
- 間隔: 60〜1440 分（60 分より短くはできない。Google News の回数の制限に当たらないように。以前の設定で 60 分より短いフィードは 60 分として回す）
- 取りに行く時刻は時計の区切り（日本時間）にそろう: 60 分なら毎時 0 分、120 分なら 0・2・4…時の 0 分、1440 分なら 0 時。
  Bot を起動した時刻には引きずられない（19:39 に起動しても、次は 20:00）。止まっていて区切りを飛ばしたフィードは、
  動き出した最初の 1 分で 1 回取る
- Google News に回数の制限（429）で断られたら、その回を打ち切って 5 分後に取り直す（抜けない）
- 重複抑止（既出記事ハッシュ管理。フィードごとに直近 300 件）

### 1.9 地震アラート（P2PQuake）
- WebSocket 常時接続で地震情報を配信
- 通知タイプの ON/OFF 切り替え:
  - `eew_forecast`, `eew_warning`, `tsunami`, `quake_info`, `bot_news`
- 最小震度フィルタ設定あり
- 最大震度の札と震度分布の地図を画像で付ける

### 1.10 DJAudio-DL
- 監視チャンネルに投稿された URL から MP3 を生成して配信リンクを送信
- Deezer で曲名・アルバムなどを探して MP3 のタグを補う
- 期限付き配信リンク（TTL）で提供し、期限後に自動削除
- 対応: YouTube（YouTube Music・youtu.be を含む） / SoundCloud / Bandcamp / ニコニコ動画 / TikTok。
  これ以外のドメインは受け付けない
- 非対応（理由を返す）: Spotify / Apple Music / Amazon Music
- 設定可能:
  - 監視チャンネル（URL を投稿するチャンネル）
  - 出力チャンネル（MP3 リンクを送信するチャンネル。未設定時は監視チャンネルに返信）
  - TTL
  - クールダウン
  - 1メッセージあたりのURL上限

### 1.11 TTS 読み上げ

- 指定テキストチャンネルに投稿されたメッセージを、指定 VC で自動読み上げ
- [Style-Bert-VITS2](https://github.com/litagin02/Style-Bert-VITS2)（`server_fastapi.py`。CT tts-01 の GPU）で音声合成し、
  返ってきた wav を VC で再生（ffmpeg は使わない）。2026-12-21 に Mac 専用の「OSX TTS API」から替えた
- 声は「モデル名」か「モデル名/スタイル」（/tts default_voice・/voice set の補完に、使える声が出る）。一覧に無い声
  （前の Mac の声など）は既定の声で読む
- 長い発言は文の切れ目で分けて、順に合成・再生する（1 回に送るのは `TTS_MAX_CHARS` 文字まで）
- 読み上げ前の自動テキスト前処理:
  - URL → `URL`、メンション → `メンション`、チャンネルリンク → `チャンネル`、ロール → `ロール`、カスタム絵文字 → 絵文字名
  - 最大文字数（既定 100 文字）を超えた部分は「、以下省略」に置換
- **辞書機能**: 単語 → 読み替えテキストの変換表をサーバーごとに管理
- **ユーザー個別設定**: 声の名前・速度をユーザーごとに保存
- **自動 VC 参加**: 設定済み VC に人間が入ると Bot も自動接続、全員退出で自動退出
- 複数メッセージはキューで順番に再生（同時再生なし）
- 設定可能:
  - 読み上げ対象テキストチャンネル（複数可）
  - Bot が入る VC チャンネル
  - サーバーデフォルトの声と速度
  - 最大読み上げ文字数

### 1.12 セキュリティ検知
- スパム判定（同じ内容を 60 秒に 3 回・内容を問わず 10 秒に 8 回。全角と半角・大文字と小文字の違いは同じとみなす）
- Unicode トリック（文字の向きの細工）検知
- VirusTotal URL/添付スキャン
- AI による投稿の判定（Cloudflare Workers AI、使えないときは Groq）
- 新しいアカウント（作って 7 日未満）・参加して間もないメンバーを判定の材料にする
- VC レイド検知（入って間もない人が同じ VC に 20 秒に 5 人）
- 措置: 危険な投稿は消して 24 時間のタイムアウト、スパムだけなら消して 10 分のタイムアウト。
  タイムアウトを使うのはサーバーごとの設定で有効にし、Bot に権限があるときだけ（既定は無効。そのときは
  危険な投稿で全ロールを外し、スパムは消すだけ）
- サーバーの管理者（オーナーも）・信頼済みユーザー / バイパスロールは検査を飛ばす
- 秒・回数・日数は環境変数で変えられる（`docker-compose.yml` の `sycs-voldemort` に既定と意味がある）

### 1.13 管理 UI
- Discord OAuth ログイン
- サーバー単位設定
- Web 上で以下を管理:
  - ログ設定、AI 応答、ウェルカム/グッバイ、VC 通知
  - スティッキー、リアクションロール、ニュース
  - 地震アラート、DJAudio、TTS 読み上げ、セキュリティ
  - ユーザー状態監査（参加/退出、BAN/KICK、アビリティ履歴）
  - サーバーのデータの削除
- 監視（CPU・メモリ・TPS・インシデント）
- 開発者パネル（`/admin/dev`）— 特定ユーザー専用:
  - メッセージ直接送信・転送 / ニュース手動配信 / 地震速報リプレイ
  - 定期タスクの即時実行（Bot への依頼）
  - ギルド設定 JSON 閲覧・エクスポート・インポート
  - 通知テスト送信（ウェルカム / グッバイ / VC 通知 / ログ出力 / スティッキー / リアクションロール / 読み上げ）
  - Discord ユーザー検索（Snowflake → アカウント情報）
  - スティッキーメッセージ全件一覧
  - 環境変数チェッカー（秘密情報は先頭 4 文字だけ。既定値で動いている変数はその旨を表示）
  - DJAudio MP3 キャッシュ管理
  - ログビューア（Bot / 管理 UI / Web / 配信。自動更新対応）
- SQL エディタ — 特定ユーザー専用（既定は読み取り専用）

### 1.14 Web トラッカー
- 金属価格 API
- 価格予測
- Push 通知（PWA）
- 画面と静的ファイルは nginx が返し、API は `rust/apps/web` が返す

### 1.15 機能と管理導線（早見表）

管理 UI 側の URL は、開くとデスクトップ上の該当ウィンドウが立ち上がります
（`/admin/overview#tts` のようにハッシュでも同じ画面を直接開けます）。

| 機能 | Discord 側 | 管理 UI 側 |
|---|---|---|
| ログ / AI 応答チャンネル | `/log channel` `/log level` `/chat set` `/chat clear` | `/admin/settings/logging` |
| ウェルカム / グッバイ | `/greeting welcome channel` `/greeting welcome message` `/greeting goodbye channel` `/greeting goodbye message` `/greeting status` | `/admin/settings/welcome` |
| VC 通知 | `/vcnotify set` `/vcnotify clear` | `/admin/settings/vc-notify` |
| スティッキー | `/sticky set` `/sticky clear` `/sticky list` | `/admin/settings/sticky` |
| リアクションロール | `/reactionrole add` `/reactionrole remove` `/reactionrole list` | `/admin/settings/reaction-roles` |
| Google News | `/news add` `/news remove` `/news list` | `/admin/settings/news-feeds` |
| 地震アラート | `/quake channel` `/quake min_scale` `/quake type` `/quake status` | `/admin/settings/earthquake` |
| セキュリティ除外設定 | `/trusted add` `/trusted remove` `/trusted list` `/bypass add` `/bypass remove` `/bypass list` | `/admin/settings/security` |
| DJAudio-DL | `/djaudio channel` `/djaudio output` `/djaudio status` | `/admin/settings/djaudio` |
| TTS 読み上げ | `/tts *` `/voice *` `/dict *` | `/admin/settings/tts` |
| ユーザー状態監査 | （イベント自動収集） | `/admin/users/state` |

---
