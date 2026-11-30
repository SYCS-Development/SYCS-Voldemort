# CI（GitHub Actions）のしくみ

このリポジトリは、テスト・ビルド・整形・基準の作り直し・変異テストを **全部 GitHub の上で回します**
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
  │  Format ────┐                                                 │
  │  Fixtures ──┴─▶ Autofix   差分があれば直しを積んで、CI を回し直す │
  │                                                               │
  │  Python     unittest・lint・型・依存の検査                       │
  │                                                               │
  │  Rust       lint ┐                                            │
  │             test ┼─▶ publish（main のときだけ GHCR に置く）      │
  │             images┘                                           │
  │                                                               │
  │  Mutation   プルリクエストが足したか変えた一覧だけ（分担して並べる）  │
  │                                                               │
  │  Merge gate 上が全部通ったか                                    │
  └───────────────────────────────────────────────────────────────┘
        │
        ▼
  Merge gate が通ったら、main に入れられる（自動マージにしてあれば、勝手に入る）
```

## 2. 検査の一覧

| 画面に出る名前 | ファイル | 何を見るか | 時間の目安 |
|---|---|---|---|
| `Format / check` | `format.yml` | rustfmt・black・`Cargo.lock`・`constraints.txt`（Python の間接の依存の版）・管理画面の文書を作り直して、差分が無いこと | 1 分強 |
| `Fixtures / regenerate and compare` | `fixtures.yml` | Rust のテストが読む基準を、本番と同じ Python で作り直して、差分が無いこと | 2 分 |
| `Autofix (…)` | `ci.yml` | 上の 2 つに差分があったとき、直しをブランチに積む（3. を参照） | 30 秒 |
| `Python / tests and checkers` | `tests.yml` | unittest・カバレッジ・ruff・black・mypy・依存の検査など（CONTRIBUTING の 8.） | 4 分 |
| `Python / image (build as production does)` | `tests.yml` | 本番の管理画面・Web の `Dockerfile` を本番と同じ形でビルドし、入った版が固定（`requirements.txt`・`constraints.txt`）どおりか | 1 分半 |
| `Rust / lint (fmt, clippy)` | `rust.yml` | `cargo fmt --check` と clippy（警告も落とす） | 2 分 |
| `Rust / test (as the production CPU, i/3)` | `rust.yml` | Rust のテスト全部を、本番の CPU（Sandy Bridge）のふりで。runner 3 台に分担 | 1 台 4〜5 分 |
| `Rust / image: bot` | `rust.yml` | Bot のイメージを作り、本番の CPU のふりで起動する | 5 分 |
| `Rust / image: cdn + nginx` | `rust.yml` | 配信と nginx のイメージを作り、つないで確かめる。nginx が自分で返す Web の答えは、Python から作った基準（`static_files`・`web_shell`）と突き合わせる | 2 分 |
| `Rust / image: admin` | `rust.yml` | 管理画面（Rust）のイメージを作り、本番の CPU のふりで起動し、本番の compose と同じ付け方（読み取り専用・`command` は Python のもののまま）で起こして、ログイン画面が返ることを確かめる | 2 分半 |
| `Rust / image: web` | `rust.yml` | Web（Rust）のイメージを作り、本番の CPU のふりで起動し、本番の compose と同じ付け方（読み取り専用・`command` は Python のもののまま）で起こして、`/health` と API が答え、VAPID の鍵を作れることを確かめる | 2 分 |
| `Rust / publish to GHCR (…)` | `rust.yml` | main への push のときだけ。Rust の検査が全部通ってから、イメージを GHCR に置く | 1 分 |
| `Mutation / rust (<一覧> i/n)`・`Mutation / python (<一覧> i/n)` | `mutate.yml` | 変異テスト（コードをわざと壊して、テストが落ちること）。一覧を分担に割る | Rust は 1 台 3〜4 分、Python は 1 台 6〜9 分 |
| `Merge gate` | `ci.yml` | 上が全部通ったか。**main に入れてよいかは、これ 1 つを見る** | 数秒 |

同時に始めるので、プルリクエストの待ち時間は、いちばん長い検査で決まります。

**実測（2026-11-30）**: 検査全体で 5 分 38 秒（いちばん長いのは Rust のテストの 1 台目と Bot のイメージ）。
以前は Rust の検査を順に回していて、17 分かかっていました。変異テストは、24 通りの一覧が 3 分半
（以前は順に回して 18 分ほど）。

Python の変異テストは遅くなります。1 通りごとに unittest を全部回す（1 回 80〜90 秒）ので、28 通りの一覧を
8 台に分けて、検査全体が 9 分半でした（いちばん長い分担が 552 秒。2026-11-30 の #69）。Python の一覧を足した
プルリクエストは、待ち時間がこれで決まります。一覧は 20 通り前後に収めること。

Rust のテストは、1 台の中で組を並べても速くなりません（重い組は、中のテストがもう 4 コアを使い切っています。
測って確かめました）。だから台数を増やして分担させています。割り方の重みは `tools/ci/rust_tests.py` の
`WEIGHTS` にあります。分担の時間が偏ってきたら、run の Summary の「slowest suites」を見て直します。

## 3. 自動でやること

**整形と基準の直しを積む（Autofix）。** `Format` か `Fixtures` が「差分がある」と落ちたら、CI が作った差分を
そのままブランチに 1 つの commit（`ci(autofix): …`、作者は `github-actions[bot]`）で積み、CI を回し直します。
古い run は止まります。人がやることは、**次に push する前に `git pull` すること**だけです。

- 積むのは、このリポジトリのブランチのときだけ（main・fork・Dependabot には積まない）
- 積んだ直後にまた差分が出たら（作り直しが回すたびに違う結果を出している）、積まずに落ちる
- `Fixtures` の差分は「Python の答えが変わった」という意味なので、積まれた commit の中身は必ず読むこと
  （Rust のテストは、その新しい基準と突き合わせて回り直す）
- 回し直した run は、プルリクエストの画面の検査の一覧には出ません（GitHub は、CI 自身が積んだ commit では
  プルリクエストの検査を動かさず、「承認待ち」の空の run を 1 つ作るだけ。CI は手で回す口から回し直していて、
  その run の検査はプルリクエストに数えられない）。代わりに、回し直した run の合否が `Merge gate` という
  **commit の印**（commit status）として付き、プルリクエストはそれを見ます。中身は `gh run list --branch <ブランチ>` の
  `workflow_dispatch` の run にあります

**Python の間接の依存の版を固定する。** `requirements.txt` に書いたものが連れてくるパッケージ（pydantic・anyio
など）の版は、`constraints.txt` にあります（`requirements.txt` の中の `-c constraints.txt` で、pip が守る）。
`Format` が、本番と同じイメージの中の pip に解かせて作り直し、差分があれば上の Autofix が積みます
（解くのは 15 秒ほど。何も入れない）。

- いまの固定はそのまま残り、足りない行だけが足されます。直接の依存を上げて、いまの固定と合わなくなったときは、
  合わない行だけが解き直されます（上げ方は `constraints.txt` の先頭）
- 積まれた差分は読むこと（版が上がると、Python の答え＝基準が変わることがある）
- Dependabot のプルリクエストには積めません（Dependabot が起こした run は、ブランチに書き込めない）。Dependabot が
  上げた版が固定と合わずに検査が落ちたら、`gh workflow run ci.yml --ref <そのブランチ>` で回し直します
  （人が起こした run なら積める）
- Dependabot は `constraints.txt` の行も見張ります（入れた直後の回のログで確かめた）。週次のプルリクエストには、
  間接の依存の上げも混ざります

**変異テストを回す。** プルリクエストが `tools/mutate/lists/` の一覧を足すか変えると、その一覧を自動で回します。
捕まらない変異（`SURVIVED`）が 1 つでもあれば落ちます。結果は run の Summary に表で出ます。

**古い run を止める。** 同じブランチに新しい push が来たら、前の run は止まります（main は止めません）。

**依存のビルドを使い回す。** Rust の依存（serenity など）のビルドは main で作ったものを取っておき、
プルリクエストとその変異テストでは取り出すだけにします。

**イメージを GHCR に置く。** main に入ると、Bot・配信・nginx・管理画面・Web（Rust）のイメージが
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
| キャッシュ（`actions/cache`） | Rust の依存のビルド（main で書き、ほかは読むだけ）。pip のキャッシュ |
| 成果物（artifacts） | 整形と基準の直し・main のイメージの受け渡し |
| `workflow_dispatch` | 手で回す口。Autofix が CI を回し直すのにも使う |
| Summary・注釈 | カバレッジ・変異の結果・遅いテスト・落ちたテストの名前 |
| サービスコンテナ | 本物の Postgres 16（テスト・基準・変異） |
| GHCR | 本番が取ってくるイメージ |
| ルールセット・自動マージ | `Merge gate` を必須にして、通ったら自動で入れる |
| Dependabot | pip と GitHub Actions の更新（`.github/dependabot.yml`） |
| シークレットスキャン・push 保護 | 有効（リポジトリの設定） |

使っていないもの:

- **マージキュー**: 個人のリポジトリでは使えない（組織のリポジトリの機能）
- **大きい runner**: 有料。公開リポジトリの標準の runner（4 コア）は時間に上限が無いので、台数を並べるほうを選んだ
- **paths での絞り込み**: Rust のテストは Python のソースも読むので、どのファイルがどの検査に効くかを一覧で持つと、
  書き漏らしたときに黙って素通りする。全部回しても数分なので、毎回全部回す
