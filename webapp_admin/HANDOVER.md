# WebAdmin 引継ぎメモ

管理UIの構造と、触るときに知っておくべきことをまとめる。
画面の使い方と設定項目の一覧は [docs/ADMIN.ja.md](../docs/ADMIN.ja.md)（設定表は、設定パネルの宣言から道具が作る）。
全体の設計の中での位置は [docs/DESIGN.ja.md](../docs/DESIGN.ja.md) の 6.。

このディレクトリ（`webapp_admin/`）に残っているのは、ブラウザに渡すもの（`static/`）と HTML のひな形
（`templates/`）とこのメモだけ。サーバーは Rust（`rust/apps/admin/`）で、もとの Python（FastAPI）の管理画面は
2026-11 に置き換えて消した（最後の版は git のタグ `prod-9d8e163`）。

---

## 1. 全体の形

```text
ブラウザ                     サーバ（rust/apps/admin/src/）
┌──────────────┐            ┌──────────────────────────────────┐
│ shell.html   │ ← 1枚だけ  │ views.rs・templates/: シェルと公開ページ │
│  + ES modules│            ├──────────────────────────────────┤
│              │ ←─ JSON ─→ │ apps/・users/・dev/・sql/・monitor/: │
│  ウィンドウ  │            │   /admin/api/*                    │
│  フォーム    │            ├──────────────────────────────────┤
└──────────────┘            │ schema.json: 何が設定できるか      │
      ▲                     ├──────────────────────────────────┤
      │ /static/ は nginx   │ sycs_core::settings: 値の読み書き   │
                            └──────────────────────────────────┘
```

- サーバは Rust（axum と tokio）。セッションは署名付き Cookie（`admin_session`。`src/session.rs`）。
  Cookie の形はもとの Python（starlette の `SessionMiddleware` と itsdangerous）と同じ。
- サーバが返すアプリの HTML は **シェル1枚**（`templates/shell.html`）。設定画面はクライアントが
  `/admin/api/apps/{id}` の宣言から DOM を組み立てる。iframe は使わない。
- テンプレートは起動のときに `webapp_admin/templates/` を読み、minijinja で描く（`src/templates/`）。
  書き方は Jinja2 のまま（エスケープ・未定義・改行の扱いを Jinja2 に合わせてある）。読めなければ起動で止まる。
- `/static/` は **nginx が返す**（イメージに焼き込んだ `static/`。JS は最小化してある。CSS は Tailwind が最小化して
  作った `css/app.css` の 1 本。`docker/nginx/Dockerfile`）。管理画面のアプリは `/static/` の中身を返さないが、同じ中身の写しを
  イメージに持ち、ページに書く資産の URL の版（`admin_asset_url`）をそのファイルから決める
  （`src/templates/globals.rs`。置き場は `ADMIN_STATIC_DIR`、既定 `webapp_admin/static`）。
- 設定の永続化は Postgres の `bot_settings_guild` 表（`USER_STATE_POSTGRES_DB`）。読み書きは Bot と同じ
  `sycs_core::settings`（`rust/crates/sycs-core/src/settings.rs`）を通す（管理画面の口は `src/apps/store.rs`）。
  書くと版番号が上がり、`bot_settings_changed` の通知で Bot に届く。`settings.json` は読まない。
- ユーザー状態監査も同じ Postgres（`user_state_current`・`user_state_event`）。

## 2. 起動エントリ

- 管理UI: `rust/apps/admin/src/main.rs`（イメージは `docker/admin-rs.Dockerfile`。compose の
  `sycs-voldemort-admin`。nginx の後ろで 5001 を待ち受ける）
- 1 プロセスで動く。メトリクス（TPS）・監視の巡回・レート制限はプロセスの中で数えるので、複数動かさない。
  `ADMIN_WORKERS` は読まない（2 以上にしても警告を 1 行出すだけ）。もとの Python にあった、レート制限を
  Redis で共有する口（`ADMIN_LIMITER_STORAGE_URI`）は無い。

## 3. ディレクトリ

