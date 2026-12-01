# 画面の作り方（Tailwind CSS と daisyUI）

[← README.ja.md に戻る](../README.ja.md)

貴金属サイト（`webapp/`）と管理画面（`webapp_admin/`）、それに案内のページ（無い URL・配信のリンク切れ）は、
**Tailwind CSS v4 と、その部品のライブラリ daisyUI 5** で作ってあります。自前の CSS はありません。
見た目は Google（Material Design 3）に寄せたテーマです。このページは、画面を書くときの決まりです。

## 1. 大原則

1. **見た目は class だけで付ける。** 使えるのは、Tailwind のユーティリティ（`flex`・`gap-4`・`text-sm` …）と、
   daisyUI の部品の class（`btn`・`card`・`menu` …）。
2. **CSS を書かない。** `<style>`・`style="…"`・新しい `.css`・`@apply`・部品用の独自の class は使わない。
   管理画面は CSP（`style-src 'self'`）でインラインのスタイルを止めているので、書いても効かない。
   実行時にしか決まらない値（ウィンドウの位置・進み具合の幅）だけは、JS から `element.style.setProperty()` で入れてよい。
   対応していないブラウザへの案内（`browser-check.js`）だけは、CSS の class を使わず、JS から要素に直接スタイルを
   入れる（その CSS が効かないブラウザのための案内なので）。
3. **色は役割の名前で書く。** `bg-base-100`・`text-base-content`・`btn-primary` のように書けば、ライトでもダークでも
   成り立つ。`#0b57d0` のような生の色や、`red-500` のような Tailwind の既定の色は使わない（既定の色は消してある。
   書いても CSS に出ない）。
4. **UX を変えない。** ページの構成・要素の順番と役割・文言・操作のしかた・`id`・`name`・`aria-*`・`data-*`（JS が読むもの）は
   そのまま。変えるのは見た目だけ。
5. **ライトとダーク、スマホ（390px）とパソコン（1440px）の 4 通りで見る。** 確かめ方は 6.。

## 2. 道具

| もの | 場所 |
|---|---|
| テーマ（色・角丸）と Tailwind への設定 | `tools/tailwind/theme.css`（両方のサイトで共有） |
| class を拾う先の指定 | `webapp/tailwind.css`・`webapp_admin/tailwind.css` |
| できた CSS（リポジトリに入れる） | `webapp/static/styles.css`・`webapp_admin/static/css/app.css` |
| 作る道具 | `tools/tailwind/build.py`（Tailwind の standalone CLI と daisyUI。版は `tools/tailwind/pin.json`） |
| 画面を撮る道具 | `tools/ui/screens.py`・`tools/ui/compare.py` |

**class は、完全な形でソースに書く。** Tailwind は HTML と JS を文字として読んで class を拾うので、
`"btn-" + kind` のように組み立てた名前は拾えない。`kind === "error" ? "btn-error" : "btn-primary"` のように、
完全な名前を並べる。

できた CSS は、CI の Format が作り直して、ずれていれば Autofix がブランチに積む。

## 3. 色

| class に書く名前 | 役割 |
|---|---|
| `base-200` | ページの地 |
| `base-100` | 手前の面（カード・ウィンドウ・入力欄） |
| `base-300` | 区切りの線・押した面・控えめな地 |
| `base-content` | 文字。弱めるときは `text-base-content/70`（補足・案内・選んでいないタブ）。**読ませる字は 70% より薄くしない**（`/60`・`/50` は、白い下地との差が 4.5:1 に届かない。測った）。`/50` は、飾り（区切りの記号・印）にだけ |
| `primary`（＋`primary-content`） | 主な操作・選んでいる印・リンク |
| `secondary`（＋`secondary-content`） | 控えめな強調（選んでいる行・トーナルなボタン） |
| `neutral`（＋`neutral-content`） | 反転した面（ツールチップ・スナックバー） |
| `info`・`success`・`warning`・`error`（＋`-content`） | 意味を持つ色。値上がり・成功は `success`、値下がり・失敗は `error` |
| `gold`・`silver`・`platinum` | 貴金属を見分ける色（グラフの線・カードの印） |
| `white`・`black` | 幕（`bg-black/40`）など、配色に関係なく白黒であるべきもの |

