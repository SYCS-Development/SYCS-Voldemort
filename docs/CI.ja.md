# CI（GitHub Actions）のしくみ

このリポジトリは、テスト・ビルド・整形・変異テストを **全部 GitHub の上で回します**
（手元の PC では回しません）。このページは、何がいつ回り、落ちたら何をするかの説明です。
設定そのものと「なぜそうしたか」は、各 workflow のコメントにあります。

GitHub の画面と `gh` の出力に出る名前（workflow・ジョブ・ステップ）は英語にしてあります
（日本語だと Windows の端末で文字化けするため）。

## 1. 全体の流れ

プルリクエストを開く・push する・main に入る、のどれでも、入口は `CI`（`.github/workflows/ci.yml`）1 つです。
下の検査を **同時に** 始めます。

```
push / pull request
        │
        ▼
  ┌───────────────────────────── CI ─────────────────────────────┐
  │                                                               │
  │  Format ──▶ Autofix   差分があれば直しを積んで、CI を回し直す     │
  │                                                               │
  │  Python (tools)  残った Python（CI の道具）の lint・unittest      │
  │                                                               │
  │  Rust       lint ┐                                            │
  │             test ┼─▶ publish（main のときだけ GHCR に置く）      │
  │             images┘                                           │
  │                                                               │
  │  Mutation   プルリクエストが足したか変えた一覧だけ（分担して並べる）  │
  │                                                               │
  │  K8s        deploy/k8s/ を組み立てて、k8s の形を確かめる          │
  │                                                               │
  │  Supply chain  Rust の依存（脆弱性の知らせ・ライセンス・置き場）    │
  │                                                               │
  │  Merge gate 上が全部通ったか                                    │
  └───────────────────────────────────────────────────────────────┘
        │
        ▼
  Merge gate が通ったら、main に入れられる（自動マージにしてあれば、勝手に入る）
```

これとは別に、`CodeQL`（`.github/workflows/codeql.yml`）が同じきっかけ（と毎週月曜）で回ります。コードの静的解析で、
見つけたものは Security の画面に出します。数分〜十数分かかり、見つけたものは人が見て決めるので、Merge gate には入れていません。

## 2. 検査の一覧