ブラウザ側（このディレクトリ）:

| 場所 | 役割 |
|---|---|
| `templates/` | シェル（`shell.html`）・ログイン・サーバー選択・ログアウトの確認・エラー・公開ページ（ランディング・ガイド・プライバシー・規約）と共通の足元 |
| `tailwind.css` | CSS のもと（Tailwind への設定だけ。class を拾う先）。テーマは `tools/tailwind/theme.css`（貴金属サイトと共有） |
| `static/css/app.css` | 画面が読む CSS の 1 本だけ。`tools/tailwind/build.py` が `tailwind.css` から作る（手で書かない。CI の Format が作り直す）。見た目は Tailwind CSS と daisyUI の class で付ける（決まりは [docs/DESIGN_SYSTEM.ja.md](../docs/DESIGN_SYSTEM.ja.md)） |
| `static/js/browser-check.js` | 対応していないブラウザで開いたときに、「このブラウザでは使用できません」の案内だけを出す（全部のページが `<head>` で読む。古い書き方で書く。貴金属サイトの `webapp/static/browser-check.js` と同じ中身） |
| `static/js/main.js` | シェルの起動 |
| `static/js/wm/` | ウィンドウマネージャ（`desktop.js`・`window.js`）と、利用者ごとに選ぶ壁紙（`wallpaper.js`。覚える場所はブラウザの `localStorage`） |
| `static/js/lib/motion.js` | 位置を測ってから動かすアニメーション（最小化・最大化・開閉） |
| `static/js/forms/` | スキーマ → DOM のレンダラと明示保存 |
| `static/js/apps/` | 専用画面（monitor / user_state / dev / sql / guild_data） |
| `static/js/aero.js` | シェル以外のページ（ログイン / サーバー選択 / エラー）の「前のページへ」（名前は、以前の Aero 風の見た目のころのもの） |
| `static/js/public.js` | 公開ページ（ランディング）のモバイルナビの開閉 |
| `static/icons/sprite.svg` | 同梱のアイコン（`tools/build_icon_sprite.py` で作り直す） |

サーバ側（`rust/apps/admin/src/`）:

| 場所 | 役割 |
|---|---|
| `main.rs` | 起動。環境変数・セッション鍵（`secret.rs`。ここ以外で鍵を作らない）・テンプレートの読み込み・監視の巡回 |
| `app.rs` | 層の組み立て（セッション → 回数の制限 → セッションの見張り → セキュリティの見出し → 数 → 経路）とエラーの答え |
| `routes.rs` | 経路の表と、パネルの旧 URL（`/admin/settings/logging` など） |
| `../tests/fixtures/schema/schema.json` | **設定パネルの宣言。ここが単一の情報源**（ビルドのときに焼き込む。`apps/schema.rs`） |
| `apps/` | スキーマ駆動の取得・保存・一覧操作（`mod.rs`・`write.rs`）、値を読む関数（`getters.rs`）・書く関数（`setters.rs`）、入力検証（`validation.rs`）、選択肢の解決（`choices.rs`・`voices.rs`）、サーバーのデータの削除（`guild_data.rs`） |
| `users/` | ユーザー状態監査（検索・ページングはサーバ側） |
| `dev/` | 開発者パネル（`DEV_USER_ID` 一致者のみ） |
| `sql/` | SQL エディタ（同上） |
| `monitor/` | 監視の API と、Netdata が読む `/metrics` |
| `views.rs`・`auth.rs` | シェルとギルド選択と公開ページの HTML、Discord OAuth のログイン |
| `security.rs` | ログイン・サーバー選択・開発者・CSRF の確かめ |
| `templates/` | `webapp_admin/templates/` を描く口と、テンプレートから呼ぶ関数（`admin_asset_url`・`icon`・`url_for`） |

## 4. 設定を1つ増やすとき

宣言・読む関数・書く関数・基準を足す。**テンプレートは書かない**（フォームはクライアントが宣言から描く）。
宣言はもとは Python の `schema/panels/*.py` から作っていたが、いまは `schema.json` を手で直す。