薄い地は不透明度で作る（`bg-primary/10`・`bg-error/10`）。部品には `btn-soft`・`alert-soft`・`badge-soft` がある。

## 4. 部品の選び方

同じ役割には同じ部品を使う（画面ごとに別の見た目を作らない）。

| 役割 | 書き方 |
|---|---|
| いちばん強い操作 | `btn btn-primary` |
| ふつうの操作 | `btn`（地のあるボタン）か `btn btn-ghost`（地の無いボタン） |
| 取り消せない操作 | `btn btn-error`（確かめるダイアログの中）・`btn btn-error btn-soft`（その入口） |
| アイコンだけのボタン | `btn btn-ghost btn-circle`（小さくするなら `btn-sm`）。必ず `aria-label` |
| 並んだ切り替え | `join` の中に `btn join-item`。選んでいる側に `btn-active` |
| カード | `card bg-base-100 shadow-sm`（中身は `card-body`、見出しは `card-title`） |
| 線で囲むカード | `card card-border bg-base-100` |
| 入力欄 | `input w-full`（`<label class="input">` に入れると、前後に印や単位を置ける） |
| 選択 | `select w-full` |
| 複数行 | `textarea w-full rounded-box` |
| チェックボックス | `checkbox checkbox-primary rounded-md` |
| 切り替え（オン・オフ） | `toggle toggle-primary` |
| ラジオ | `radio radio-primary` |
| スライダー | `range range-primary` |
| 入力のまとまり | `fieldset`（見出しは `fieldset-legend`、補足は `label text-base-content/70`。`label` のままだと 60% で薄い） |
| タブ | `tabs tabs-border border-b border-base-300` の中に `tab`。選んでいる側に `tab-active`。選んでいないタブの字は 70% にする（daisyUI のままだと 50% で読みにくい。管理画面は `lib/tabs.js` の `TAB_IDLE`） |
| メニュー・一覧から選ぶ | `menu`。選んでいる行は `menu-active` |
| 開くメニュー | `<details class="dropdown">`（`<summary>` がボタン、中身が `dropdown-content`）。`popover` 属性は使わない（8.） |
| ダイアログ | `<dialog class="modal">` の中に `modal-box`、操作は `modal-action` |
| 確かめのダイアログ | 上と同じ。最初のフォーカスは実行のボタン（`autofocus`。`window.confirm()` で Enter が OK になるのと同じ操作にする）。「キャンセル」は `btn`、実行は `btn btn-error`。幕（`modal-backdrop`）の中の「閉じる」には `tabindex="-1"` |
| エラーのページ | **形は 1 つ**: 管理画面の 500 のページ（`webapp_admin/templates/error.html`）。中央のカードに、大きな番号（`text-6xl text-primary`）・見出し・文・ボタンを縦に並べる。ほかのエラーのページ（貴金属サイトの無い URL の案内 `docker/nginx/web-not-found.html`・配信の案内 `rust/apps/cdn/src/page.rs`・アプリに届かないときの 502〜504 の案内 `docker/nginx/gateway-error-*.html`）は、**その写し**にする（番号・文・ボタンの中身だけが違う）。エラーのページを足すときも、500 のページを写す。`tests/test_error_pages.py` が、class の並びが同じことを見る |
| 開閉する節 | `<details class="collapse collapse-arrow">`（`collapse-title`・`collapse-content`） |
| 表 | `table`（縞は `table-zebra`、詰めるなら `table-sm`）。横にあふれるなら `overflow-x-auto` で包む |
| 知らせ（その場に出す） | `alert` ＋ `alert-info`・`alert-success`・`alert-warning`・`alert-error`（薄くするなら `alert-soft`） |
| 知らせ（浮かせる） | `toast` の中に `alert` |
| 小さな印 | `badge`（`badge-primary`・`badge-soft badge-success` …） |
| 数の表示 | `stats` の中に `stat`（`stat-title`・`stat-value`・`stat-desc`） |
| 待ち | `loading loading-spinner motion-reduce:hidden`（線なら `progress`）。横に必ず文（「読み込み中…」）を置く |
| 中身がまだ無い | `skeleton` |
| 補足の吹き出し | `tooltip` ＋ `data-tip="…"` |
| 区切り | `divider` |
| キー | `kbd` |