| 画面に出る名前 | ファイル | 何を見るか | 時間の目安 |
|---|---|---|---|
| `Format / check` | `format.yml` | rustfmt・black・`Cargo.lock`・管理画面の文書の設定の表（`docs/ADMIN.ja.md`）・画面の CSS（Tailwind。`webapp/static/styles.css`・`webapp_admin/static/css/app.css`）・nginx の答えの基準のうち Web の静的ファイルの中身で決まる値（`tools/web_goldens.py`。CSS のあとに）を作り直して、差分（新しくできたファイルも含む）が無いこと | 測っていない |
| `Autofix (…)` | `ci.yml` | 上に差分があったとき、直しをブランチに積む（3. を参照） | 30 秒 |
| `Python (tools) / tests and checkers` | `tests.yml` | 残った Python（CI の道具・イメージを作る途中の小道具・`tests/`）の ruff・black・全ファイルのコンパイル・シェルの構文・unittest | 測っていない |
| `Rust / lint (fmt, clippy)` | `rust.yml` | `cargo fmt --check` と clippy（警告も落とす） | 2 分 |
| `Rust / test (as the production CPU, i/3)` | `rust.yml` | Rust のテスト全部を、本番の CPU（Sandy Bridge）のふりで。runner 3 台に分担。テストの前に、同じ QEMU が AVX2 を本当に止めることを確かめる（対照実験） | 1 台 4〜5 分 |
| `Rust / image: bot` | `rust.yml` | Bot のイメージを作り、本番の CPU のふりで起動する | 5 分 |
| `Rust / image: cdn + nginx` | `rust.yml` | 配信と nginx のイメージを作り、つないで確かめる。nginx が自分で返す Web の答えは、Python から作って固定した基準（`static_files`・`web_shell`）と突き合わせる | 2 分 |
| `Rust / image: admin` | `rust.yml` | 管理画面（Rust）のイメージを作り、本番の CPU のふりで起動し、本番の compose と同じ付け方（読み取り専用・`command` は付けない）で起こして、ログイン画面が返ることを確かめる | 2 分半 |
| `Rust / image: web` | `rust.yml` | Web（Rust）のイメージを作り、本番の CPU のふりで起動し、本番の compose と同じ付け方（読み取り専用・`command` は付けない）で起こして、`/health` と API が答え、VAPID の鍵を作れることを確かめる | 2 分 |
| `Rust / publish to GHCR (…)` | `rust.yml` | main への push のときだけ。Rust の検査が全部通ってから、イメージを GHCR に置く | 1 分 |
| `K8s / k8s manifests` | `k8s.yml` | k8s（k3s）のマニフェスト（`deploy/k8s/`）の base と全部の overlay を、版を決めて sha256 を比べた kustomize で組み立て、kubeconform（`-strict`。k8s の版は docs/K8S.ja.md で入れる k3s と同じ）で形を確かめる。クラスターは立てない。compose との噛み合わせは `tests/test_k8s_manifests.py`（Python (tools) の unittest）が見る | 測っていない |
| `Supply chain / cargo deny` | `supply-chain.yml` | Rust の依存を、版を決めて sha256 を比べた cargo-deny で確かめる（設定は `rust/deny.toml`）: RustSec の知らせ（脆弱性・取り下げ。手入れされていない crate はワークスペースが直に使うものだけ落とす）・ライセンス（許した一覧）・取ってくる場所（crates.io だけ）。同じ crate の別の版は警告だけ。落ちたら、理由を書いてから直す（上げる・外す・理由つきで ignore／exceptions に足す） | 測っていない |
| `Mutation / rust (<一覧> i/n)`・`Mutation / python (<一覧> i/n)` | `mutate.yml` | 変異テスト（コードをわざと壊して、テストが落ちること）。一覧を分担に割る | Rust は 1 台 3〜4 分。Python は測っていない |
| `Merge gate` | `ci.yml` | 上が全部通ったか。**main に入れてよいかは、これ 1 つを見る** | 数秒 |
| `CodeQL / CodeQL (<言語>)` | `codeql.yml` | コードの静的解析（Rust・Python・画面の JS・GitHub Actions。問いは `security-extended`。設定は `.github/codeql/codeql-config.yml`）。**`ci.yml` の外で、Merge gate には入れていない**（数分〜十数分かかり、見つけたものは人が見て決める）。main への push・プルリクエスト・毎週月曜に回る。見つけたものは Security の Code scanning に出る | 測っていない |

同時に始めるので、プルリクエストの待ち時間は、いちばん長い検査で決まります。

**実測（2026-11-30）**: 検査全体で 5 分 38 秒（いちばん長いのは Rust のテストの 1 台目と Bot のイメージ）。
以前は Rust の検査を順に回していて、17 分かかっていました。変異テストは、24 通りの一覧が 3 分半
（以前は順に回して 18 分ほど）。どれも Python のアプリを消す前の数字です。

Python の変異テストは、1 通りごとに unittest を全部回します。Python のアプリのテストがあったころは 1 回 80〜90 秒で、
28 通りの一覧を 8 台に分けて、検査全体が 9 分半でした（2026-11-30 の #69）。アプリのテストを消したあと（残りは
標準ライブラリだけの小さなテスト）は、まだ測っていません。

Rust のテストは、1 台の中で組を並べても速くなりません（重い組は、中のテストがもう 4 コアを使い切っています。
測って確かめました）。だから台数を増やして分担させています。割り方の重みは `tools/ci/rust_tests.py` の
`WEIGHTS` にあります。分担の時間が偏ってきたら、run の Summary の「slowest suites」を見て直します。

**QEMU の対照実験。** Rust のテストは、QEMU の Sandy Bridge のふりで動かして、本番の CPU で使えない命令を捕まえて
います。古い QEMU は CPU の種類を真似ても命令までは止めないことがあるので、`Rust / test` は、テストの直前に同じ
コンテナ（`rust:…-slim-bookworm`）の同じ `qemu-user` で、AVX2 の命令を 1 つ使うプログラムが Haswell のふりでは
動き、Sandy Bridge のふりでは止まることを確かめ、止まらなければ落ちます。2026-11-30 までは、Python の依存の確かめ
（`python:3.13-slim` の `qemu-user`。版が違い、Rust のテストの対照になっていなかった）の一部でした。