1. **宣言**（`rust/apps/admin/tests/fixtures/schema/schema.json`）の、そのパネルに 2 か所足す。
   - `wire.sections[n].fields`: 画面に渡す形（`key`・`label`・`widget`・`nullable`・`required`・`help`、種類に
     よって `choice_source`・`choices`・`default`・`min`・`max`。選択の空〔未設定〕に見せる名前は `empty_label`
     〔読み上げの声の「既定の声」〕）。検証の規則もここから引く（`apps/validation.rs`）
   - `fields`: `section`（何番目のセクションか）・`key`・`get`（読む関数の名前）・`set`（書く関数の名前）
2. **読む関数**を `rust/apps/admin/src/apps/getters.rs` に書き、`GETTERS` に名前で足す（表は名前の順）。
   未設定は `null` に寄せる（返す前に `apps/schema.rs` の `to_json_value` が種類ごとに正規化する）。
3. **書く関数**を `rust/apps/admin/src/apps/setters.rs` に書き、`SETTERS` に名前で足す。書き換えは
   `store.rs` の `transact`（= `sycs_core::settings`）を通す。設定の JSON を直接書かない。
4. **Bot がその鍵を読む**ようにする（`rust/apps/bot/src/` の、その機能のモジュール）。管理画面と Bot は
   同じ鍵を別々のコードで読むので、**読み方（既定値・型）を両方で揃えること**。どちらかだけ直すと解釈がズレる。
5. **基準を足す**（手で）。`tests/fixtures/getters/expected.json`（読む関数の答え）・`apps_write/`（書く要求の答えと
   書いたあとの設定）・`apps_read/`（パネルを開いたときの本文。宣言を変えると変わる）。
6. [docs/ADMIN.ja.md](../docs/ADMIN.ja.md) の設定表は、手で直さない。宣言を push すると、CI の Format が
   `tools/generate_admin_docs.py` で作り直してブランチに積む。アイコンを増やした場合は `tools/build_icon_sprite.py`。

宣言に関数を足したのに Rust の表や基準が足りなければ、テストが落ちる
（`every_schema_function_has_a_rust_getter`・`every_schema_function_has_a_rust_setter`・
`every_field_of_the_schema_has_a_rule`・`the_fixture_covers_every_rust_getter`・`the_fixture_reaches_every_setter`）。
**Bot が読んでいるかは、テストでは確かめていない。**

セクションを増やすときは、パネルの `wire.layout` も見る。値は `stack`（縦に並べる）か `tabs`（ウィンドウ内タブ）を
直に書く。もとの Python は「セクションが 4 つ以上ならタブ」をそこで決めていたが、いまは宣言に書いた値がそのまま使われる。

## 5. 決めごと

- **明示保存**。変更された項目だけを `PUT /admin/api/apps/{id}` で送る。
  一覧への追加・削除だけは即時実行する（まとめ保存に混ぜると反映範囲が見えなくなるため）。
- **検証はサーバが最終判断**。クライアントの入力制限は補助でしかない。
  エラーはフィールド単位で返し、該当欄の直下に出す。
- **未設定は `null`**。保存されている設定には 0 / null / キー欠落が混在するので、
  `to_json_value`（`apps/schema.rs`）で `null` に正規化してからクライアントへ渡す。
- **選択肢が取れないときも操作できるようにする**。Discord API や TTS API が落ちている
  ときは ID / 名前の直接入力へフォールバックする。サーバ側は「一覧が取得できたときだけ
  その中の値か検証する」ので安全側に働く。
- **CSRF は `X-CSRFToken` ヘッダ**（`lib/api.js` がページの `<meta name="csrf-token">` から読んで付ける）。
  書き込み系 API はすべて検証する。
- CSP は `script-src 'self'` / `style-src 'self'`（と Cloudflare の解析のスクリプト）。**インライン style / script は
  使えない**。見た目は Tailwind CSS と daisyUI の class で付け（[docs/DESIGN_SYSTEM.ja.md](../docs/DESIGN_SYSTEM.ja.md)）、
  イベントは `addEventListener` に書く。CSP の値は管理画面（`src/app.rs` の
  `CONTENT_SECURITY_POLICY`）と、nginx が `/static/` に付けるもの（`docker/nginx/sycs.conf.template`）の 2 か所にある。
  **変えるときは両方直す。**