部品の一覧と書き方は daisyUI の文書（https://daisyui.com/components/）。版は 5 系。

**余白と字**は Tailwind の段階から選ぶ（`p-4`・`gap-2`・`text-sm` …）。`p-[13px]` のような半端な値は、
ほかに合わせるものがあるとき（グラフの高さなど）だけ。

## 5. 状態と動き

- **見せる・隠す**は `hidden` 属性（`element.hidden = true`）。class で切り替えない。
- **選んでいる・開いている**は、daisyUI の状態の class（`tab-active`・`menu-active`・`btn-active`・`modal-open`）か、
  `aria-selected`・`aria-expanded`・`data-…` 属性と、それを読む Tailwind の書き方（`aria-selected:bg-primary/10`・
  `data-[open]:block`・`group-data-[busy]:opacity-50`）。
- **開閉・ダイアログ・メニュー**は、ブラウザの部品（`<details>`・`<dialog>`）を使う。フォーカスの扱いや
  Esc で閉じる動きを、自前で書き直さない。
- **動き**は `transition-*`・`duration-*`・`animate-*`。動きを抑える設定の人には `motion-reduce:` で止める。
  待ちの輪（`loading`）だけは止められない（SVG の中で回っていて、CSS の animation ではない）ので、
  `motion-reduce:hidden` で輪を出さず、横の文だけにする。画面を撮る道具は「動きを抑える」設定で撮るので、
  これを付け忘れると、その場面は撮るたびに違う絵になる。
- **dark:** は、色のほか（絵を替える・影を消す）にだけ使う。色は役割の名前で書けば足りる。

## 6. 確かめ方

画面は、**手元の PC のブラウザ**で実際に開いて撮る（サーバーは立てない。道具が要求にその場で答える）。
**CI では撮らない**（重すぎて時間切れになったので、2026-12-01 に外した。`docs/CI.ja.md` の 2.）。

```bash
python tools/tailwind/build.py                                   # CSS を作り直す
python tools/ui/screens.py --root . --out <置き場> --channel msedge --only <場面の名前の一部>
```

- その PC に入っているブラウザを `--channel`（`msedge`・`chrome`）で指す。要る部品は
  `tools/ui/requirements.txt`（リポジトリの外の仮想環境に入れる）
- 場面ごとに、幅 2 つ（1440・390）と配色 2 つ（ライト・ダーク）の 4 枚が撮れる。場面の一覧は `tools/ui/fixtures.py` の
  `scenes()`
- 全部の場面を撮ると 400 枚を超えて、10 分以上かかる。触った画面の場面だけを `--only` で撮る。全部を撮るときは
  `--shard 1/2` と `--shard 2/2` を同時に回す
- 直す前と比べるときは、main を別の置き場に取り出して（`git archive main | tar -x -C <置き場>`）、同じ道具で
  `--root <置き場>` を撮り、`python tools/ui/compare.py --base <前の絵> --head <後の絵> --out <違いの置き場>` で比べる
  （違う所を赤く塗った絵と、まとめ `summary.md` が出る）。絵の細部は OS とブラウザで変わるので、同じ PC で撮った
  絵どうしで比べる

見るところ: 文字が切れていない・重なっていない・横にはみ出していない（スマホ幅）・ダークで読める・
フォーカスの輪が見える・押せるものが押せる大きさ（スマホで 40px 以上）。

## 7. 管理画面だけの決まり

