# rust/

アプリの本体です（1 つの cargo のワークスペース。`Cargo.toml`）。本番で動くのは、ここの 4 つのアプリと、その前に
立つ nginx（`docker/nginx/`）・Postgres・Valkey・日次のバックアップです。どう組み合わせて動かしているか、なぜそう
作ったかは [docs/DESIGN.ja.md](../docs/DESIGN.ja.md) にあります。

もとは Python（discord.py・FastAPI）で、2026-11 に機能ごとにここへ移しました。Python のアプリはそのあとリポジトリから
消しました（最後の版は git のタグ `prod-9d8e163`）。コードの説明に「Python の `services/xxx.py` の写し」とあるのは、
その移し元を指します（移し元をたどれるように残してあります）。

## 中身

| 場所 | 中身 | イメージ |
|---|---|---|
| `apps/bot` | Discord の Bot（serenity・songbird）。イベント（ログ・歓迎・VC 通知・スティッキー・リアクションロール・セキュリティの検査・利用者の状態の記録）、スラッシュコマンド（17 グループ・58 個。定義は `src/commands/definitions.json`）、常駐の仕事（ステータス欄・地震の通知と震度の地図・ニュース・DJAudio・読み上げ・利用者の状態の同期と修復・管理画面からの依頼） | `docker/bot-rs.Dockerfile` |
| `apps/admin` | 管理画面。ログイン（Discord OAuth）・設定パネル（宣言は `tests/fixtures/schema/schema.json` を焼き込む）・利用者の状態・監視と Netdata が読む `/metrics`・開発者パネル・SQL エディタ。ブラウザ側のファイルは `webapp_admin/static`・`templates` を使う | `docker/admin-rs.Dockerfile` |
| `apps/web` | 貴金属の公開サイトの API（`/api/*`・`/health`）と、定期の仕事（日次の取り込み・週次予測・Web Push・修復）。相場の DB の表を作る役も持つ（`src/schema.rs`）。画面と静的ファイルは nginx が返す | `docker/web-rs.Dockerfile` |
| `apps/cdn` | DJAudio の配信（`/dlaudio/`）。リンクを確かめ、`sycs_runtime` の表から流す（DB へ移す前のリンクは `X-Accel-Redirect` を返し、ファイルは nginx が送る） | `docker/cdn-rs.Dockerfile` |
| `crates/sycs-core` | 4 つのアプリが共通で使う土台。環境変数の読み方・接続先・ログ（テキストと JSONL）・心拍と数（Valkey へ）・ギルドごとの設定（Postgres。表を作る役も）・管理画面から Bot への依頼の表・利用者の状態の表の形・URL の安全確認（SSRF 対策）・期限つきキャッシュ・Cloudflare Workers AI・Groq・MetalpriceAPI・ホストの CPU とメモリ・Python の値の書き方の写し | — |
| `crates/sycs-web` | 管理画面・Web・配信が共通で使う土台。HTTP の待ち受けと止め方・信頼するプロキシ（`TRUSTED_PROXY_CIDRS`）・パスの戻し方・要求の数・`/health`・`Host` の読み方・自分に 1 回尋ねる道具（イメージの起動の確かめ） | — |
| `crates/sycs-text` | 地震の画像の文字を Pillow 13.0.0 と画素まで同じに描く部品（並べる＝harfrust、輪郭＝skrifa、塗り＝FreeType の smooth ラスタライザの写し）と、最大震度の札。フォントは apt の `fonts-noto-cjk` | — |
| `crates/sycs-imaging` | Pillow 13.0.0 と画素まで同じ結果を出す画像処理（図形・重ね合わせ・LANCZOS の縮小・ガウスぼかし）。震度の地図が使う | — |
| `tools/voice-check` | serenity + songbird の Bot が、DAVE 必須の VC で音を届けられるかを人の耳で確かめる道具（手順は `tools/voice-check/README.ja.md`） | — |

依存の向きは「アプリ → 土台」だけです（アプリ同士は依存しない。Bot と管理画面は Postgres の表でつながる）。
`sycs-text` と `sycs-imaging` は、画素を 1 つずつ回すので、テストのビルドでも最適化を効かせてあります
（`Cargo.toml` の `[profile.dev.package.*]`）。

## 確かめ方

**手元では回しません。** 整形・lint・テスト・イメージの確かめ・変異テストは、全部 GitHub Actions で回します
（何がいつ回り、落ちたら何をするかは [docs/CI.ja.md](../docs/CI.ja.md)）。整形（rustfmt）と `Cargo.lock` は CI が
作り直して、差分をブランチに積みます。

- **テスト**: 本番の CPU（Sandy Bridge）のふり（QEMU）で全部回します。Postgres 16 を立てて回し、Postgres が要る
  テストは `#[ignore]` を付けて、CI が `--include-ignored` で必ず回します（接続先は `SYCS_TEST_DATABASE_URL`）。
  SQLite での代用はしません（LISTEN/NOTIFY と `FOR UPDATE SKIP LOCKED` が無く、効いているかを確かめられない）
- **基準（もとの Python と同じ答えか）**: 移した機能ごとに、本物の Python に同じ入力を与えて答えさせたものを
  `<crate>/tests/fixtures/` に置き、`tests/*_golden.rs` が 1 例残らず突き合わせます。Discord・Groq・VirusTotal・
  配信元などは記録するだけの偽物に差し替え、外への働きかけ（送ったもの・その順・書き戻した設定）まで比べます。
  Python と答えがずれやすい所（`re` の文字の種類・`str.lower()`・casefold・`repr()`・float・`Decimal`・JSON の書き方）は、
  Python 3.13 から作った表（`*.tsv`）を持ちます。わざと Python と違えたところは、モジュールの説明の
  「Python と違うところ」に理由つきで書いてあります