**画面のスクリーンショットは、CI では撮りません。** 画面の見た目は、テストでは確かめられません（Rust のテストが
見ているのは、どんな HTML を返すかまで）。そこで 2026-12-01 に、ブラウザで全部の場面を開いて撮り、main の画面と
1 枚ずつ比べるジョブ（`UI`）を足しましたが、**重すぎて時間切れになったので、同じ日に外しました**（場面が 68、
絵が 400 枚を超え、2 つの木を 4 つ同時に撮っても 17 分。ほかの検査は全部で 7 分ほど）。CI に戻さないこと
（`tests/test_ui_tools.py` が、workflow がブラウザを動かしていないことを見ます）。

画面を変えたら、手元の PC のブラウザで撮って確かめます。道具（`tools/ui/`）と撮り方は
`docs/DESIGN_SYSTEM.ja.md` の 6. にあります。CI が見るのは、ブラウザ無しで確かめられる決めごとまでです
（テンプレートの class が CSS にあること・インラインのスタイルが無いこと・道具の偽物の答えが画面の読む形で
あること、など。`tests/test_admin_static_assets.py`・`tests/test_ui_tools.py`）。

## 3. 自動でやること

**整形の直しを積む（Autofix）。** `Format` が「差分がある」と落ちたら、CI が作った差分をそのままブランチに
1 つの commit（`ci(autofix): …`、作者は `github-actions[bot]`）で積み、CI を回し直します。
古い run は止まります。人がやることは、**次に push する前に `git pull` すること**だけです。

- 作り直すのは、整形（rustfmt・black）・`Cargo.lock`・管理画面の文書の設定の表・画面の CSS（Tailwind で、画面の
  HTML と JS に書いてある class から作る。`tools/tailwind/build.py`）・nginx の答えの基準のうち Web の静的ファイルの
  中身で決まる値（下の「基準は固定してある」の例外。`tools/web_goldens.py`）。基準は CSS を作り直した**あと**に作り直す
  （`styles.css` が変わると、`/static/styles.css` と、版を入れた `index.html`・`sw.js` の本文が変わるため）
- 作り直してできた**新しいファイル**（初めて作った CSS など）も積む（差分を取る前に「足す予定」にしてある）
- 積むのは、このリポジトリのブランチのときだけ（main・fork・Dependabot には積まない）
- 積んだ直後にまた差分が出たら（整形が回すたびに違う結果を出している）、積まずに落ちる
- 回し直した run は、プルリクエストの画面の検査の一覧には出ません（GitHub は、CI 自身が積んだ commit では
  プルリクエストの検査を動かさず、「承認待ち」の空の run を 1 つ作るだけ。CI は手で回す口から回し直していて、
  その run の検査はプルリクエストに数えられない）。代わりに、回し直した run の合否が `Merge gate` という
  **commit の印**（commit status）として付き、プルリクエストはそれを見ます。中身は `gh run list --branch <ブランチ>` の
  `workflow_dispatch` の run にあります

**基準は固定してある（作り直さない）。** Rust のテストは「本物の Python に答えさせた基準」
（`rust/**/tests/fixtures/**/expected.json` と、`cases.json`・`*.tsv`・`schema.json`・`definitions.json` など）と
突き合わせています。2026-11-30 に Python のアプリを消したので、基準はそのときリポジトリにあったもので固定しました。
それまでは CI の `Fixtures` が毎回 Python で作り直して、差分を Autofix が積んでいましたが、作り直す道具
（`tools/fixtures/regen.py` と、`rust/` の下の `generate*.py`）も Python のアプリと一緒に消しました。

- 基準を変えたいとき（たとえば Web の静的ファイルや管理画面のテンプレートを直して、答えが変わるとき）は、
  基準のファイルを手で直します。直した中身が正しいかを確かめる相手（Python）はもう無いので、何を変えたかを
  コミットに書くこと