- **Rust が描くテンプレート（`webapp_admin/templates/*.html`）は、要素の並びと文を変えない。** 変えてよいのは
  class 属性と、読み込むスタイルシートの `<link>` だけ。Rust のテストが、テンプレートを描いた結果を
  「class とスタイルシートの指定を除いて」基準と比べている（`rust/apps/admin/tests/support/mod.rs` の
  `without_styling`）ので、要素を足したり順番を変えたりすると落ちる。
- ただ 1 つの例外: 見た目やブラウザの確かめのためだけに足す要素は、**1 行で完結させて `data-ui-extra` の印を付ける**
  （いまは、どのページの `<head>` にもある `<script src="{{ admin_asset_url('js/browser-check.js') }}" data-ui-extra></script>` と、
  デスクトップの `<meta name="sycs-user-id" content="{{ session.user.id }}" data-ui-extra>`〔壁紙を利用者ごとに覚える鍵〕）。
  Rust のテストは、この印を含む行を行ごと除いてから比べる。印の行に、ほかの要素や文を一緒に書かない。
- JS が組み立てる画面（`static/js/`）は、要素の作りを変えてよい（`id`・`aria-*` と動きは保つ）。
- デスクトップ（スタート・ウィンドウ・タスクバー）の操作は変えない。
- **ウィンドウの中の部品の大きさ**: パソコンでは小さい段（`btn-sm`・`input-sm`・`select-sm`・`textarea-sm`）で詰める。
  **画面の幅が md 未満（スマホ。ウィンドウが画面いっぱいになり、指で押す）では、中の段にして 40px を取る**:
  `btn btn-sm max-md:btn-md`・`input input-sm max-md:input-md`・`select select-sm max-md:select-md`。アイコンだけの
  丸いボタンは `max-md:size-10`、切り替えとチェックの行は `max-md:min-h-10 max-md:items-center`。境目は、窓の幅
  （`@max-…`）ではなく画面の幅（`max-md:`）で決める（`wm/window.js` がウィンドウを画面いっぱいにする境目と同じ）。
- **壁紙は利用者ごとに選べる**（利用者のメニューの「壁紙を変える」。`static/js/wm/wallpaper.js`）。用意した壁紙は、
  テーマの色だけで作った class の組み（ライトでもダークでも成り立つ）。自分の画像は、ブラウザの中で縮めて `data:` の
  URL にする（CSP の `img-src` が許している形）。覚える場所は、そのブラウザの `localStorage`
  （`voldemort.desktop.wallpaper.v1.<利用者の ID>`）で、サーバーには送らない（別の端末には引き継がれない）。

## 8. 対応するブラウザ

Tailwind CSS v4 と daisyUI 5 は、新しい CSS の機能（`color-mix()`・`@property`・`:has()`）を前提にしている。
**対応するのは、Chrome と Edge は 111 以降、Safari は 16.4 以降、Firefox は 128 以降。** それより古いブラウザには、
崩れた画面の代わりに「このブラウザでは使用できません」の案内だけを出す（どのページも `<head>` で読み込む
`browser-check.js`。貴金属サイトと管理画面に、同じ中身のファイルが 1 つずつある）。

画面を書くときは、**この下限のブラウザで動く書き方だけを使う**（下限を上げると、iOS 16 までしか上がらない端末が
丸ごと使えなくなる）。

| 使ってよい | 使わない（下限のブラウザに無い） |
|---|---|
| `<dialog>` と `showModal()`・`<details>`・`:has()`・コンテナークエリ（`@container`・`@md:`）・`dvh`・`color-mix()`・`aspect-ratio` | `popover` 属性・CSS の anchor（`anchor-name`・`position-anchor`）・`subgrid`・`light-dark()`・`field-sizing`・`:user-valid` |

無くても困らないもの（`<details name="…">` で 1 つだけ開く・`@starting-style` の出方・`text-wrap: balance`）は、
使ってよい（古いブラウザでは、効かないだけで使える）。
