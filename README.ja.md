# SYCS Voldemort

Discord サーバーの運営を楽にするための Bot と、その管理画面をまとめたものです。

金や銀の相場を調べる、AI と雑談する、入退室を記録する、地震が来たら知らせる、
音楽を流す、メッセージを読み上げる — こうした機能が1つの Bot に入っています。

設定は **Discord のスラッシュコマンドからでも、ブラウザで開く管理画面からでも**
変更できます。どの機能をどちらから触れるかは
[docs/FEATURES.ja.md](docs/FEATURES.ja.md) の早見表にまとめてあります。

English: [README.md](README.md)

ライセンス: [MIT License](LICENSE)（Copyright (c) 2026 Hibiki Suzuki）。第三者資産・依存ライブラリについては [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) を参照してください。

## 入っている機能

- 貴金属（金・銀・プラチナ）の価格照会
- AI との会話（応答するチャンネルを指定可能）
- 監査ログ、ユーザー状態の長期保存
- 入退室のあいさつ、ボイスチャンネルの参加通知
- スティッキーメッセージ、リアクションロール
- Google ニュースの配信、地震アラート（P2PQuake）
- 音楽のダウンロード再生（DJAudio-DL）
- テキスト読み上げ（声設定・辞書つき）
- 不審な動きの検知
- 管理画面と、貴金属価格の Web トラッカー

## 2. 全体構成

どれも Rust（`rust/`）で書いてあり、CI が作って GHCR に置いたイメージを、本番の `docker-compose.yml` が取ってきて
動かします（本番のサーバーでは何も作りません）。以前の Python のアプリ（`main.py`・`admin_main.py`・`web_main.py`）は
2026-11-30 に消しました。

| プロセス | 場所 | 役割 |
|---|---|---|
| Discord Bot | `rust/apps/bot` | Discord イベント処理とスラッシュコマンド |
| 管理画面 | `rust/apps/admin` | 管理画面 |
| Web | `rust/apps/web` | 金属価格トラッカーの API |
| 配信 | `rust/apps/cdn` | DJAudio-DL の配信（`/dlaudio/`） |
| nginx | `docker/nginx` | 外からの入口。管理画面と Web の静的ファイルと、Web の画面（`index.html`・`sw.js`）を返す |

Rust のコードの説明は [rust/README.ja.md](rust/README.ja.md) にあります。

---

## 3. 動かし方

本番は Docker Compose で動かします（`docker-compose.yml`）。環境変数は [docs/SETUP.ja.md](docs/SETUP.ja.md)、
上げ方・確かめ方・戻し方は [docs/UPGRADE.ja.md](docs/UPGRADE.ja.md) にあります。
k8s（k3s）で複数のノードに分けて動かすときのマニフェストは `deploy/k8s/`、手順は [docs/K8S.ja.md](docs/K8S.ja.md) にあります
（本番はまだ compose です）。

---

## 4. 開発時の確認

テスト・ビルド・整形・変異テストは、全部 GitHub Actions で回します（`main` への push と pull request。入口は
`.github/workflows/ci.yml`）。何が回り、落ちたら何を見るかは [docs/CI.ja.md](docs/CI.ja.md) にあります。

---

## ドキュメント

| | |
|---|---|
| [docs/DESIGN.ja.md](docs/DESIGN.ja.md) | 全体の設計。どう作られているか、なぜそうしたか |
| [docs/FEATURES.ja.md](docs/FEATURES.ja.md) | 全機能の詳細と、機能ごとの管理導線の早見表 |
| [docs/COMMANDS.ja.md](docs/COMMANDS.ja.md) | スラッシュコマンド一覧（一般 / 管理 / セキュリティ / DJAudio / TTS） |
| [docs/SETUP.ja.md](docs/SETUP.ja.md) | Docker Compose、環境変数、マルチインスタンス運用 |
| [docs/ADMIN.ja.md](docs/ADMIN.ja.md) | 管理UIの使い方、データの保存先 |
| [docs/BACKUP.ja.md](docs/BACKUP.ja.md) | 何が保護されていて何が保護されていないか、戻し方、復元リハーサル |
| [docs/UPGRADE.ja.md](docs/UPGRADE.ja.md) | 本番を上げるとき。今どの版で動いているか、何が変わるか、上げたあとの確認、戻し方 |
| [docs/K8S.ja.md](docs/K8S.ja.md) | k8s（k3s）で複数のノードに分けて動かすとき。compose との違い、k3s の立て方（3 台とも server）、ディスク（1 台 32GB）の内訳とログを残せる年数、Secret の作り方、Cloudflare のトンネル（クラスターの中）、移し方と戻し方 |
| [docs/MONITORING.ja.md](docs/MONITORING.ja.md) | Netdata から何が見えるか、立てるべきアラーム、読めないときの切り分け。公開の稼働状況ページ（Statuspage）へ何を送るか |
| [docs/TROUBLESHOOTING.ja.md](docs/TROUBLESHOOTING.ja.md) | よくある詰まりどころ、ディレクトリ概要 |
| [docs/CI.ja.md](docs/CI.ja.md) | CI（GitHub Actions）のしくみ。何がいつ回り、何が自動で、落ちたら何を見るか |
| [Wiki](https://github.com/SYCS-Development/SYCS-Voldemort/wiki) | 終わった計画と、本番を上げ終えた版の記録 |
| [CONTRIBUTING.ja.md](CONTRIBUTING.ja.md) | 手を入れるときの約束ごと。コミットの書き方、テストの検証の仕方、型検査で防御を外さないこと |
