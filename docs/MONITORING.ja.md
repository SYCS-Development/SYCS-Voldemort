# 監視（Netdata）

[← README.ja.md に戻る](../README.ja.md)

ホストの Netdata が管理画面の `/metrics` を読みます。CPU・メモリ・ディスク・
ネットワークは Netdata が自分で測るので、こちらからは**アプリしか知らないこと**
だけを出します。

---

## 1. なぜ 1 つのエンドポイントに集めているか

アプリは 4 つのプロセス（Bot・管理画面・Web・配信。どれも Rust）で動きます。素直に作ると各
プロセスが自分の `/metrics` を出すことになりますが、それだと困ります。

- bot は HTTP サーバーを持っていません
- **同じポートを複数のプロセスで受けると、スクレイプが 1 個にしか当たりません。** どれに当たるかは毎回
  変わるため、カウンタなのに値が上下するという、いちばん読みにくい壊れ方をします（もとの Python の web は
  2 ワーカーで、実際にこうなりました。Rust の Web は 1 プロセスですが、集め方はそのままにしてあります）

そのため全プロセスが Valkey へ書き（`rust/crates/sycs-core/src/metrics.rs`）、管理画面の `/metrics` が読んで
出します（`rust/apps/admin/src/monitor/`）。スクレイプ先は 1 つで、プロセスの数にも依存しません。

```
bot ──┐
web ──┤
cdn ──┼──> Valkey ──> 管理画面 /metrics ──> Netdata（ホスト）
admin ┘
```

管理画面は 1 プロセスで動きます（`ADMIN_WORKERS` は読みません）。`sycs_admin_request_tps` は、その
1 プロセスが数えた値です（Valkey を通さない）。

---

## 2. 設定（ホスト側で 1 回）

```bash
# 既に /etc/netdata/go.d/prometheus.conf がある場合は、jobs: の中身だけを足す。
# 丸ごと置き換えると他の収集対象の設定が消える。
sudo cp docker/netdata-go.d-prometheus.conf /etc/netdata/go.d/prometheus.conf
sudo systemctl restart netdata
```

読めているかを確かめます。

```bash
sudo -u netdata /usr/libexec/netdata/plugins.d/go.d.plugin -d -m prometheus
```

`sycs_up` が出れば成功です。`403` が返る場合は 5. を見てください。

---

## 3. 何が出るか

| メトリクス | 種別 | 意味 |
|---|---|---|
| `sycs_up{app}` | gauge | **1 なら報告が届いている、0 なら止まっている**（その app の台のうち 1 台でも届いていれば 1） |
| `sycs_heartbeat_age_seconds{app}` | gauge | いちばん新しい台の、最後の報告からの経過秒数 |
| `sycs_instance_up{app,instance}` | gauge | 台ごとの 1/0（下の「台ごとの心拍」）。**アラームは張らない** |
| `sycs_shared_cache_available` | gauge | Valkey へ書き読みできているか |
| `sycs_backup_status` | gauge | **1 なら最後のバックアップが成功、0 ならそれ以外**（失敗・1 度も動いていない・状態が読めない・最後の成功が `BACKUP_ALERT_STALE_HOURS` より古い）。バックアップを見る構成でだけ出る（下の「バックアップの状態の読み先」） |
| `sycs_backup_age_seconds` | gauge | 最後のバックアップが**成功した**ときだけ出る、その時刻からの経過秒数 |
| `sycs_exceptions_total{app,type}` | counter | 未捕捉例外の型ごとの累積 |
| `sycs_http_responses_total{app,code}` | counter | 応答コードごとの累積 |
| `sycs_requests_total{app}` | counter | リクエストの累積 |
| `sycs_admin_request_tps` | gauge | 管理画面の秒間リクエスト数 |
| `sycs_bot_guilds` | gauge | 参加サーバー数 |
| `sycs_bot_members_visible` | gauge | 見えている人数 |
| `sycs_bot_voice_clients` | gauge | 声の接続数 |
| `sycs_bot_gateway_latency_seconds` | gauge | Discord ゲートウェイまでの往復（秒） |
| `sycs_groq_requests_total{app,bucket,model,result}` | counter | Bot が Groq を呼んだ回数。`bucket` は用途（`moderation`・`chat`）、`result` は `ok`・`limited`（429）・`error`・`held`（上限に当たって止めているので送らなかった） |
| `sycs_bot_groq_remaining_moderation`・`…_moderation_fallback`・`…_chat` | gauge | そのモデルの 1 日の回数の残り（最後の応答で聞いた数に、そのあと戻った分を足したもの）。起動してから 1 回も答えをもらっていないモデルは出ない |
| `sycs_workers_ai_requests_total{app,model,result}` | counter | Bot と Web が Workers AI を呼んだ回数（用途は `model` で見分ける）。`result` は Groq と同じ（`held` は 1 日の無料枠を使い切って送らなかった） |
| `sycs_workers_ai_input_tokens_total{app,model}` | counter | Workers AI に読ませたトークンの累積。無料枠（1 日 10,000 Neurons）は、Clef 2 なら約 46 万トークン |
| `sycs_workers_ai_output_tokens_total{app,model}` | counter | Workers AI に書かせたトークンの累積（考えたぶんも入る。Clef 2 は書かないので出ない） |
| `sycs_web_cache_items_*` | gauge | Web のプロセスの中の一次キャッシュ件数（`history`・`latest`・`calculate`・`forecast`） |