- **例外: `webapp/static` の中身で決まる値。** nginx の答えの基準（`static_files`・`web_shell` の `expected.json`）の
  本文の sha256・長さ・`Content-Length`（と、版を入れた `index.html`・`sw.js` の本文の値）は、`tools/web_goldens.py` が
  今のファイルから作り直します（`Format` が回し、`Autofix` が積む。手元で `python tools/web_goldens.py` を回しても
  よい。標準ライブラリだけで、書き換えるのはこの 2 つの基準だけ）。どの答えがどのファイルの中身かは、答えの
  `"body_of"` の印に書いてあります（印は `--annotate` が、値とファイルの中身が合うことから付けたもの）。状態と
  ほかの見出しは固定のままです。ずれていると `tests/test_nginx_web.py` と `Rust / image: cdn + nginx` が落ちます
- `webapp/static` にファイルを足したり消したりしたときは、基準の例（`file:…`・`gzip:…`）を手で揃えます
  （`tests/test_nginx_web.py` が落ちます）。足すときは、同じ拡張子の `file:` の例を写して名前・`target`・印を変え、
  値は `tools/web_goldens.py` に入れさせます。消したファイルを指す印が残っていると、`tools/web_goldens.py` は
  作り直さずに例の名前を出して落ちます（例を残すか消すかは人が決める）
- 管理画面の HTML（テンプレートを描いた答え）は、画面を Tailwind CSS と daisyUI で作り直したので、基準を直さずに、
  比べ方のほうで違ってよいところを除いています。除くのは class 属性・スタイルシートの `<link>`・`data-ui-extra` の
  印を付けた行で、HTML の答えの `content-length` も比べません（`rust/apps/admin/tests/support/mod.rs` の
  `without_styling` と `compare_reply`）。ほかのバイトと、HTML でない答えは、これまでどおり全部を比べます。
  テンプレートを直すときの決まりは `docs/DESIGN_SYSTEM.ja.md` の 7.

**変異テストを回す。** プルリクエストが `tools/mutate/lists/` の一覧を足すか変えると、その一覧を自動で回します。
捕まらない変異（`SURVIVED`）が 1 つでもあれば落ちます。結果は run の Summary に表で出ます。

**古い run を止める。** 同じブランチに新しい push が来たら、前の run は止まります（main は止めません）。

**依存のビルドを使い回す。** Rust の依存（serenity など）のビルドは main で作ったものを取っておき、
プルリクエストとその変異テストでは取り出すだけにします。

**イメージを GHCR に置く。** main に入ると、Bot・配信・nginx・管理画面・Web（Rust）と、バックアップ・
稼働状況ページへ送る係のイメージが
`ghcr.io/<持ち主>/sycs-voldemort-*` に `:main` と `:sha-<コミット>` の名札で置かれます
（Rust の lint とテストが通ってから）。本番はこれを取ってくるだけです（`docs/UPGRADE.ja.md`）。

**Bot のイメージの層を使い回す。** Bot のイメージは大きく（圧縮して 361 MiB。うち 240 MiB が、文字の形と ffmpeg を
入れる apt の層）、ビルドのたびに層を作り直すと、**中身が同じでも層の印（digest）が変わります**。本番は印の違う層を
全部取り直すので、main に何か入るたびに、次の再デプロイで 334 MiB（土台の 27 MiB を除く全部）を取り直していました
（2026-11-30 に、GHCR に置いてある 4 つの版の層を並べて確かめた。同じ日、本番が 240 MiB の層を取る途中で GHCR の
返事が途切れ、再デプロイが止まった）。それで CI は、前に GHCR に置いた `:main` の層を使ってビルドします
（`rust.yml` の `image`。`docker build --cache-from`）。使い回した層は印がそのままなので、本番は取り直しません。

**測った結果（2026-11-30、#82 のあと）**: 同じコミット（63e3ed1）を、別の runner で 2 回、最初から作って置いた。
2 回目は、5 つの層の印が 1 回目と全部同じで、GHCR へ置いたのはイメージの設定 1 つだけ（`publish` のログで、層は
5 つとも `Layer already exists`）。Bot の実行ファイルの層も同じ印になった（同じソースからは同じ実行ファイルができ、
中身が同じなら層を使い回す）。つまり、本番が再デプロイで取る Bot のイメージは、Bot のコードが変わっていなければ
0、変わっていれば実行ファイルの層の 15 MiB ほど（これまでは毎回 334 MiB）。