- **テンプレート（`templates/*.html`）は、要素の並びと文を変えない。** 変えてよいのは class 属性と、読み込む
  スタイルシートの `<link>` だけ（例外は `data-ui-extra` を付けた 1 行の要素。いまは `browser-check.js` の読み込み）。
  Rust のテストは、描いた HTML からその 3 つを除いて、Python のころの基準と比べている
  （`rust/apps/admin/tests/support/mod.rs` の `without_styling`）
- アイコンは同梱スプライト（`static/icons/sprite.svg`）を `<use>` で参照する。
  JS からは `lib/dom.js` の `icon()`、テンプレートからは `{{ icon('name') }}`。
- **動きは transform と opacity だけ**。class で書けるものは Tailwind の `transition-*`・`duration-*`・`animate-*`、
  終点の座標を測る必要があるものだけ `lib/motion.js` の `play()` に置く。`prefers-reduced-motion: reduce` では、
  class の側は `motion-reduce:` で止め、`play()` は待たずに解決する（**両方直さないと片方だけ動く**）。
- **色は状態を表す**。固定色のバッジやメーターを置かない（例: 監視のメーターは
  `rust/apps/admin/src/monitor/dashboard.rs` の `load_tone()` がしきい値と同じ物差しで色を決める）。
- **同じ列に並ぶ物は高さを1つに揃える**。役割の違いは高さではなく、色（`btn-primary`・`btn-error` などの
  役割の色）と字の大きさで出す。既定は daisyUI の `btn` の高さで、入力欄（`input`・`select`）も同じ高さになる。
  小さくするのは行の中に埋め込むとき（`btn-sm`。一覧の行の編集・削除など）だけ。

## 6. 確認のしかた

**手元では回さない。** テストは全部 GitHub Actions で回す（[docs/CI.ja.md](../docs/CI.ja.md)）。管理画面に関わるもの:

- Rust のテスト（`rust/apps/admin/tests/*_golden.rs` と、各モジュールの中のテスト）。答えは、もとの Python の
  管理画面に同じ要求を送って作った基準（`rust/apps/admin/tests/fixtures/`）と突き合わせる。Python を消したので、
  基準はいまあるもので固定（直すときは手で。docs/DESIGN.ja.md の 15.）。HTML の答えだけは、class 属性・
  スタイルシートの `<link>`・`data-ui-extra` の行を除いて比べ、`content-length` を見ない（画面を Tailwind CSS と
  daisyUI で作り直したため。`tests/support/mod.rs` の `without_styling`。比べ方そのもののテストは
  `tests/support_compare.rs`）
- 静的ファイルの決めごと（`tests/test_admin_static_assets.py`）: CSS は `css/app.css` の 1 本だけ・インラインの
  スタイルが無い・テンプレートの class が `app.css` にある・テーマの 2 つが揃っていて文字が読める明るさ・
  `browser-check.js` を全部のページが読む
- イメージの確かめ（本番の CPU のふりで起動し、本番の compose と同じ付け方で起こして、ログイン画面が返ること）
- 全部を一緒に起こす確かめ（nginx を通して管理画面と `/static/` に届くこと。`docker/stack-smoke.sh`）
- 画面のスクリーンショット（**CI では撮らない。手元の PC のブラウザで撮る**。`tools/ui/` が、ライトとダーク・
  スマホとパソコンの幅で撮り、main の画面と比べた絵も出せる。
  [docs/DESIGN_SYSTEM.ja.md](../docs/DESIGN_SYSTEM.ja.md) の 6.）

ウィンドウの動きなどの操作は、機械では確かめていない（もとは Python の playwright の道具
`tools/check_admin_ui.py` があった）。画面を変えたら、本番に上げたあとに人が確かめる
（[docs/UPGRADE.ja.md](../docs/UPGRADE.ja.md) の 3.）。