- **変異テスト**: コードを 1 か所ずつわざと壊して、テストが落ちることを確かめます（`../tools/mutate/`。一覧は
  `../tools/mutate/lists/*_rust.py`）。プルリクエストが一覧を足すか変えると CI が回し、捕まらない変異が 1 つでも
  あれば落ちます
- **イメージ**: 作ったイメージを本番の CPU のふりで起動し（イメージの `cpu-check` の段。管理画面・Web・配信は
  `--self-check` で自分に 1 回尋ねる）、本番の compose と同じ付け方で起こし、
  全部を一緒に起こして nginx を通して届くことを確かめます（`docker/*-smoke.sh`・`docker/stack-smoke.sh`）

### 基準は固定になりました

Python を消したので、基準を作り直す道具（各 `generate.py` と `tools/fixtures/regen.py`）は無くなり、**基準はいま
あるもので固定です。** 次のものは、これからは手で直す正本です。

- 基準（`tests/fixtures/**` の `expected.json` など）
- スラッシュコマンドの定義（`apps/bot/src/commands/definitions.json`）。登録は全体の置き換えなので、一部だけ送ると
  残りが Discord から消えます。直したら [docs/COMMANDS.ja.md](../docs/COMMANDS.ja.md) も直します（ずれと、Discord が
  受け付けない形は、CI が落とします。`tests/test_docs_match_declarations.py`）
- 設定パネルの宣言（`apps/admin/tests/fixtures/schema/schema.json`）。[docs/ADMIN.ja.md](../docs/ADMIN.ja.md) の
  設定表は、宣言から CI が作り直してブランチに積みます（`tools/generate_admin_docs.py`。足し方は
  [webapp_admin/HANDOVER.md](../webapp_admin/HANDOVER.md) の 4.）
- Python の振る舞いの表（`*.tsv`）

振る舞いを変えるときは、コードと基準を同じコミットで直し、なぜ答えが変わるのかをコミットに書きます
（基準の意味は「Python と同じ」から「決めた答え」に変わりました）。基準を作った道具を読みたいときは、消す前の
コミットの履歴にあります。

## 守ること

- **版は `=` で固定し、`Cargo.lock` をコミットする。** 依存の版は `Cargo.toml` の
  `[workspace.dependencies]` で 1 回だけ決め、各 crate は `{ workspace = true }` で受け取る。
  Rust 本体は `rust-toolchain.toml`。serenity・songbird を上げるときは、まず `tools/voice-check` で確かめる。
- **本番の CPU は Sandy Bridge（AVX2 無し）。** ビルドは `.cargo/config.toml` で
  `target-cpu=sandybridge` に絞っている。`native` にしないこと。CI はテストも
  Sandy Bridge のふりで動かす。
- **本番のイメージは Debian 系にする。** Ubuntu 26.04 系は glibc が x86-64-v3 を要求し、
  本番では起動しない。
- **イメージは CI が作って GHCR に置き、本番はそれを取ってくるだけ。** 本番のサーバーでは何も作らない
  （上げ方は [docs/UPGRADE.ja.md](../docs/UPGRADE.ja.md)）。
- **イメージに tzdata を入れること。** 無いと `TZ=Asia/Tokyo` が効かず、ログの時刻が UTC になる。
- `unsafe` は書かない（ワークスペースで禁止してある）。公開するものには説明を書く（`missing_docs`）。clippy の
  警告も CI で落ちる。
- **Postgres を使うテストは `#[ignore]` を付け、CI が `--include-ignored` で必ず回す。**
- **表は Rust が作る（空の DB のときだけ。表のある DB には書かない）。** 相場の DB は Web の `src/schema.rs`
  （Alembic の `0005` と同じ形で作り、版の印 `alembic_version` に `0005` を入れる）、設定の 2 つの表は `sycs-core` の
  `settings::ensure_tables`（Bot と管理画面が、読む前に無ければ作る）、利用者の状態と依頼の表は `sycs-core` の
  `user_state::DDL`・`signals::ensure_table`。表の形を変える仕組み（移行）は無い。
- **共有の土台（`sycs-core`）へモジュールを移したら、`crates/sycs-core/src/log.rs` のカテゴリの表（`CATEGORY_RULES`）と
  その下のテストの表に `sycs_core::<名前>` の行を足す**（ログのカテゴリはモジュールの名前から決まる。足さないと
  `other` になり、テストが落ちる）。
- **本番の Bot のトークンで手元から確かめるときは `BOT_ONLY_GUILD_ID` を付ける。** 本番の Bot は
  複数のサーバーに入っているので、絞らないと他のサーバーの出入りに反応して、本番の利用者がいる
  チャンネルへ書いてしまう（ステータス欄も書き換えない）。本番では付けない。手元で並べて動かすときの口は、
  ほかに `BOT_PROCESS_NAME`（ログと心拍の名前）・`BOT_COMMANDS_ENABLED`（同じトークンで 2 つつなぐと、打たれた
  コマンドは両方に届く）・`BOT_DEV_SIGNALS_ENABLED`（依頼を取り合わない）・`BOT_BACKGROUND_WORKER`（地震・ニュース・
  同期を二重にしない）。