- apt の層を作り直すのは、週に 1 回（ISO の週が変わって最初のビルド。`APT_REFRESH`）と、土台の
  `debian:bookworm-slim` が新しくなったとき（apt の更新を取り込むため）。その次の再デプロイは、240 MiB を取り直します
- yt-dlp と deno は、ビルドのたびに最新の中身を確かめ、変わっていれば、その層から後ろを作り直します
- GHCR を読めないとき（GHCR の不調など）は、警告を出して、使い回さずに作ります（ビルドは落ちません。その版は
  層が全部別物になります）
- どの層が使い回されたかは、main の run の `publish` の Summary に出ます（イメージごとに、`already in the registry`
  が本番の取り直さない数、`pushed` が取り直す数）
- ほかのイメージ（配信・nginx・管理画面・Web）は、ビルドのたびに変わる層が 10 MiB 以下なので、使い回していません

## 4. 落ちたときに見るところ

```bash
gh pr checks <番号>                  # どの検査が落ちたか
gh run view <run の ID>              # 落ちたテストの名前（注釈）が出る
gh run view <run の ID> --log-failed # 落ちたステップのログ
```

- Rust のテストは、落ちた組の出力だけを最後にまとめて出します。落ちたテストの名前は注釈にも出ます
- 「並べたときだけ落ちた」という警告は、4 つ並べた負荷のときだけ落ちて、1 つだけで回し直すと通った組です。
  通しますが、時間に頼ったテストの印なので、続くようならテストを直します
- `Supply chain / cargo deny` が落ちたら、ログの `error[...]` の行に crate と理由が出ます。脆弱性（`vulnerability`）と
  取り下げ（`yanked`）は、その crate を上げます（`cargo update -p <crate>` で直る版があれば、それで。Dependabot の PR が
  来ていればそれを入れる）。ライセンス（`rejected`）は、`rust/deny.toml` の `allow` に足してよいかを本人に確かめてから足します。
  どれも、理由を書かずに `ignore`・`exceptions` に足して黙らせません。上流が上がるまで直せないものだけ、`ignore` に
  理由（本番で通る道か・何を待っているか）・期限（`expiry`）・今それを直に使っている crate（`allow`）を付けて書きます
  （2026-12-21 に入れたときは、serenity・songbird・p256 待ちの 13 件と、手入れが止まった chrono。期限は 2027-03-31）。
  `advisory-ignore-expired` で落ちたら期限が来た印です。上流が上がっていれば上げて消し、まだなら理由を見直して延ばします
- 変異テストで `baseline FAILED` と出たら、変異ではなく元のテストが落ちています（そのときだけテストの出力が出ます）

## 5. 手で回す

```bash
gh workflow run ci.yml --ref <ブランチ>          # CI を回し直す（push が検査を起動しなかったとき）
gh workflow run mutate.yml --ref <ブランチ> \
   -f list=tools/mutate/lists/<名前>.py          # 変異の一覧を 1 つ回す（どの一覧でも）
```

## 6. main の守り方

- main には **ルールセット**（Settings → Rules）が掛かっていて、`Merge gate` が通っていないプルリクエストは
  入れられません。強制 push と削除もできません。持ち主（管理者）は、急ぐときに限り迂回できます
- **自動マージ**が使えます。プルリクエストを開いたら `gh pr merge <番号> --auto --merge --delete-branch` と
  しておけば、`Merge gate` が通ったときに GitHub が入れます（落ちたら入りません）

## 7. 使っている GitHub の機能と、使っていないもの