## 7. 実装の履歴で知っておくと良いこと

- ChatGPT 応答チャンネルが未設定 (`0`) のときは「無効」として扱う（Bot / WebUI 共通）。
- Discord OAuth の `prompt` は既定で指定なし。`DISCORD_OAUTH_PROMPT=none|consent` のときだけ明示（`src/auth.rs`）。
- セッションの `admin_guilds` は、Cookie に書く前に軽量化する（`src/session.rs` の `sanitize`）。
- TTS の `watch_channel_ids` は `int` のリストで保存する。JSON 経由で文字列になることがあるため、
  比較の前に `int()` へ寄せる（Bot は `rust/apps/bot/src/tts.rs`、管理画面は `setters.rs` の TTS の分）。
- TTS API へのリクエストは `format=wav`（サーバ側に ffmpeg を要求しないため。Bot も wav をそのまま鳴らす）。
- 「サーバーのデータ」（`guild_data`）は設定項目ではなく操作なので、Field では表せない。
  custom パネルにして、`DELETE /admin/api/guild-data` を叩く画面を JS で組む。確認は
  **サーバーIDを打たせる**。はい/いいえの窓を重ねない（読まずに押す確認を足しても強く
  ならない）。押せるかどうかの判定は補助で、突き合わせは API 側がやり直す（`src/apps/write.rs`。
  打った文字がサーバーの ID でなければ 400）。
- シェルは `<meta name="guild-id">` / `<meta name="guild-name">` にいま選んでいる
  サーバーを埋める。**表示のためだけの値**で、API はセッションの guild_id しか見ない。
- 旧UI（Bootstrap + サイドバー + iframe + autosave）は 2026-08 に全廃した。
  `admin.css` / `admin.js` / `base.html` などは存在しない。
- サーバ（もとは Python の FastAPI）は 2026-11 に Rust へ置き換えた。ブラウザ側（`static/`・`templates/`）は
  そのまま使い、答え（JSON の鍵の並び・HTML のバイト・エラーの文）は Python と同じにしてある。
- 見た目は 2026-12 に Tailwind CSS v4 と daisyUI 5 で作り直した。自前の CSS 8 本（tokens・base・components・
  desktop・motion・page・public・sql）を消し、`css/app.css` の 1 本にした。テンプレートは class と、読み込む
  スタイルシートの `<link>` だけを変え（と、`data-ui-extra` の印を付けた `browser-check.js` の 1 行を足し）、HTML の
  ほかのバイトは Python のころのまま。

## 8. 運用時に確認する環境変数

- `ADMIN_FLASK_SECRET_KEY`: セッション署名キー（全インスタンスで同一に。無ければ `data/.admin_session_secret` を作る）
- `DISCORD_CLIENT_ID` / `DISCORD_CLIENT_SECRET` / `DISCORD_REDIRECT_URI` / `DISCORD_BOT_TOKEN`
- `DEV_USER_ID`: 開発者パネルを使えるユーザー。未設定ならパネルごと 404
- `FLASK_SECURE_COOKIES`: Cookie の Secure 属性と HSTS（https で開くなら真）
- `TTS_BASE_URL`: 読み上げの合成の API（Style-Bert-VITS2。本番は tts-01 の `:5000`）の URL。設定パネルの声の選択肢を
  `/models/info` から取る（TTS 機能を使う場合）
- `TTS_VOICES`: 声の選択肢を絞る（Bot と同じ値にする。空なら全部）
- `USER_STATE_POSTGRES_DB` と `POSTGRES_*`: 設定・ユーザー状態監査・Bot への依頼の置き場
- `TRUSTED_PROXY_CIDRS`: nginx のコンテナの帯域が入っていること（入っていないと、全員を nginx の IP として数える）
- `SETTINGS_DIR`: ログ・監視データ・セッション鍵の保存先

ほかは `docker-compose.yml` の `sycs-voldemort-admin` と [docs/SETUP.ja.md](../docs/SETUP.ja.md) の 5.2。