`app` に入る値は `bot`、`admin`、`cdn`（配信）、`web` です（前の版の Web は `web-<PID>`〔いつも `web-1`〕でした。
いまは `web` の 1 系列で、Web のゲージ〔`sycs_web_cache_items_*`〕の `app` も `web` です）。

### 台ごとの心拍（`sycs_instance_up`）

各プロセスは Valkey の `sycs:metrics:hb:<app>:<台>` に心拍を書きます。台（`instance`）は `METRICS_INSTANCE`、
無ければ `HOSTNAME`（compose ではコンテナの ID、k8s では Pod 名）、それも無ければ前の版の名前（`bot`・`admin`・
`cdn`・`web-<PID>`）です。**compose では `METRICS_INSTANCE` を渡しません**（`HOSTNAME` で足ります）。k8s では
`HOSTNAME` に Pod 名が入る前提です（どの Pod も PID が 1 なので、台を入れないと Web が全部 `web-1` に重なります）。

- `sycs_up{app}` は、その app の台のうち**いちばん新しい心拍**で決まります（1 台でも生きていれば 1）。名前と
  形（`sycs_up{app="bot"} 1`）は前と同じで、`docker/statuspage-report.sh` と Netdata のアラームはそのまま読めます
- Bot は、Discord のゲートウェイにつないだ担当の 1 台だけが心拍を書きます（待っている Bot は書きません）。
  `sycs_up{app="bot"}` は「ゲートウェイにつながった Bot がいる」の意味のままです
- コンテナを作り直す・Pod が入れ替わると、前の台は `sycs_instance_up` が 0 のまま残り、管理画面の監視の担当が
  `METRICS_FORGET_AFTER_SECONDS`（既定 3600 秒）を過ぎたところで鍵を消します（巡回のたび。`admin.log` に
  `古い台の心拍を … 件消しました`）。**その app のいちばん新しい台は、どれだけ古くても消しません**（消すと
  `sycs_up` の行ごと無くなり、止まっているのが 0 で見えなくなるため。下の「0 で表している理由」）。
  そのため、`sycs_instance_up` にはアラームを張らないでください（入れ替えのたびに 1 時間 0 が出ます）
- 前の版の鍵（台の無い `hb:bot`・`hb:admin`・`hb:cdn`・`hb:web-1` など）も同じ app として読むので、上げた直後に
  `sycs_up` は 0 に落ちません。前の版の鍵は 1 時間で消えます（手で消さなくてよい）

確かめるには:

```bash
docker exec sycs-voldemort-valkey valkey-cli --scan --pattern 'sycs:metrics:hb:*'
curl -s http://127.0.0.1:5001/metrics | grep -E '^sycs_(instance_)?up'
```

### バックアップの状態の読み先

バックアップ（`docker/postgres-backup.sh`）は、1 回ごとの結果を 2 か所に書きます: `status.json`（いままでどおり）と、
受け渡しの DB（`sycs_runtime`）の表 `backup_run` の 1 行（`status` 列に `status.json` と同じ文字。DB に届かなくても
バックアップは失敗扱いにしません）。管理画面の `/metrics` は:

| 表 `backup_run` | 「設定済み」（`sycs_backup_status` を出すか） | `sycs_backup_status` が 1 のとき |
|---|---|---|
| 行がある | **いつも出す**（行がある＝バックアップが動いている構成） | 最後の行が成功で、その時刻から `BACKUP_ALERT_STALE_HOURS`（既定 26 時間）以内 |
| 行が無い・読めない（3 秒で諦める） | いままでどおり、`BACKUP_STATUS_FILE` の**置き場のディレクトリがあるとき**だけ | 最後が成功（古さは見ない。もとの Python と同じ） |

表を読むので、バックアップの置き場（`postgres_backups`）をマウントしていない台の管理画面でも、同じ答えになります。
日に 1 回取るので、26 時間は「1 回抜けた」で 0 になる長さです（`BACKUP_STALE_HOURS`〔既定 20〕は「起動のときに
取るか」の判断で、24 時間より短いので使いません）。いままでは、最後が成功のままバックアップのコンテナが止まると
1 のままでした。表へ移る前の最後の結果は、管理画面が最初の巡回で `status.json` から 1 回だけ取り込みます。

### 管理画面の監視の控え（心拍・インシデント）

管理画面の死活（心拍）とインシデント（5xx・拾えなかった例外・止まっていた長さ・CPU などのしきい値の警告。
デスクトップの「システムモニター」の一覧と、月初からの SLA の元）は、受け渡しの DB（`sycs_runtime`）の表に置きます
（[DESIGN.ja.md](DESIGN.ja.md) の 6.6）。

- 5xx と例外は、要求を受けた台が書きます（背景で。表に書けなければ警告だけで、要求は止めません）
- 心拍・止まっていた長さ・しきい値の警告は、**巡回の担当の 1 台だけ**が書きます。担当は `sycs_runtime` の advisory
  lock（鍵 721045601）を取った台で、担当が止まると、ほかの台が巡回の間隔（`ADMIN_MONITOR_INTERVAL_SECONDS`、
  既定 30 秒）のうちに引き継ぎます。**`sycs_runtime` に届かない間は、どの台も巡回しません**（`admin.log` に
  `監視の巡回の担当のロックを取りに行けなかった`）
- インシデントは最後の 2000 行だけを持ちます（ファイルのころと同じ上限）
- 表に行が無い・3 秒で読めないときは、いままでのファイル（`data/admin_monitor/`）を読みます。ファイルにも
  書き続けます（古い版へ戻したときの読み先）

いまの中身を見るには:

```bash
docker exec sycs-voldemort-postgres psql -U metal_user -d sycs_runtime \
  -c 'SELECT body FROM monitor_heartbeat' \
  -c 'SELECT seq, left(line, 120) FROM admin_incident ORDER BY seq DESC LIMIT 10' \
  -c 'SELECT seq, result, finished_at_epoch, recorded_at FROM backup_run ORDER BY seq DESC LIMIT 5'
```

### 生存を「消える」ではなく 0 で表している理由

死んだプロセスの `sycs_up` は 0 になります。系列が消える形にすると、Netdata 側で
「無くなったこと」を条件に書く必要があり、値を見るより難しくなります。そのため
心拍の時刻には期限を付けず、読むときに現在時刻との差から 0/1 を決めています。

`sycs_up` が 0 になるのは、心拍が `METRICS_STALE_AFTER_SECONDS`（既定 90 秒）
より古くなったときです。報告間隔は既定 30 秒なので、3 回続けて報告できなければ
落ちたと判断されます。