| 機能 | 使い方 |
|---|---|
| 呼び出せる workflow（`workflow_call`） | 入口を `ci.yml` 1 つにして、種類ごとのファイルを呼ぶ |
| ジョブの並列・matrix | Rust の lint・test・image を同時に。変異テストは一覧を分担に割って並べる |
| `concurrency` | 同じブランチの古い run を止める |
| キャッシュ（`actions/cache`） | Rust の依存のビルド（main で書き、ほかは読むだけ）。pip のキャッシュ（ruff・black） |
| 成果物（artifacts） | 整形の直し・main のイメージの受け渡し |
| `workflow_dispatch` | 手で回す口。Autofix が CI を回し直すのにも使う |
| Summary・注釈 | 変異の結果・遅いテスト・落ちたテストの名前 |
| サービスコンテナ | 本物の Postgres 16（テスト・変異） |
| GHCR | 本番が取ってくるイメージ |
| ルールセット・自動マージ | `Merge gate` を必須にして、通ったら自動で入れる |
| Dependabot | Rust（`rust/` のワークスペース。脆弱性の更新とパッチの版はまとめて 1 つ、マイナー・メジャーは 1 つずつ）・pip（`tools/requirements.txt`・`docker/assets-requirements.txt`）・GitHub Actions の更新（`.github/dependabot.yml`） |
| シークレットスキャン・push 保護 | 有効（リポジトリの設定。2026-12-21 に入れ直したときは切れていた） |
| Dependabot alerts・security updates | 有効（リポジトリの設定。2026-12-21 から）。脆弱性の知らせと、それに合わせた更新の PR |
| Code scanning（CodeQL） | `codeql.yml`（上の表）。見つけたものは Security の画面 |

使っていないもの:

- **マージキュー**: 個人のリポジトリでは使えない（組織のリポジトリの機能）
- **大きい runner**: 有料。公開リポジトリの標準の runner（4 コア）は時間に上限が無いので、台数を並べるほうを選んだ
- **paths での絞り込み**: テストは、ほかの検査の受け持ちのファイルも読む（Rust のテストは管理画面のテンプレート、
  Python のテストは compose・workflow・Dockerfile）ので、どのファイルがどの検査に効くかを一覧で持つと、
  書き漏らしたときに黙って素通りする。全部回しても数分なので、毎回全部回す

## 8. Python のアプリを消したときに外した検査（2026-11-30）

Python のアプリ（Bot・管理画面・Web・配信）と、その依存・テスト・基準を作る道具を消したので、次の検査を外しました。

| 外した検査 | 見ていたもの | いま見ているもの |
|---|---|---|
| `Fixtures / regenerate and compare` | 基準が、リポジトリの Python から作ったものと同じか | 無い（基準は固定。3. を参照） |
| `Python / image (build as production does)` | Python のイメージがビルドでき、入った版が固定どおりか | 無い（Python のイメージは消した） |
| mypy | Python のアプリの型 | 無い（残った Python は道具だけ。ruff・black・unittest が見る） |
| `tools/check_requirements.py`・`lock_requirements.py`・pip-audit | Python の依存の固定・解決・脆弱性 | 無い（残った依存は ruff・black と rcssmin・rjsmin だけ。Dependabot が上げどきを知らせる） |
| `tools/check_cpu_baseline.py` | Python の依存が本番の CPU で動くか（と、QEMU の対照実験） | 対照実験だけを `Rust / test` の 1 段に移した（Rust のテストと同じ QEMU で確かめる） |
| `tools/check_admin_schema.py` | 管理画面の設定の宣言（Python）と、値を読み書きする関数の噛み合わせ | Rust のテスト（宣言の関数に、Rust の読む関数・書く関数・検証の規則が全部あること） |
| `generate_admin_docs.py --check` | `docs/ADMIN.ja.md` の設定の表が、宣言と同じか | **戻した。** 道具を、宣言の JSON（`rust/apps/admin/tests/fixtures/schema/schema.json`）を読む形に書き直した。`Format` が作り直し、`tests/test_docs_match_declarations.py` がずれを落とす |
| `tests/test_commands.py` の文書の検査 | `docs/COMMANDS.ja.md` が、登録するコマンドと同じか | **戻した。** 定義の JSON（`rust/apps/bot/src/commands/definitions.json`）と突き合わせる（`tests/test_docs_match_declarations.py`。Discord が受け付ける形かも見る） |
| `tools/check_docstrings.py`・カバレッジの下限 | Python のアプリの docstring の数とテストの実行率 | 無い |
| `Format` の constraints.txt の作り直し | 間接の依存の固定 | 無い |