---

## 4. 立てておきたいアラーム

Netdata 側（`/etc/netdata/health.d/` か Netdata Cloud）で設定します。最低この 3 つを
勧めます。

| 条件 | なぜ |
|---|---|
| `sycs_up == 0` が 2 分続く | プロセスが死んでいる。**これが無いと、落ちたことに誰も気づかない** |
| `sycs_backup_status == 0` が 48 時間続く | バックアップが取れていない。**`sycs_backup_age_seconds` ではなくこちらで鳴らすこと**（下記） |
| `sycs_exceptions_total` の増加 | 例外が出ている。今までログファイルに埋もれていて誰も見ていなかった |

**バックアップは `sycs_backup_status` で見ます。** `sycs_backup_age_seconds` は
成功した回があるときしか出ないので、1 度も成功していない間は「値が大きい」では
なく**系列が存在しない**状態になり、閾値の条件が成立しません。2026-09-04 に
バックアップのコンテナが exit 0 で 18 回再起動し続けたのを誰も検知できなかった
のがこれです。`sycs_backup_status` は 0 か 1 が必ず出るので、欠測そのものを
捕まえられます。

`sycs_shared_cache_available == 0` も見る価値があります。0 の間は Web のキャッシュと
レート制限がプロセスの中だけで動きますが、**アプリは動き続けます**
（[docs/SETUP.ja.md](SETUP.ja.md) の Valkey の項）。急ぎではありません。

---

## 5. 読めないとき

### 403 が返る

`/metrics` には認証がありません。代わりに接続元 IP で絞っています
（Netdata はログインできないため）。

**見ているのは、信頼するプロキシ（`TRUSTED_PROXY_CIDRS`）で直したあとの接続元です。**
管理画面の前には nginx が立っているので、TCP の相手はいつも nginx のコンテナです
（それで判定すると、外から来た人まで通ってしまいます）。nginx は `X-Forwarded-For` に
自分の前の相手を足すので、管理画面はそれを右から読み、信頼するプロキシでない最初の
相手を接続元とします。

| 来た道 | 直したあとの接続元 | 答え |
|---|---|---|
| ホストの Netdata（ホストの 5001 → nginx → 管理画面） | Docker のブリッジのゲートウェイ | 200 |
| 外の人（Cloudflare のトンネル → nginx → 管理画面） | その人の IP | 403 |

外の人が `X-Forwarded-For` に内側の IP を書いて来ても、その右に本当の IP が足される
ので通れません。CI（`docker/stack-smoke.sh`）が、本番と同じ compose で全部を起こして、
この 2 つ（中からは 200・外の IP を名乗る要求は 403）を毎回確かめています。

**`TRUSTED_PROXY_CIDRS` と `METRICS_ALLOWED_CIDRS` を、外の帯域まで広げないこと。**
広げると、アプリの内部の数が外から読めるようになります。

許可範囲は `METRICS_ALLOWED_CIDRS`（既定 `127.0.0.1/32,::1/128,172.16.0.0/12`）。
Netdata はホスト上で動き、公開ポート経由で来るので、直したあとの接続元は
Docker のブリッジのゲートウェイになります。既定がそれを含んでいるのはこのためです。

実際の接続元を確かめます（nginx のログの先頭が nginx から見た相手、`xff=` が受けた
`X-Forwarded-For`）。

```bash
docker logs sycs-voldemort-nginx | grep metrics
```

### 本文が `sycs_shared_cache_available 0` だけになる

Valkey へ繋がっていません。それ以外のメトリクスは Valkey 経由なので出なくなります。
**この 1 行が出ること自体に意味があります** ——「Valkey が落ちてメトリクスが空に
なった」のか「本当に静かだった」のかを区別するための行です。

```bash
docker compose ps valkey
docker compose logs sycs-voldemort-web | grep 共有キャッシュ
```

ログの「共有キャッシュ」は3種類あります。止まっていた長さは、3つ目の行で分かります。

| 行 | 意味 |
| --- | --- |
| `共有キャッシュを 30 秒間使いません（…）` | 外れた。最初の1回だけ出る |
| `共有キャッシュにまだ繋がりません（落ちてから N 秒。…）` | 30秒ごとに試し直して、まだ繋がらない |
| `共有キャッシュが戻りました（N 秒ぶり）。` | 戻った。N は最初に外れてからの秒数 |

1つ目だけが出て3つ目が出ていないなら、まだ戻っていないか、戻ってから一度も
使われていません（リクエストが来ていない）。

### `sycs_up{app="bot"}` だけ出ない

bot の報告ループ（`rust/apps/bot/src/handler.rs` の `report_metrics_forever`）が回っていません。
Discord につながった最初の `ready` で始まるので、Discord へ接続できていない場合も出ません（Bot は、
設定を Postgres から読めるまで Discord につなぎません。Postgres に届いていない場合も同じです）。

```bash
docker compose logs sycs-voldemort | tail -30
```

---

## 6. 設定

| 変数 | 既定 | 意味 |
|---|---|---|
| `METRICS_ALLOWED_CIDRS` | `127.0.0.1/32,::1/128,172.16.0.0/12` | `/metrics` を読める接続元 |
| `METRICS_REPORT_INTERVAL_SECONDS` | `30` | 各プロセスが報告する間隔 |
| `METRICS_STALE_AFTER_SECONDS` | `90` | これより古い心拍は `sycs_up=0`。報告間隔の 3 倍が目安 |
| `METRICS_FORGET_AFTER_SECONDS` | `3600` | （管理画面）これより古い台の心拍の鍵を消す（app のいちばん新しい台は残す）。下限 60 |
| `METRICS_INSTANCE` | （無し） | （各アプリ）心拍の台の名前。無ければ `HOSTNAME`。compose・k8s では設定しない |
| （ゲージの寿命） | `120` 秒 | 過ぎると系列が消える。変える環境変数は無い（`rust/crates/sycs-core/src/metrics.rs` の `GAUGE_TTL_SECONDS`。もとの Python の `METRICS_GAUGE_TTL_SECONDS` は読まない） |
| `METRICS_PATH` | `/metrics` | 公開パス |
| `BACKUP_STATUS_FILE` | `/backups/status.json` | 表 `backup_run` に行が無いあいだの、`sycs_backup_status` と `sycs_backup_age_seconds` の元。**表に行が無く、置き場のディレクトリも無いときは、どちらも出さない**（バックアップを見ない構成で鳴らしようのないアラートを作らないため）。最初の取り込みでも読む |
| `BACKUP_ALERT_STALE_HOURS` | `26` | 表 `backup_run` の最後の成功がこれより古ければ `sycs_backup_status=0`（3. の「バックアップの状態の読み先」）。下限 1 |
| `RUNTIME_POSTGRES_DB` | `sycs_runtime` | 監視の控えの表と、巡回の担当のロックを置く DB（ユーザー名などは `POSTGRES_*`） |

---

## 7. 公開の稼働状況ページ（Statuspage）へ送る

ここまでの Netdata は**運用する人が見るもの**です。こちらは**使う人が見るもの**で、`statuspage-report`
（`docker/statuspage-report.sh`）が 1 分おきに実際に確かめて、公開のページ（Atlassian Statuspage）へ送ります。

置いただけのページは、手で書いた状態（Operational）を出し続けます。Bot が落ちても緑のままで、稼働率も 100% の
まま積み上がります。**見に来た人に嘘を見せるページになる**ので、機械に書き換えさせます。

**`STATUSPAGE_API_KEY` が空なら、測るだけで外へは何も送りません**（既定）。ページを持たないなら、何も設定しなくて
かまいません。

### 7.1 何を見て、何を送るか

| ページの部品 | 何を見るか | 送るもの |
|---|---|---|
| Bot | 管理画面の `/metrics` の `sycs_up{app="bot"}` | 状態 |
| 管理画面 | nginx を通したログイン画面が 200 を返すか | 状態・応答時間 |
| Web | nginx を通した `/health` が 200 を返すか | 状態・応答時間 |
| 配信 | 管理画面の `/metrics` の `sycs_up{app="cdn"}` | 状態 |
| （部品なし）nginx | 上の管理画面と Web の応答時間のうち、遅いほう（どちらも nginx を通して呼んでいる） | グラフの点（サイトの応答時間を 1 本にまとめたいとき） |
| （部品なし）Discord への ping | 管理画面の `/metrics` の `sycs_bot_gateway_latency_seconds`（Bot が測った、Discord のゲートウェイとの往復） | グラフの点 |
| （部品なし）DB | Postgres につないで、軽い問い合わせを 1 つ流す | グラフの点（つなぎはじめてから答えが返るまで） |

- **状態は、変わったときだけ送ります。** 3 回続けて落ちていたら `major_outage`、2 回続けて動いていたら
  `operational`。1 回の取りこぼし（再デプロイの数秒）では赤くしません
- **稼働率（Uptime）は、Statuspage が状態の履歴から自分で出します。** 数えるのは `major_outage` だった時間
  （`partial_outage` は 3 割に割り引く）で、`degraded_performance` と `under_maintenance` は数えません
  （[Display historical uptime of components](https://support.atlassian.com/statuspage/docs/display-historical-uptime-of-components)）
- **応答時間は、毎回 1 点送ります。** 落ちている回は送りません（0 や時間切れの秒数を送ると、グラフが「速くなった」
  「10 秒かかった」と読めてしまう。送らなければ、線がそこで途切れます）
- **Discord への ping は、Bot が動いていると見えた回にだけ送ります。** Bot が落ちても、最後に報告した数は
  `/metrics` に 2 分残ります。それを送ると、落ちているあいだも「速くつながっている」線が伸びます
- **DB は、応答時間のほかに、詰まり気味かを見てログに言います**（Statuspage へは送りません）。つないでいる数が
  上限（`max_connections`）の 8 割に届くか、ロック待ちが 1 件でもある状態が 2 回続いたら
  `DB: 詰まり気味（つないでいる数 …/…・ロック待ち … 件）`、解けたら `DB: 詰まりが解けた（…）`。読み取り専用でつなぎ、
  `pg_stat_activity` を読むだけで、表には触りません（5 秒で打ち切ります）
- **Statuspage で「Under maintenance」にしてあるあいだは、書き換えません。** 予告した作業の前に手で
  メンテナンス中にしておけば、作業のあいだに赤くならず、稼働率も落ちません。外したら、次の回から送ります
- **`/metrics` に行が無いあいだは、Bot と配信を動かしません。** 管理画面が落ちて読めない・Valkey が落ちている・
  Bot が 1 度も報告していない、のどれも「行が無い」になります。それを「落ちた」と送ると、管理画面が 1 つ落ちた
  だけで Bot と配信まで赤くなります

### 7.2 ここからは見えないもの

- **サーバーごと落ちたとき（電源・回線・Docker）は、`statuspage-report` も一緒に止まるので、ページは最後に送った
  状態のまま残ります。** 応答時間のグラフが途切れることでしか分かりません。外から見張る仕組みは、いまはありません
- 応答時間は、同じサーバーの中から測ったものです。見に来た人の回線と Cloudflare のぶんは入りません
- DB の応答時間には、つなぐ時間（認証と、Postgres が接続 1 本のためにプロセスを起こす時間）が入っています。アプリは
  つないだままの接続を使い回すので、アプリが 1 回の問い合わせで待つ時間より長く出ます。見るのは、数そのものより
  「ふだんより伸びたか」です
- 管理画面が落ちているあいだは `/metrics` を読めないので、Bot と配信は「分からない」のまま、最後の状態が残ります

### 7.3 設定

Statuspage の側で、部品（Components）と応答時間の入れ物（Your page → System metrics。Data source は
「I'll submit my own data for this metric」）を作ってから、その ID を `.env` に書きます。

| 変数 | 既定 | 意味 |
|---|---|---|
| `STATUSPAGE_API_KEY` | （空） | API の鍵。自分のアイコン → API info で作る。**空なら送らない** |
| `STATUSPAGE_PAGE_ID` | （空） | ページの ID（Statuspage の管理画面の URL `…/pages/<ここ>/…`）。空なら送らない |
| `STATUSPAGE_COMPONENT_BOT` | （空） | Bot の部品の ID（Components の Edit の、いちばん下の Component API ID）。空なら、その部品は送らない |
| `STATUSPAGE_COMPONENT_ADMIN` | （空） | 管理画面の部品の ID |
| `STATUSPAGE_COMPONENT_WEB` | （空） | Web の部品の ID |
| `STATUSPAGE_COMPONENT_CDN` | （空） | 配信の部品の ID |
| `STATUSPAGE_METRIC_ADMIN` | （空） | 管理画面の応答時間の ID（System metrics の Edit に出る `metric_id`）。空なら送らない |
| `STATUSPAGE_METRIC_WEB` | （空） | Web の応答時間の ID |
| `STATUSPAGE_METRIC_NGINX` | （空） | nginx（管理画面と Web のうち遅いほう）の応答時間の ID |
| `STATUSPAGE_METRIC_GATEWAY` | （空） | Discord への ping の ID |
| `STATUSPAGE_METRIC_DB` | （空） | DB の応答時間の ID |
| `STATUSPAGE_INTERVAL_SECONDS` | `60` | 確かめる間隔。Statuspage は点を 30 秒の刻みに丸めるので、30 より短くしても点は増えない |
| `STATUSPAGE_WEB_HOST` | `localhost` | Web に名乗る Host。**`ALLOWED_HOSTS` に入っているものにすること**（入っていないと Web が 400 で断り、動いているのに「落ちた」と送る） |
| `STATUSPAGE_INCIDENTS` | `false` | `true` なら、部品を `major_outage` にしたときにインシデントを起こし、戻ったら閉じる（7.5） |
| `STATUSPAGE_INCIDENT_NOTIFY` | `false` | インシデントを起こした・閉じたことを、購読者（メール・SMS・Webhook）へ知らせるか |
| `STATUSPAGE_INCIDENT_NAME` | （空 = `{components} が使えなくなっています`） | インシデントの題。`{components}` は落ちた部品の名前（Statuspage に付けた名前を「・」でつないだもの） |
| `STATUSPAGE_INCIDENT_BODY` | （空 = `{components} が応答していません。原因を調べています。`） | 起こしたとき（と、部品を足したとき）の文 |
| `STATUSPAGE_INCIDENT_RESOLVED_BODY` | （空 = `{components} は復旧しました。ご迷惑をおかけしました。`） | 閉じたときの文 |

**Statuspage の無料のプランは、メトリクスが 2 つまでです。** 上の 5 つのうち、出したい 2 つにだけ ID を入れます
（空のものは、測りはしますが送りません）。

DB を見るために、`statuspage-report` は Postgres のパスワードのファイル（`shared_secrets`）を読み取り専用で
付けています。つなぎ先（`POSTGRES_HOST` など）は compose に書いてあり、ふつうは変えません。

**鍵は、ページの中身を書き換えられる鍵です。** `.env` のほかには置かないでください（リポジトリ・チャット・
スクリーンショット）。漏れたら、API info でその鍵を消して、作り直してください（消した鍵は使えなくなります）。

応答時間の入れ物は、作っただけでは公開のページに出ません（Hidden）。点が届きはじめてから、System metrics の
Edit で表示に切り替えます。

### 7.4 動いているかの確かめ

```bash
docker logs sycs-voldemort-statuspage-report | tail -20
```

| 行 | 意味 |
|---|---|
| `STATUSPAGE_API_KEY が空なので、測るだけで Statuspage へは送らない` | 鍵を入れていない。測ってはいる |
| `60 秒おきに確かめて、…のページ <ID> へ送る` | 送る構成で起きた |
| `見えた状態: Bot=up 管理画面=up Web=up 配信=up DB=up（応答: …）` | いま見えているもの。**変わったときだけ**出る。DB は `up`・`busy`（詰まり気味）・`down` |
| `DB: 詰まり気味（つないでいる数 …/…・ロック待ち … 件）` | 7.1 のとおり。なったときと、解けたとき（`DB: 詰まりが解けた`）に 1 回ずつ出る |
| `DB: つながらない（…）` | Postgres に届かないか、パスワードのファイルを読めない。かっこの中が psql の言った理由 |
| `Bot: operational → major_outage を送った` | Statuspage を書き換えた |
| `Bot: Statuspage はもう operational（送らない）` | 起きたときに読んだら、もう同じだった |
| `…: Statuspage でメンテナンス中にしてあるので、… を送らない` | 7.1 のとおり、手を出していない |
| `…を送れない（HTTP 401: …）` | 鍵が違う。API info の鍵を確かめる |
| `…を送れない（HTTP 404: …）` | ページか部品・メトリクスの ID が違う（Statuspage の側で消したものの ID が残っているときも） |
| `/metrics を読めない（…）` | 管理画面に届かないか、403（下） |
| `部品を major_outage にしたらインシデントを起こし、…（購読者への通知: …）` | インシデントを起こす構成で起きた（7.5） |
| `Bot: インシデントを起こした（<ID>・通知 …）` | 7.5 のとおり起こした。同時に落ちたものは `…: 起こしてあるインシデント（<ID>）に足した` |
| `…: インシデント（<ID>）を resolved にした（通知 …）` | 部品が全部戻ったので閉じた |
| `…: インシデントを起こせない（HTTP …）` | 鍵にインシデントを書く権限が無いか、ページの ID が違う。次の回にやり直す |

`/metrics` が 403 のときは、5. と同じで接続元が `METRICS_ALLOWED_CIDRS` に入っていません。`statuspage-report` は
compose のネットワークの中から管理画面を直に読むので、接続元はそのコンテナの IP です（既定の `172.16.0.0/12` に
入ります）。

### 7.5 インシデント（障害の告知）

`STATUSPAGE_INCIDENTS=true` にすると、部品の色を変えるだけでなく、**インシデント**を起こします。公開のページに
「いま起きていること」として出て、`STATUSPAGE_INCIDENT_NOTIFY=true` なら購読者にも知らせが届きます。鍵は
`STATUSPAGE_API_KEY` のまま（同じ鍵でインシデントも書けます）。

- **起こす時点は、部品を `major_outage` にする時点と同じ**（3 回続けて落ちたとき）。一瞬の落ちでは起こしません。
  `/metrics` に行が無い（分からない）あいだと、Statuspage でメンテナンス中にしてあるあいだは、部品と同じく何もしません
- 起こすのは `investigating` で、落ちた部品を `major_outage` として付けます。題と文の `{components}` は、
  Statuspage に付けた部品の名前になります
- **二重に起こしません。** 起こす前に、毎回 `GET …/incidents/unresolved` で未解決のものを読みます。その部品を含む
  ものが（自分が起こしたものでも、人が手で起こしたものでも）もうあれば、何もしません。k3s で Pod を作り直しても
  手元の覚えに頼らないので、同じ障害で起こし直しません
- 自分が起こした未解決のものがあるあいだに**別の部品も落ちたら、同じインシデントに足します**（同時に落ちたものを
  1 つの告知にまとめる）
- **部品が全部 `operational` に戻ったら、`resolved` にします。** 閉じるのは自分が起こしたものだけ（metadata の
  `sycs_voldemort.source` が `statuspage-report`）。人が手で起こしたものには触りません
- API がうまくいかなかったときは、次の回にやり直します

**既定は `false`（起こさない）・通知も `false`。** 起こすかどうか・購読者へ知らせるかは、ページを持つ人が決めて、
compose なら `.env`、k3s なら ConfigMap の `sycs-site`（[K8S.ja.md](K8S.ja.md) の 11.。Reloader が入れ替える）に
書きます。

