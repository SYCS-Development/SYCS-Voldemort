# k8s（k3s）で動かす

[← README.ja.md に戻る](../README.ja.md)

いまの本番は `docker-compose.yml`（1 台の VM）で動いています。この文書は、同じものを k3s に載せて、ノード（物理の
マシンの上の VM）を足せば増やせる形にするときの手順です。**本番はまだ compose のままです**（k3s の側ができあがり
しだい、すぐ移します。移すのは本人）。マニフェストは `deploy/k8s/`、CI の確かめは `K8s / k8s manifests`
（[CI.ja.md](CI.ja.md)）と `tests/test_k8s_manifests.py` です。

決めた形は次のとおりです:

- **ノードは 3 台**（物理 3 台。それぞれ VM 1 つ）。3 台とも k3s の server（組み込みの etcd）にして、操作の面
  （API・スケジューラー）を 1 台止まっても動く形にします。アプリもこの 3 台に載ります
- **Cloudflare のトンネルはクラスターの中**（cloudflared の Deployment。`overlays/prod-tunnel-cluster`）
- **ログは DB の表 `app_log` に長く残す**。ノードのディスクが 1 台 32GB なので、入る年数を計算して **4 年**
  （1 日 1 万行の仮定。本番で測って直す。2.4）。ファイルのログは 3 日だけ

どれか 1 台が止まっても、Bot・管理画面・Web・配信・nginx・cloudflared は残りのノードで動き続けます。
**Postgres は 1 つのノードに固定**し、自動では切り替えません。Postgres のノードが止まっている間は、Bot も
止まります（担当を確かめられないので、二重につながない側に倒してある。[DESIGN.ja.md](DESIGN.ja.md) の 4.5）。
Valkey は固定しません（ディスクに何も書かないため）。ノードが止まると、1 分ほどで別のノードで起き直します（2.3）。
**本番は Postgres を 2 台（自動の切り替えあり）に移す手順を 12. に書いた。**

---

## 1. compose と何が違うか

| | compose | k8s（`deploy/k8s/`） |
|---|---|---|
| 並べ方 | どれも 1 つ | Bot・管理画面・Web・配信・nginx・cloudflared は 2 つ（3 台のうち別々のノードへ。preferred なのでノードが減っても並ぶ）。Postgres・Valkey・バックアップ・Statuspage への報告は 1 つ |
| Bot | 1 つ | 2 つ。Discord につなぐのは担当の 1 つだけ（待機の Bot は担当が止まると代わる）。入れ替えは 1 つ足してから 1 つ止める（`maxSurge 1`・`maxUnavailable 0`）。止める猶予は 30 秒（compose の `docker stop` は 10 秒） |
| Postgres のパスワード | `postgres-secret-init` が初回に作り、ボリューム `shared_secrets` に置く | Secret の `sycs-postgres`（キー `postgres_password`）を、同じ `/shared/postgres_password` に 1 ファイルだけ付ける。`POSTGRES_PASSWORD_FILE` は同じ |
| DB を作る（`user_state_audit`・`sycs_runtime`） | `postgres-user-state-init` | Postgres を使う Pod（Bot・管理画面・Web・バックアップ）の initContainer `ensure-databases`（`deploy/k8s/base/postgres/ensure-databases.sh`。同じ中身。何度流しても同じ） |
| `/app/data`（`app_data`） | 全部のコンテナで 1 つのボリュームを分け合う | **Pod ごとの emptyDir**（Pod を作り直すと消える）。分け合っていたもの（鍵・監視の控え・配信の音声・ログ）は、もう Postgres の表にある |
| ログ | ファイル（`data/logs/`）に 10 年（`LOG_RETENTION_DAYS`）。DB の `app_log` は 30 日（`LOG_DB_RETENTION_DAYS`） | ファイルは 3 日（`overlays/prod` で `LOG_RETENTION_DAYS=3`）で、Pod と一緒に消える。**長く残るのは DB の `app_log`（4 年。`overlays/prod` で `LOG_DB_RETENTION_DAYS=1460`）**と、Pod が生きている間の `kubectl logs`。`app_log` はバックアップに入らない（2.4） |
| DB へ移す前の配信のリンク（`data/djaudio_cache/`） | 期限まで nginx が送る | 無い。移す時点で、DB へ移す前のリンクはもう残っていないので、気にしなくてよい |
| バックアップ | DB のダンプ＋置き場のファイルの tar | DB のダンプだけ（`BACKUP_FILES=false`。鍵は DB の表にある）。置き場は PVC の `postgres-backups`（**Postgres と別のノード**のディスク。2.3） |
| 管理画面の `/backups` | 読み取り専用で付ける | 付けない（バックアップの結果は `sycs_runtime` の `backup_run` 表から読む） |
| Web の `/shared/vapid` | 書ける形で付ける | 付けない（鍵は `metal_prices` の `web_vapid_key` 表から読む。ファイルの写しは書けずにログに 1 行出るだけ） |
| 上限 | `mem_limit`・`pids_limit` | メモリの上限は同じ値（`resources.limits.memory`）。Postgres は compose に上限が無いので 2Gi。**pids の上限は書いていない**（Pod ごとには書けない。kubelet の設定になる） |
| 守り | `read_only`・`no-new-privileges`・`/tmp` だけ tmpfs | `readOnlyRootFilesystem`・`allowPrivilegeEscalation: false`・権限を全部落とす（nginx と Valkey は、入口が利用者を替えるのに要る `CHOWN`・`SETUID`・`SETGID` だけ戻す）・`/tmp` は emptyDir（Bot はディスク。yt-dlp が書き出して実行し、MP3 も置く）・API の鍵を持たせない・Service の環境変数を入れない（`POSTGRES_PORT=tcp://…` がぶつかる） |
| Postgres | root で起き、postgres に降りる | 初めから postgres（uid 70）。データは `PGDATA=/var/lib/postgresql/data/pgdata`。止めるときは preStop で fast の停止 |
| 回数の制限 | 管理画面のログインの試行などは、プロセスの中で数える | 同じ。Pod ごとに数えるので、2 つあれば実質 2 倍まで通る（これで構わないと決めた）。Web の回数の制限は Valkey で数えるので変わらない |
| 前に立つもの | nginx（ホストの 5001・8001） | nginx（2 つ）。Ingress と k3s の Traefik は使わない。外とつなぐのはクラスターの中の cloudflared（4.） |

環境変数は、サービスごとに `deploy/k8s/base/env/<名前>.env`（compose の `environment` と同じ名前・同じ既定）から
ConfigMap を作ります。compose の既定を変えたら、こちらも同じに直してください（`tests/test_k8s_manifests.py` が
突き合わせて、ずれていれば落ちます）。k8s でわざと変えた値（nginx の上流を FQDN に・`SYCS_RESOLVER=auto`・
`BACKUP_FILES=false` など）は、そのファイルの注釈とテストの `CHANGED`・`ADDED` にあります。本番だけで変えた値
（信じる帯域に Pod の帯域を足す・ログの期限・配信の音声の上限・PVC の大きさ）は `overlays/prod` にあります。

**心拍の名前について。** Web を 2 つ並べると、どちらもプロセスの番号が 1 なので、心拍の名前を台ごとにする変更
（`hb:<app>:<台>`。[MONITORING.ja.md](MONITORING.ja.md) の 3.）が入った版でないと、2 つの心拍が 1 つに重なります。
その版より前のイメージで k8s に載せないこと。

---

## 2. k3s を立てる

入れる版は **v1.37.2+k3s1**（CI の kubeconform も、この版の形で確かめています。上げるときは
`.github/workflows/k8s.yml` の `KUBERNETES_VERSION` も合わせる）。

3 台とも server にします（組み込みの etcd を 3 台で持つ）。etcd は多数決なので、**3 台のうち 2 台が動いていれば、
API もスケジューラーも動き続け、止まったノードの Pod をほかのノードで起こし直せます**。2 台が同時に止まると API は
止まります（そのときも、動いている Pod は動き続ける）。アプリは server の上でそのまま動きます（agent は置かない）。

### 2.1 1 台目（`--cluster-init`）

```sh
curl -sfL https://get.k3s.io | INSTALL_K3S_VERSION=v1.37.2+k3s1 sh -s - server \
  --cluster-init \
  --disable traefik \
  --disable servicelb \
  --write-kubeconfig-mode 0600

sudo cat /var/lib/rancher/k3s/server/token   # 2・3 台目に渡す（秘密。どこにも貼らない）
```

- `--disable traefik`: Ingress は使わない（外とつなぐのは 4. の cloudflared）
- `--disable servicelb`: ノードに口を開かない（トンネルはクラスターの中。4. の控えの (a) を使うときだけ要る）
- Pod の帯域（`--cluster-cidr`）は既定の `10.42.0.0/16`、Service の帯域（`--service-cidr`）は既定の `10.43.0.0/16`
  のまま使います（`overlays/prod` の信じる帯域と、Netdata の口の `10.43.200.10` がこれを前提にしている）
- 3 台とも、k3s を入れる前に journald を 500MB で止めます（ディスクが 32GB しかない。2.4）:
  `/etc/systemd/journald.conf` に `SystemMaxUse=500M` を書き、`sudo systemctl restart systemd-journald`

### 2.2 2 台目・3 台目（`--server`）

```sh
curl -sfL https://get.k3s.io | INSTALL_K3S_VERSION=v1.37.2+k3s1 K3S_TOKEN=<1 台目の token> sh -s - server \
  --server https://<1 台目の IP>:6443 \
  --disable traefik \
  --disable servicelb \
  --write-kubeconfig-mode 0600
```

- 指定（`--disable`・帯域）は 3 台とも同じにします（違うと加われない・振る舞いがずれる）
- `--server` は加わるときに 1 度使うだけです。加わったあとは、1 台目が止まっても残りの 2 台で動きます
- 1 台ずつ足し、`kubectl get nodes` で前の 1 台が Ready になってから次を足します。3 台とも `control-plane,etcd` の
  役で並べば済み

ノードどうしで通す口: 6443/tcp（API）・2379〜2380/tcp（etcd）・8472/udp（flannel の VXLAN）・10250/tcp（kubelet）。
外（インターネット）へは開きません（Cloudflare のトンネルが外とつなぐ）。

**2 台しか無いときの形（控え）。** etcd の多数決は 2 台では成り立たない（1 台止まると止まる）ので、1 台目を
`--cluster-init` を付けない server にし、2 台目は agent（`K3S_URL=https://<server の IP>:6443 K3S_TOKEN=<node-token> sh -`）
にします。server が止まっている間も動いている Pod は動き続けますが、止まった Pod を別のノードで起こし直すことは
できません。

### 2.3 Postgres とバックアップを置くノードを決める

```sh
kubectl label node <バックアップのノード> sycs-voldemort/backup=true
```

Postgres は CloudNativePG の 2 台で、名札 `sycs-voldemort/db=true` の 2 つのノードに置きます（12.1）。バックアップの
ノードは、その 2 つとは**別の**ノードにします。

- **Postgres のノード**（`db=true`。本番は k3s-01 と k3s-03）: Postgres の PVC は k3s の local-path（そのノードの
  `/var/lib/rancher/k3s/storage/`）に作られ、一度作るとそのノードから動きません。本番のデータ（ログを含む。2.4）は
  このノードのディスクにあります。以前の 1 つの Postgres は名札 `sycs-voldemort/data=true` のノードに置いていました
  （2026-12-21 に片付けた。12.4）
- **バックアップのノード**（`backup=true`）: バックアップ（`postgres-backup`）が置かれ、PVC `postgres-backups` も
  そのノードのディスクに作られます。`pg_dump` は Service の `postgres` へ網越しにつなぎます。データのノードの
  ディスクを失っても、バックアップは残ります（compose の 1 台では同じディスクだった）。ただし 2 台とも同じ場所の
  マシンなので、外への持ち出しは別に要ります（[BACKUP.ja.md](BACKUP.ja.md)。`docker exec` を
  `kubectl -n sycs exec deploy/postgres-backup` に読み替える）
- バックアップのノードが止まっている間は、バックアップが取られません（Postgres とアプリは動き続ける）。起きたときに
  if-stale で取り直します。`/metrics` の `sycs_backup_status` で分かる

Bot・管理画面・Web・配信・nginx・cloudflared（2 つずつ）は、別々のノードへ散ります（preferred の anti-affinity）。
3 台のうちどの 2 台に載るかは決めていません（名札のノードにも載る）。1 台止まると、そこにあった Pod は残りの
ノードで起こし直されます。

Valkey・warp-proxy・Statuspage への報告（1 つずつで、どのノードでも動けるもの）は名札で固定せず、ノードが止まったら
**30 秒**で別のノードへ移します（`overlays/prod` の tolerations。既定は 300 秒）。ノードが止まったと分かるまでの
約 40 秒と合わせて、1 分ほどで戻ります。Valkey の中身（心拍・数・Web の回数の制限）は移ると空から始まりますが、
どれも作り直されるので手当ては要りません（`/metrics` の `sycs_up` が 1 分ほど 0 になりうる）。

### 2.4 ディスク（1 台 32GB）の内訳と、ログを何年残せるか

ノードのディスクは **3 台とも 32GB** です。k8s では、ファイルのログ（`/app/data/logs/`）は Pod の emptyDir に書かれ、
Pod と一緒に消えます（ノードの中にしか無く、Pod ごとにばらばら）。そこで、**長く残すのは DB の表 `app_log`
だけ**にし（各アプリ〔Bot・管理画面・Web・配信〕がファイルと同じ行を送る。`sycs_runtime`）、ファイルのログは
**3 日**（`overlays/prod` の `LOG_RETENTION_DAYS=3`。emptyDir の上限は 512Mi、配信は 256Mi）にしています。
compose の既定（ファイル 3650 日・`app_log` 30 日）は変えません（compose ではファイルが 10 年残る）。

`app_log` の期限（`LOG_DB_RETENTION_DAYS`）は、データのノード（名札 `sycs-voldemort/data=true`）の 32GB から、ほかに
要るものを引いた残りで決めます。バックアップは別のノード（名札 `sycs-voldemort/backup=true`。2.3）に置くので、
データのノードの 32GB には入りません。**下の値は見積もりと仮の値です。移す前に 2.5 で本番を測り、この表を直します。**

**どのノードにもあるもの**（GB）:

| 内訳 | 見積もり | 考え方 |
|---|---|---|
| OS | 3.0 | Debian 12 / Ubuntu Server の最小（1.5〜2）＋カーネルと apt の更新の余白 |
| `/var/log` | 1.5 | journald を 500MB で止める（`/etc/systemd/journald.conf` の `SystemMaxUse=500M`。既定はディスクの 10%＝3.2GB）＋コンテナのログ（kubelet の既定は 1 コンテナ 10MiB × 5 本。20 コンテナほどで最大 1GB） |
| k3s 本体 | 1.0 | `/var/lib/rancher/k3s/data`（1 版 0.3〜0.5。上げると前の版も残る） |
| 組み込みの etcd | 1.0 | DB は数百 MB。スナップショットは k3s の既定で 12 時間ごと・5 個（`/var/lib/rancher/k3s/server/db/snapshots`） |
| コンテナのイメージ | 4.0 | このリポジトリの 7 つは GHCR の圧縮で計 638MB（`main`。bot 379・postgres-backup 116〔postgres:16-alpine と層を分け合う〕・admin 39・web 38・cdn 35・nginx 22・statuspage-report 9）。ほかに postgres・valkey・cloudflared・k3s の部品で 0.3GB ほど。containerd は圧縮のままのものと展開したもの（圧縮の 2〜3 倍）を両方持つので、一揃いで 2.5GB ほど。`main` を取り直すと前の版が残る（kubelet が古いイメージを消すのは、ディスクの使用が 85% を超えてから）ので、2 世代ぶん |
| アプリの emptyDir | 1.5 | ふだんの見込み。上限の合計は 1 ノードに 1 つずつで 4.8（ファイルのログ 512Mi × 3＋256Mi・Bot の `/tmp` 2Gi〔DJAudio の 200MiB × 同時 3 つ × 変換の前後 2 本 ≈ 1.2GB〕・nginx の `/tmp` 1Gi） |
| kubelet が Pod を追い出す線 | 1.6 | k3s の既定で、空きが 5% を切ると Pod を追い出す（**Postgres も追い出される**）。使えない分 |
| **計** | **13.6** | 名札の無い 3 台目は、残り 18GB ほどが空く |

**データのノードだけにあるもの**（GB）:

| 内訳 | 見積もり | 考え方 |
|---|---|---|
| Postgres の `/tmp` | 0.3 | 上限は 1Gi。ふつうは空 |
| `metal_prices`・`user_state_audit` | 1.0 | **仮の値**（いまの大きさは分からない。2.5 で測る） |
| 配信の音声（`sycs_runtime` の `djaudio_chunk`） | 2.0 | 合計の上限 `DJAUDIO_CACHE_MAX_TOTAL_BYTES` を `overlays/prod` で **1GiB** にした（compose の既定 5GiB は 32GB には大きすぎる。1 つの上限 200MiB の 5 つぶん）。消したあとの空きはすぐには縮まないので 2 倍 |
| WAL | 1.5 | `max_wal_size` の既定 1GB と、それを一時的に超える分 |
| `sycs_runtime` のほかの表 | 0.2 | 心拍・担当・バックアップの結果など |
| 余白 | 3.0 | ディスクの 10% ほど（急な増え・VACUUM・版上げ） |
| **計** | **8.0** | |

**バックアップのノードだけにあるもの**（GB）:

| 内訳 | 見積もり | 考え方 |
|---|---|---|
| バックアップの `/tmp` | 0.3 | 上限は 1Gi。ふつうは空 |
| バックアップ（PVC `postgres-backups`） | 4.5 | 1 日のダンプ **仮 0.3GB**（`app_log` と配信の音声は中身を外すので小さい）× 15 本（`BACKUP_RETENTION_DAYS` の既定 14 日＋今日） |
| 余白 | 3.0 | ディスクの 10% ほど |
| **計** | **7.8** | 使用は 16.8GB（追い出しの線と余白を除く。53%）。80% までに、あと 8.8GB ある |

**ログに充てられる大きさ** L ＝ 32 − 13.6 − 8.0 ＝ **10.4GB**（データのノード）。

**1 年あたりのログの量**（[UPGRADE.ja.md](UPGRADE.ja.md) の `app_log` の行の見積もり: 1 行およそ 0.5KB〔JSON の 1 行＋列＋
索引 2 つ〕）。1 日の行数 N（全部のアプリの合計）は**仮に 1 万行**とします（UPGRADE.ja.md の例の小さいほう。本番は
まだ測っていない）:

| 1 日の行数 N | 1 年の `app_log` | 10.4GB に入る年数 |
|---|---|---|
| 5 千行 | 0.9GB | 11 年ほど |
| **1 万行（仮定）** | **1.8GB** | **5.7 年ほど** |
| 2 万行 | 3.7GB | 2.8 年ほど |
| 5 万行 | 9.1GB | 1.1 年ほど |

**結論: 10 年は入りません。** 1 日 1 万行の仮定で、入るのは 5.7 年ほど。`overlays/prod` の `LOG_DB_RETENTION_DAYS`
は、これより短い **1460 日（4 年。7.3GB）** にしています。満ちたときのデータのノードの使用は 24.3GB（追い出しの線と
余白を除く。76%）で、Netdata の既定のディスクの警告（使用 80%）の下に収まります（5 年にすると 26.1GB・82% で
超える）。Postgres のデータの PVC は、`metal_prices`・`user_state_audit` 1.0＋配信の音声 2.0＋WAL 1.5＋ほかの表 0.2
＋`app_log` 7.3 ＝ 12.0GB に余白を足して **14Gi**、バックアップの PVC は 4.5GB に余白を足して **6Gi** にしています
（どちらも `overlays/prod`。base は 20Gi）。

**測った値で直す式:**

```
LOG_DB_RETENTION_DAYS ＝ L ÷ (N × r)
  L ＝ 32GB − どのノードにもあるもの − データのノードだけにあるもの（2.5 で測った値で上の表を直したもの）
  N ＝ 1 日の行数（全部のアプリの合計。2.5）
  r ＝ 1 行の大きさ（索引込み。2.5 で測る。測れなければ 0.5KB）
```

例: L ＝ 10.4GB・N ＝ 1 万・r ＝ 0.5KB なら 10.4GB ÷ 5MB ＝ 2080 日。そこから、満ちたときの使用が 80% の下に収まる
日数に丸める。直すときは:

1. `overlays/prod/kustomization.yaml` の `LOG_DB_RETENTION_DAYS` と、Postgres の PVC（`metal_prices` などの実の
   大きさ＋配信の音声 2.0＋WAL 1.5＋ほかの表＋N × r × 日数）を直す
2. **PVC は、apply する前に決める**（StatefulSet の `volumeClaimTemplates` は作ったあとに変えられない。もう作ったあと
   なら、local-path は大きさを守らないので、PVC の値はそのままでよい。効くのはノードの空き）
3. 期限を延ばしても、もう落とした日は戻らない。縮めると、次の 1 日 1 回の手入れで期限を過ぎた日が落ちる

- **local-path は大きさを守りません**（上限にも予約にもならない）。PVC の値は「そのノードのディスクに、これだけ
  空けておく」という目安で、実際に効くのはノードのディスクの空きです。空きが 5% を切ると kubelet が Pod を
  追い出し、Postgres も止まります。Netdata のディスクの警告を見る
- 移したあとは、翌日から大きさを見る（2.5 の SQL）。1 日の増えかた × `LOG_DB_RETENTION_DAYS` が、L に収まるか

**`app_log` はバックアップに入りません。** バックアップ（`docker/postgres-backup.sh` の `pg_dump`）は `app_log*` の
中身を外して、表の形だけを取ります。compose ではファイルのログがボリュームに残っていましたが、k8s では
ログの写しはどこにもありません。**データのノードのディスク（Postgres の PVC）を失えば、ログも全部失います**
（DB をバックアップから戻しても、ログは空で戻る）。バックアップの扱いはいまは変えていません（9.）。

**区分けの数について（確かめていない）。** `app_log` は日ごとに区分けするので、4 年で区分けが 1460 個ほどになります。
開発者パネルの読み（`log_db.rs` の `RECENT_SQL`）は時刻の範囲で絞っていないので、読むたびに全部の区分けを開きます。
区分けが増えるほど重くなり、数千になると Postgres のロックの表（`max_locks_per_transaction`。既定 64）が足りなく
なるおそれがあります（9.）。

### 2.5 本番で大きさを測る（compose のいまの本番で）

移す前に、いまの compose の本番で次を測り、**2.4 の 2 つの表と式を、測った値で直します**。

```sh
# ノードのディスク（いまの VM。k3s のノードの見当に）
df -h /

# DB ごとの大きさ
docker exec sycs-voldemort-postgres psql -U metal_user -d postgres -c \
  "SELECT datname, pg_size_pretty(pg_database_size(datname)) FROM pg_database
   WHERE datname IN ('metal_prices', 'user_state_audit', 'sycs_runtime')"

# sycs_runtime の中: 配信の音声・app_log（区分けの合計）・WAL
docker exec sycs-voldemort-postgres psql -U metal_user -d sycs_runtime -c \
  "SELECT pg_size_pretty(pg_total_relation_size('djaudio_chunk')) AS djaudio,
          pg_size_pretty((SELECT sum(pg_total_relation_size(inhrelid)) FROM pg_inherits
                          WHERE inhparent = 'app_log'::regclass)) AS app_log,
          pg_size_pretty((SELECT sum(size) FROM pg_ls_waldir())) AS wal"

# app_log の 1 日の行数（N）と、1 行の大きさ（r。索引込み）
docker exec sycs-voldemort-postgres psql -U metal_user -d sycs_runtime -c \
  "SELECT time::date AS day, count(*) FROM app_log GROUP BY 1 ORDER BY 1 DESC LIMIT 8"
docker exec sycs-voldemort-postgres psql -U metal_user -d sycs_runtime -c \
  "SELECT pg_size_pretty(sum(pg_total_relation_size(inhrelid)) / NULLIF((SELECT count(*) FROM app_log), 0))
   FROM pg_inherits WHERE inhparent = 'app_log'::regclass"

# ファイルのログ（1 日の行数の確かめにも。zcat … | wc -l は UPGRADE.ja.md の app_log の行）
docker exec sycs-voldemort du -sh /app/data/logs

# バックアップの置き場（1 日のダンプの大きさ × 15 本）
docker exec sycs-voldemort-postgres-backup sh -c 'du -sh /backups; ls -lh /backups | tail -n 8'

# イメージの大きさ（展開した大きさ）
docker image ls --format '{{.Repository}}:{{.Tag}} {{.Size}}' | grep -E 'sycs-voldemort|postgres|valkey|cloudflared'
```

- 1 日の行数は、ちょうど 1 日ぶんある日（今日でない日）を使う。`app_log` が始まって 1 日経っていなければ、ファイル
  （`zcat /app/data/logs/bot.jsonl.<昨日の日付>.gz | wc -l`。admin・web・cdn も）を足す
- 1 行の大きさは、行が少ないうちは空の区分けの分で大きく出る。数日ぶん溜まってから測る
- `metal_prices`・`user_state_audit` は、今後も増える（相場の履歴など）。1 か月あけて 2 回測り、増えかたも 2.4 に足す

### 2.6 Docker と同じ VM に入れるとき

k3s は Docker とは別の containerd で動くので、同じ VM に並べられます。(b) ではノードに口を開かないので、compose の
nginx（ホストの 5001・8001）とぶつかりません。

イメージ（`ghcr.io/sycs-development/…`）は、いまの compose と同じく、ログインせずに取ってくる前提です。GHCR の
パッケージを非公開にしたら、`imagePullSecrets` が要ります。

2026-12-02 にリポジトリを GitHub の Organization（SYCS-Development）へ移し、イメージの置き場も
`ghcr.io/sycs-development/…` に変わりました。Org に新しくできたパッケージは非公開で始まることがあるので、7 つとも
**Public** になっていることを確かめます（Org の Packages → 各パッケージ → Package settings → Change visibility）。
それより前のイメージ（`ghcr.io/sukun-inu/…`）は、2026-12-02 に全部消しました（本人の指示）。**戻せるのは Org へ移した
あとの版（`ghcr.io/sycs-development/…:sha-<コミット>`）だけ**です。`kubectl rollout undo` や Portainer の以前の版への
戻しは、古い ReplicaSet が消したイメージを指していることがあるので使わず、deploy/prod の版を戻します（10.2）。

---

## 3. Secret と ConfigMap を作る

**値はリポジトリにも、この文書にも書きません。** いまの compose のホストにある `.env` と、Postgres のボリュームから
取ります。どれも名前空間 `sycs` に作ります（無ければ `kubectl create namespace sycs`）。

### 3.1 `sycs-postgres`（Postgres のパスワード）

compose と同じパスワードにします（compose が初回に作って、ボリュームに置いたもの）。compose のホストで:

```sh
docker exec sycs-voldemort-postgres cat /shared/postgres_password > postgres_password
chmod 600 postgres_password
kubectl -n sycs create secret generic sycs-postgres --from-file=postgres_password=postgres_password
shred -u postgres_password
```

新しく作るなら `tr -dc 'A-Za-z0-9' </dev/urandom | head -c 48 > postgres_password`（compose の
`postgres-secret-init` と同じ作り方）。**Postgres が一度データを作ったあとにこの Secret を変えても、Postgres の
パスワードは変わりません**（初回だけ読む。変えるときは `ALTER USER` も要る）。

### 3.2 `sycs-app`（アプリの秘密）

compose で既定の無い `${…}` だったもの（と、Statuspage の鍵）です。compose の `.env` を読んで作ります
（`.env` に無いものは空の値になり、compose で空だったときと同じに扱われます）:

```sh
set -a; . ./.env; set +a
kubectl -n sycs create secret generic sycs-app \
  --from-literal=DISCORD_BOT_TOKEN="$DISCORD_BOT_TOKEN" \
  --from-literal=DISCORD_CLIENT_ID="$DISCORD_CLIENT_ID" \
  --from-literal=DISCORD_CLIENT_SECRET="$DISCORD_CLIENT_SECRET" \
  --from-literal=ADMIN_FLASK_SECRET_KEY="$ADMIN_FLASK_SECRET_KEY" \
  --from-literal=METALPRICE_API_KEY="$METALPRICE_API_KEY" \
  --from-literal=OPENAI_API_KEY="$OPENAI_API_KEY" \
  --from-literal=GROQ_API_KEY="$GROQ_API_KEY" \
  --from-literal=WORKERS_AI_API_TOKEN="$WORKERS_AI_API_TOKEN" \
  --from-literal=WORKERS_AI_ACCOUNT_ID="$WORKERS_AI_ACCOUNT_ID" \
  --from-literal=VIRUSTOTAL_API_KEY="$VIRUSTOTAL_API_KEY" \
  --from-literal=VAPID_PUBLIC_KEY="$VAPID_PUBLIC_KEY" \
  --from-literal=VAPID_PRIVATE_KEY="$VAPID_PRIVATE_KEY" \
  --from-literal=TURNSTILE_SECRET_KEY="$TURNSTILE_SECRET_KEY" \
  --from-literal=STATUSPAGE_API_KEY="$STATUSPAGE_API_KEY"
```

| キー | 使う Pod |
|---|---|
| `DISCORD_BOT_TOKEN` | Bot・管理画面（**これだけは必須**。無いと Pod が起きない） |
| `DISCORD_CLIENT_ID`・`DISCORD_CLIENT_SECRET`・`ADMIN_FLASK_SECRET_KEY`・`OPENAI_API_KEY` | 管理画面 |
| `METALPRICE_API_KEY`・`GROQ_API_KEY` | Bot・管理画面・Web |
| `WORKERS_AI_API_TOKEN`・`WORKERS_AI_ACCOUNT_ID` | Bot・Web。AI を使うところが先に尋ねる Cloudflare Workers AI（作り方は [SETUP.ja.md](SETUP.ja.md) の環境変数の表）。どちらかが空なら Groq だけに尋ねる |
| `VIRUSTOTAL_API_KEY` | Bot・管理画面 |
| `VAPID_PUBLIC_KEY`・`VAPID_PRIVATE_KEY` | Web（ふつうは空。入れると表の鍵より勝つ） |
| `TURNSTILE_SECRET_KEY` | Web。Push 通知の登録の前のボット除け（Cloudflare Turnstile）の秘密のキー。Cloudflare の Turnstile の画面のウィジェット「SYCS Push 通知の登録」から写す。空なら確かめない。あとから足すときは `kubectl -n sycs edit secret sycs-app` か、同じコマンドで作り直す |
| `STATUSPAGE_API_KEY` | Statuspage への報告（空なら送らない） |

`ADMIN_FLASK_SECRET_KEY` も、ふつうは空です（入れると表の鍵より勝つ。[DESIGN.ja.md](DESIGN.ja.md) の 2.4）。
変えたら、使う Pod を起こし直します（`kubectl -n sycs rollout restart deployment`）。

### 3.3 `sycs-cloudflared`（トンネルのトークン）

```sh
kubectl -n sycs create secret generic sycs-cloudflared --from-literal=token="<トンネルのトークン>"
```

トークンは Cloudflare の画面（Zero Trust → Networks → Tunnels → トンネル → Configure の、インストールのコマンドに
出る `eyJ…`）。いまホストの cloudflared が使っているトンネルと同じものにします。シェルの履歴に残したくなければ、
`--from-file=token=<ファイル>` にします。

### 3.4 `sycs-site`（サイトごとの秘密でない値。無くてもよい）

compose の `.env` の**秘密でない行**のうち、既定から変えているものを置きます。どの Pod も環境変数の最後にこれを
読むので、`deploy/k8s/base/env/` の既定より勝ちます（秘密は 3.2 が勝つ）。

```sh
kubectl -n sycs create configmap sycs-site --from-env-file=site.env
```

`site.env` の例（値は本番のものに）:

```sh
DISCORD_REDIRECT_URI=https://<管理画面のホスト>/admin/callback
DJAUDIO_BASE_URL=https://<管理画面のホスト>
FLASK_SECURE_COOKIES=true
# nginx が読む名前は compose と違う（compose は FLASK_SECURE_COOKIES・ALLOWED_HOSTS から渡していた）
SYCS_SECURE_COOKIES=true
```

**入れてはいけないもの**: `TRUSTED_PROXY_CIDRS`・`METRICS_ALLOWED_CIDRS`（compose の値のままだと Pod の帯域が
抜けて、nginx を信じなくなる）・`LOG_DB_RETENTION_DAYS`・`LOG_RETENTION_DAYS`・`DJAUDIO_CACHE_MAX_TOTAL_BYTES`（compose の
`.env` の値で、`overlays/prod` の 32GB に合わせた値を上書きしてしまう）・`POSTGRES_HOST`・`VALKEY_URL`・`NGINX_*_UPSTREAM`・`*_IMAGE`（k8s では
意味が違うか、`overlays/prod` で決めている）。`ALLOWED_HOSTS` を変えるときは、nginx の `SYCS_WEB_ALLOWED_HOSTS` も
同じ値にします（compose は 1 つの値を両方に渡していた）。変えたら `kubectl -n sycs rollout restart deployment` で
読み直させます（この ConfigMap は名前にハッシュが付かないので、変えても Pod は入れ替わらない）。
`GROQ_PROXY` も入れません（`overlays/prod` が warp-proxy に向けている。3.5）。

### 3.5 `sycs-warp`（Groq への出口の WARP の鍵）

本番のグローバル IP は、Groq に IP 単位で断られます（鍵が無くても 403 `Access denied. Please check your network
settings.`）。`overlays/prod` は、Groq へ送るときだけ Cloudflare WARP を通します。

- 出口は wireproxy（`overlays/prod/warp-proxy.yaml`）。WireGuard をプロセスの中だけで動かす HTTP のプロキシで、
  NET_ADMIN もトンネルのデバイスも要りません。
- Bot・管理画面・Web の `GROQ_PROXY` は `http://warp-proxy.sycs.svc.cluster.local:8080` です（`overlays/prod` の
  literals）。Discord など、ほかの外向きの通信は通しません。

WARP の WireGuard の設定（秘密鍵を含む）は、wgcf で作って Secret に入れます。

```sh
wgcf register      # WARP の登録（wgcf-account.toml ができる）
wgcf generate      # wg-quick の形の設定（wgcf-profile.conf）
kubectl -n sycs create secret generic sycs-warp --from-file=wg.conf=wgcf-profile.conf
```

- **warp-proxy は 1 つだけ**（Recreate）。同じ鍵で 2 つが同時につなぐと、どちらもつながりません。手で別の
  wireproxy を立てて試すときは、warp-proxy を 0 にしてからにします。
- Secret が無いと warp-proxy は起きず、Groq の呼び出しは失敗します（Groq は会話・投稿の判定・相場の予測の控え。
  Workers AI は WARP を通らないので、そちらが答える間は変わりません）。
- 確かめるときは Groq の答えで見ます（`cloudflare.com/cdn-cgi/trace` は WARP 越しにはつながりませんでした）。

```sh
kubectl -n sycs run groq-check --rm -i --restart=Never --image=curlimages/curl --   curl -sS -o /dev/null -w '%{http_code}
' -x http://warp-proxy.sycs.svc.cluster.local:8080   https://api.groq.com/openai/v1/models
```

鍵を付けていないので、WARP を通っていれば 401、通っていなければ 403 です。

---

## 4. Cloudflare のトンネル（クラスターの中の cloudflared）

外から届くのは nginx だけです（Ingress は使わない）。nginx の Service（`sycs-voldemort-nginx`。ClusterIP）の口は
5001（管理画面と配信）と 8000（Web）。**トンネルはクラスターの中で動かすと決めました**（(b)。apply するのは
`deploy/k8s/overlays/prod-tunnel-cluster`）。cloudflared を 2 つ（別のノード）動かし、Cloudflare の画面の行き先を
nginx の ClusterIP の名前にします。

- ノードが 1 台止まっても、残った cloudflared が外とつながったまま
- ノードに口を開かない（LAN から 5001・8001 は開けない）
- `/metrics` は外からは 403 のまま（cloudflared が付ける `X-Forwarded-For` で、外の IP に戻る）

### 4.1 つなぎ方

1. 3.3 の Secret を作る
2. `kubectl apply -k deploy/k8s/overlays/prod-tunnel-cluster`
3. Cloudflare の画面（Zero Trust → Networks → Tunnels → トンネル → Public Hostname）で、それぞれのホスト名の
   Service を次にする:
   - 管理画面（と配信）: `http://sycs-voldemort-nginx.sycs.svc.cluster.local:5001`
   - Web: `http://sycs-voldemort-nginx.sycs.svc.cluster.local:8000`
4. `kubectl -n sycs get pods -l app.kubernetes.io/name=cloudflared` が 2 つとも Ready（`/ready` が 200 =
   Cloudflare とつながっている）
5. 画面のトンネルの Connectors に、2 つ（それぞれ別のノード）が並ぶ。ホストの cloudflared は、外から届くのを
   確かめてから止める（同じトンネルなら、止めるまで 3 つめのつなぎ手として並ぶだけ）

### 4.2 控え: (a) ホストの cloudflared のまま

`deploy/k8s/overlays/prod-tunnel-host` は、k3s の ServiceLB で全部のノードの 5001・8001 を nginx へつなぎ
（Service `sycs-voldemort-nginx-public`）、ホストの cloudflared の設定を変えずに使う形です。本番では使いません。
cloudflared の動くホストが止まると外から届かず、ServiceLB を通った接続は Pod の帯域から来たように見えるので LAN から
`/metrics` が読めます。使うなら、k3s を `--disable servicelb` なしで立て、compose の nginx を止めてから apply します。

---

## 5. compose から移す

> この節は、compose から k3s へ移したとき（2026-12-01）の手順です。`postgres-0` は、そのころの 1 つの Postgres
> （StatefulSet）。今の Postgres は CloudNativePG の 2 台（12.）で、DB に入るときは `deploy/postgres-backup` から
> `psql -h postgres`（12.7）を使います。

k3s の側（2.〜4.）ができあがったら、すぐ移します。移す前の配信のリンク（DB へ移す前の `data/djaudio_cache/`）は
もう無いので、気にしなくてよい。DB にある DJAudio のリンクは、DB と一緒に移ります。

**書き込む側を止めてから DB を写します。** 止めずに写すと、写したあとに compose の側で書かれたもの（設定の変更・
DJAudio のリンク）が失われます。所要はおよそ 15 分（その間 Bot は止まり、画面は 502）。

1. **前提を確かめる。** compose で動いている版が、鍵（管理画面のセッションの秘密鍵・VAPID の鍵）を表に置く版
   以降であること（`docker exec sycs-voldemort-postgres psql -U metal_user -d user_state_audit -c 'SELECT origin FROM admin_session_secret'`
   と `… -d metal_prices -c 'SELECT origin FROM web_vapid_key'` に 1 行ずつ）。**表に鍵が無いまま移すと、k8s の
   管理画面と Web が新しい鍵を作り、全員のログインが切れ、登録済みの端末に通知が届かなくなります**。あわせて、
   2.5 で本番の大きさと 1 日の行数を測り、2.4 の表と `overlays/prod` の `LOG_DB_RETENTION_DAYS`・PVC の大きさを
   直しておく（PVC は apply したあとに変えられない）
2. 3. の Secret と ConfigMap を作る
3. compose の書き込む側を止める（Postgres は動かしたまま）:
   ```sh
   docker compose stop sycs-voldemort sycs-voldemort-admin sycs-voldemort-web sycs-voldemort-cdn \
     statuspage-report postgres-backup
   ```
4. 3 つの DB を写す（compose のホストで。ロールは k8s の Postgres が同じ名前で作るので要らない）:
   ```sh
   for db in metal_prices user_state_audit sycs_runtime; do
     docker exec sycs-voldemort-postgres pg_dump -U metal_user -d "$db" -Fc > "$db.dump"
   done
   ```
   `sycs_runtime` には DJAudio の音声（compose の上限は 5GiB）と、compose の `app_log`（30 日ぶん）が入っています。
   k8s の上限は 1GiB（2.4）なので、1GiB より多く写すと、移したあと Bot が期限の近いものから消して 1GiB まで減らし、
   消した分のディスクは Postgres の中に空きとして残ります。2.5 で測った `djaudio` が 1GiB を超えていれば、
   `--exclude-table-data=djaudio_chunk --exclude-table-data=djaudio_entry` を足して音声を写さない（その分のリンクは
   切れる）か、移したあとに一度 `kubectl -n sycs exec postgres-0 -- psql -U metal_user -d sycs_runtime -c 'VACUUM FULL djaudio_chunk'`
   を流してディスクを返す（その間、配信は待たされる）
5. k8s に apply して、**すぐ** Postgres のほかを 0 にする（アプリは initContainer で Postgres が答えるのを待って
   いるので、すぐ止めれば DB に触らない）:
   ```sh
   kubectl apply -k deploy/k8s/overlays/prod-tunnel-cluster
   kubectl -n sycs scale deployment --all --replicas=0
   kubectl -n sycs rollout status statefulset/postgres
   ```
6. 空の DB を作って（もうあれば「already exists」で止まるだけ）、写したものを戻す:
   ```sh
   for db in user_state_audit sycs_runtime; do
     kubectl -n sycs exec postgres-0 -- psql -U metal_user -d postgres -c "CREATE DATABASE \"$db\"" || true
   done
   for db in metal_prices user_state_audit sycs_runtime; do
     kubectl -n sycs exec -i postgres-0 -- \
       pg_restore -U metal_user -d "$db" --clean --if-exists --no-owner --single-transaction < "$db.dump"
   done
   ```
7. もう一度 apply して、数を元に戻す（`kubectl apply -k deploy/k8s/overlays/prod-tunnel-cluster`。`replicas` が
   マニフェストの値に戻る）
8. 4.1 の 3.〜5. でトンネルを切り替える
9. 7. の確かめをする。済んだら compose の残り（Postgres・nginx・Valkey）を止める。**compose のボリュームは
   消さない**（8. の戻し先。compose の 30 日より前のログは、compose のボリュームのファイル〔`data/logs/`〕にだけ
   ある。k8s へは移らない）

VAPID の鍵とセッションの秘密鍵は DB の表に入っているので、DB を写せば付いてきます（ファイルを移す手順は要らない）。

---

## 6. Netdata の `/metrics`

Netdata は VM（k3s のノード）の上で動き、管理画面の `/metrics` を読みます。k8s では、決め打ちの ClusterIP の
Service `sycs-metrics`（`10.43.200.10:5001`。`deploy/k8s/overlays/prod/metrics-service.yaml`）を読みます。
ノードの外（LAN）には開きません。ノードから ClusterIP へ出た接続は、kube-proxy がノードの `10.42.x.x` に付け替える
ので、管理画面から見ると Pod の帯域（`METRICS_ALLOWED_CIDRS` に足してある）から来ます。

`/etc/netdata/go.d/prometheus.conf` の `url` を変えるだけです（ほかは `docker/netdata-go.d-prometheus.conf` のまま）:

```yaml
jobs:
  - name: sycs
    url: http://10.43.200.10:5001/metrics
```

- `10.43.200.10` をほかの Service が使っていて apply が落ちたら、`metrics-service.yaml` の `clusterIP` を空いている値に
  変え、Netdata の `url` も合わせる
- Netdata が k3s のノードでない所で動くなら、ClusterIP には届きません。そのときは `sycs-metrics` を NodePort にして、
  ノードの IP とその口を読ませます。ただし NodePort は LAN に開き、ノードを通ると Pod の帯域に見えるので、LAN から
  `/metrics` が読めるようになります（4.2 の (a) と同じ弱み）
- `sycs_up{app}` は、その app の台のうち 1 台でも生きていれば 1。台ごとは `sycs_instance_up{app,instance}`
  （`instance` は Pod の名前）

---

## 7. 確かめること

| 確かめること | どう確かめるか |
|---|---|
| k3s が 3 台 | `kubectl get nodes` に 3 台とも Ready・役は `control-plane,etcd` |
| 全部が起きている | `kubectl -n sycs get pods -o wide` で、Bot・管理画面・Web・配信・nginx・cloudflared が 2 つずつ別のノードに、Postgres（`sycs-pg-1`・`sycs-pg-2`）が名札 `db` の 2 つのノードに 1 つずつ、バックアップがバックアップのノードに、Valkey・Statuspage への報告が 1 つずつ（どのノードでもよい）、どれも Ready |
| Bot の担当は 1 つ | `kubectl -n sycs exec deploy/postgres-backup -- sh -c 'PGPASSWORD="$(cat /shared/postgres_password)" psql -h postgres -U metal_user -d sycs_runtime -c "SELECT * FROM bot_leader"'` の `holder` が Bot の Pod の 1 つ。その Pod のログ（`kubectl -n sycs logs <Pod>`）に `Bot の担当になりました`、もう 1 つは待っている。Discord で Bot がオンライン |
| 担当が代わる | 担当の Pod を消す（`kubectl -n sycs delete pod <担当の Pod>`）。もう 1 つのログに `前の担当（…）は自分から下りていました` と `Bot の担当になりました` が出て、Bot が 10 秒ほどでオンラインに戻る |
| 画面と API | 外から管理画面にログインできる（セッションが続く。ログインし直さずに開ける）。Web の画面と `/api` が答える。DJAudio に URL を貼ってリンクを開ける |
| ログが表に入り、期限が決めた値 | `kubectl -n sycs exec deploy/postgres-backup -- sh -c 'PGPASSWORD="$(cat /shared/postgres_password)" psql -h postgres -U metal_user -d sycs_runtime -c "SELECT source, count(*), max(time) FROM app_log GROUP BY 1"'` に bot・admin・web・cdn（`max` がいま）。管理画面の Pod の環境に `LOG_DB_RETENTION_DAYS=1460` と `LOG_RETENTION_DAYS=3`（`kubectl -n sycs exec deploy/sycs-voldemort-admin -- env \| grep LOG_`）。翌日、`df -h /` と 2.5 の SQL で、データのノードの増えかたが 2.4 の見積もりに収まる。開発者パネルの「ログ」が読める |
| 監視 | 6. の `url` で `sycs_up` が `bot`・`admin`・`web`・`cdn` とも 1。外から `https://<管理画面のホスト>/metrics` が 403 |
| ノードを 1 つ止める | Postgres の無いノードを `kubectl drain <ノード> --ignore-daemonsets --delete-emptydir-data` で空ける。PDB があるので 2 つの Pod が同時には止まらず、外から使い続けられる。空けたノードの Pod は残りの 2 台へ移る。`kubectl get nodes` は残りの server から答える。済んだら `kubectl uncordon <ノード>` |
| バックアップ | `kubectl -n sycs logs deploy/postgres-backup` に `バックアップを完了した`（起動時の if-stale か、4 時）。`/metrics` の `sycs_backup_status` が 1 |

---

## 8. 戻し方（k8s → compose）

> 下の `postgres-0` は、1 つの Postgres のころの名前です。今は `kubectl -n sycs exec deploy/postgres-backup -- sh -c
> 'PGPASSWORD="$(cat /shared/postgres_password)" pg_dump -h postgres -U metal_user -d "$db" -Fc' > "$db.dump"` のように、
> バックアップの Pod から本体（Service の `postgres`）を読んで写します。PVC `data-postgres-0` は、片付けたのでもう無い（12.4）。

compose のボリュームを残しておけば、compose に戻せます。**k8s で動いた間に書かれたもの（設定の変更・利用者の状態・
相場・DJAudio のリンク・ログ）は、写して戻さないと失われます。** compose の `app_log` の期限は 30 日なので、戻すと
30 日より前のログは次の手入れで落ちます（ファイルには戻らない）。残すなら、戻す前に `app_log` を別に書き出します。

1. k8s の書き込む側を止める: `kubectl -n sycs scale deployment --all --replicas=0`（Postgres は動かしたまま）
2. k8s の DB を写す:
   ```sh
   for db in metal_prices user_state_audit sycs_runtime; do
     kubectl -n sycs exec postgres-0 -- pg_dump -U metal_user -d "$db" -Fc > "$db.dump"
   done
   ```
3. compose の Postgres だけを起こして戻す（[BACKUP.ja.md](BACKUP.ja.md) の 3.1 と同じ `pg_restore --clean --if-exists
   --no-owner --single-transaction`。ダンプは `docker cp` で `postgres-backup` のコンテナへ入れる）
4. トンネルを戻す: Cloudflare の画面の行き先を、ホストの cloudflared の `http://localhost:5001`・`http://localhost:8001`
   に戻して、ホストの cloudflared を起こす（控えの (a) を使っていたなら `kubectl -n sycs delete svc sycs-voldemort-nginx-public`
   でノードの 5001・8001 を空ける）
5. `docker compose up -d`
6. k8s を消す: `kubectl delete -k deploy/k8s/overlays/<使った overlay>`。Postgres のデータの PVC
   （`data-postgres-0`。StatefulSet が作ったもの）は残り、バックアップの PVC（`postgres-backups`）は消えます。
   バックアップを残すなら、先に中身を持ち出す（[BACKUP.ja.md](BACKUP.ja.md)）。データの PVC も要らなくなったら
   `kubectl -n sycs delete pvc data-postgres-0`

---

## 9. 決めたこと・残っていること

**決めたこと（2026-12-01、本人）:**

- **`app_log` はバックアップ（`pg_dump`）に入れない。** VM ごと Proxmox Backup Server がスナップショットを取って
  いて、障害のときの戻しと、古いものを別のストレージへ移すのは、そちらが受け持つ前提。`docker/postgres-backup.sh` が
  `app_log*` の中身を外すのは今のまま
- **`pg_dump` のバックアップの保持は 14 日のまま**（`BACKUP_RETENTION_DAYS` の既定。延ばさない。長く残すのは
  PBS の役目）
- **DB のログは 4 年**（`LOG_DB_RETENTION_DAYS=1460`。2.4）。それより古いものは PBS のスナップショットの側に残る

**区分けが増えたときの読み:** 開発者パネルのログの読みは時刻で絞らないので、毎回すべての日の区分けと索引にロックを
取る（4 年で約 1460 個 × 表と索引）。Postgres のロックの枠（`max_locks_per_transaction` × 接続の数。既定 64）を
`deploy/k8s/base/postgres.yaml` で 256 に広げてある。compose は期限が 30 日なので既定のまま

---

## 10. Portainer の GitOps で更新する

本番の k3s は、Portainer（環境「K3S-本番環境」。Agent で登録）が Git から取ってきて apply します。Portainer の
Kubernetes の Git デプロイは **kustomize を読めず**、1 枚のマニフェストのファイルしか読まないので、CI が
`overlays/prod-tunnel-cluster` を展開したものをブランチ **`deploy/prod`** に置きます。

| | |
|---|---|
| 作るもの | `.github/workflows/ci.yml` の `K8s deploy`（中身は `k8s.yml` の render と `tools/k8s/render-prod.sh`） |
| いつ | main への push で、**Merge gate が通ったあと**（= Rust の publish が、その commit のイメージを GHCR に置いたあと）。merge からおよそ CI 1 回ぶん |
| どこへ | ブランチ `deploy/prod` の `prod-tunnel-cluster.yaml`（main と履歴を分けた、このファイルだけのブランチ。main の保護にも CI の起動にも掛からない） |
| イメージ | 自分たちの 7 つ（Bot・管理画面・Web・配信・nginx・バックアップ・Statuspage への報告）は `:sha-<コミット>`（その commit で publish が置いた名札。変わらない）。postgres・valkey・cloudflared は overlay の固定の版のまま |
| 積まないとき | 中身が前と同じとき。イメージは、中身（層と設定）が前に置いたものと同じなら、前の参照のままにする（文書だけの commit で Pod を入れ替えない）。前に積んだ commit より古い commit の run が遅れて終わったときも積まない |
| 確かめていること | イメージの参照のほかは、overlay をそのまま展開したものと同じ（StatefulSet の `volumeClaimTemplates` のように、作ったあとに変えられないものが違うと apply が落ちる）。参照したイメージが GHCR にある。Secret と ConfigMap の `sycs-site` が入っていない。StatefulSet の `volumeClaimTemplates` に名札 `app.kubernetes.io/part-of` がある（付くかどうかが kustomize の版で違い、k3s の kubectl〔中は 5.8.1〕で作った本番には付いている。CI の 5.8.3 は付けないので `base/postgres.yaml` に書いてある）。kubeconform の形の検査。pull request では、イメージを `:main` にして同じ確かめだけをする（積まない） |

**展開したものに入らないもの:** Secret の `sycs-postgres`・`sycs-app`・`sycs-cloudflared` と、ConfigMap の
`sycs-site`。これまでどおり手で作ります（3.）。Portainer が消すことも上書きすることもありません。

### 10.1 Portainer に登録する

1. Portainer で環境「K3S-本番環境」を選び、**Applications → Create from manifest**
2. Namespace は `sycs`（マニフェストの中にも書いてある）。**Build method** を **Git repository** に
3. Repository URL: `https://github.com/SYCS-Development/SYCS-Voldemort`（公開なので認証は要らない）
4. Repository reference: `refs/heads/deploy/prod`
5. Manifest path: `prod-tunnel-cluster.yaml`
6. **GitOps updates** を入れる。どちらか:
   - **Polling**: 間隔は 5 分ほど（`deploy/prod` は main への merge のたびにしか変わらない）
   - **Webhook**: Portainer が出す URL を、GitHub のリポジトリの Settings → Webhooks に `push` で足す
     （main への push でも呼ばれるが、`deploy/prod` が変わっていなければ Portainer は何もしない）
7. 作ると、Portainer が `kubectl apply` と同じことをします。いまある `kubectl apply -k` で作ったものは、そのまま
   引き継がれます（中身はイメージの参照のほかは同じ。最初の展開でイメージが `:main` から `:sha-<コミット>` に
   変わるので、自分たちの Deployment は 1 度ずつ入れ替わります）

### 10.2 戻す・止める

- **版を戻す:** `deploy/prod` は 1 commit が 1 回の展開です。`git revert` で戻すか、Portainer の画面で
  Repository reference を戻したい commit（`deploy/prod` の履歴の SHA）にします。次に main へ merge すると、
  また新しい展開が積まれます
- **自動の更新を止める:** Portainer の GitOps updates を切る（CI は積み続けるが、apply されない）
- **手で apply する（Portainer を通さない）:** これまでどおり `kubectl apply -k deploy/k8s/overlays/prod-tunnel-cluster`。
  イメージは `:main` に戻るので、Portainer の側を使うなら、そのあと Portainer から 1 度入れ直す

---

## 11. 環境変数を変える（Reloader）

本番の k3s には [Reloader](https://github.com/stakater/Reloader)（stakater/reloader **v1.4.25**）が入っていて、
**ConfigMap か Secret を書き換えると、それを `envFrom` で読んでいる Deployment が自動で入れ替わります**（rolling
restart。2 つ並んでいるものは 1 つずつ入れ替わるので、外からは止まらない）。普段の運用はこうなります:

- **秘密**（トークン・鍵など）は Secret の `sycs-app`、**それ以外のサイトごとの値**は ConfigMap の `sycs-site`
  を、Portainer（環境「K3S-本番環境」→ ConfigMaps & Secrets）で書き換える。それだけで反映される
- リポジトリの既定（`deploy/k8s/base/env/`・`overlays/prod`）を変えたときは、これまでどおり main へ merge する
  （10. の GitOps で入る）

**対象から外しているもの:**

| もの | どう外しているか | なぜ |
|---|---|---|
| Postgres（StatefulSet）・Valkey（Deployment） | オブジェクト自身の `metadata.annotations` に `reloader.stakater.com/auto: "false"`（`deploy/k8s/base/postgres.yaml`・`valkey.yaml`） | どちらも 1 つしかないので、`sycs-site` を変えるたびに入れ替わると、その間 Bot が止まる。値を変えたら、手で入れ替える（`kubectl -n sycs rollout restart statefulset/postgres`・`deployment/valkey`） |
| Secret の `sycs-postgres` | Secret に `reloader.stakater.com/ignore: "true"`（手で作るものなので、リポジトリには無い。作り直したら付け直す） | Postgres がパスワードを読むのは、データを初めて作るときだけ。**この Secret は変えない**（変えても DB のパスワードは変わらず、つながらなくなるだけ） |

**Reloader の入れ方（控え）:** 公式の `deployments/kubernetes/reloader.yaml`（v1.4.25）を、namespace `reloader` に
次の引数で入れてある:

```
--auto-reload-all=true
--reload-strategy=annotations
--namespaces-to-ignore=kube-system,kube-public,kube-node-lease,portainer,reloader
```

`--auto-reload-all=true` なので、注釈の無い Deployment・StatefulSet は全部が対象です。新しく 1 つしかないもの
（入れ替わると止まるもの）を足すときは、上と同じ注釈を付けること。

---

## 12. Postgres を 2 台にする（CloudNativePG）

前の形（1. の表）は Postgres が 1 つだけで、そのノード（k3s-01）か、その下のホスト（pve-01）が止まると全部が止まり、
戻すのは pg_dump か PBS から手で、でした。これを [CloudNativePG](https://cloudnative-pg.io/)（Postgres を k8s で
動かす operator）の **2 台**にします（`deploy/k8s/overlays/prod/postgres-cnpg.yaml`）。

| 項目 | 中身 |
|---|---|
| 台数・置き場 | 本体と複製の 2 つ。名札 `sycs-voldemort/db=true` のノードに 1 つずつ（本番は k3s-01 と k3s-03。バックアップの k3s-02 には置かない） |
| 複製の送り方 | **非同期**。2 台で「複製に届くまで待つ」にすると、複製が止まったときに書き込みも止まるため。本体が急に止まると、最後の数秒の書き込みは失いうる |
| 切り替え | 本体が止まると、複製が自動で本体に上がる（30 秒〜1 分ほど）。Service の `postgres` は本体を指し続ける（名札 `cnpg.io/instanceRole=primary` で選ぶ） |
| アプリ | 今までどおり `POSTGRES_HOST=postgres`・`metal_user`。何も変えない。切り替わると一度接続が切れ、つなぎ直す（Bot の担当・Web の定期の仕事の担当は選び直す） |
| 前の Postgres | StatefulSet の `postgres`・Service の `postgres-legacy`・PVC `data-postgres-0` は、2026-12-21 に片付けた（12.4） |
| compose | 変えない（1 つの postgres のまま） |

### 12.1 入れる前に（本番で一度だけ。PR を merge する前に）

PR を merge すると、GitOps（10.）がすぐに Cluster を apply します。**operator が無いとスタックごと apply に失敗する**
ので、先に 1.〜3. を済ませます。

1. **operator を入れる。** [リリースのページ](https://github.com/cloudnative-pg/cloudnative-pg/releases)で 1.x の
   いちばん新しい安定版を選び、版を決めて入れる（入れた版をこの節に書き足す）。
   **本番に入れた版: v1.30.2**（2026-12-03。`cnpg-1.30.2.yaml` の sha256 `ea4cc355…bc68c`。operator は 1 つで、
   切り替えはこの operator が行う。operator のノードが止まっても DB は動き続け、operator は別のノードで起き直す）:

   ```
   kubectl apply --server-side -f \
     https://github.com/cloudnative-pg/cloudnative-pg/releases/download/v<版>/cnpg-<版>.yaml
   kubectl -n cnpg-system rollout status deploy/cnpg-controller-manager
   kubectl get crd clusters.postgresql.cnpg.io
   ```

2. **Secret `sycs-postgres-app` を作る**（アプリがつなぐ `metal_user` のパスワード。値は今の `sycs-postgres` と同じ。
   画面には出さない）:

   ```
   kubectl -n sycs create secret generic sycs-postgres-app --type=kubernetes.io/basic-auth \
     --from-literal=username=metal_user \
     --from-literal=password="$(kubectl -n sycs get secret sycs-postgres -o jsonpath='{.data.postgres_password}' | base64 -d)"
   kubectl -n sycs annotate secret sycs-postgres-app reloader.stakater.com/ignore=true
   ```

3. **名札を付ける**（本体と複製を置く 2 台）:

   ```
   kubectl label node k3s-01 sycs-voldemort/db=true
   kubectl label node k3s-03 sycs-voldemort/db=true
   ```

   ディスクは足ります（2026-12-03 に測った値: DB は全部で 59MB、各ノードの空きは 24GB ほど）。

4. **資源の持ち主を Portainer だけにする**（2026-12-03 に分かったこと）。sycs の資源の多くは、最初に `kubectl apply`
   （client-side）で作ったので、`metadata.managedFields` に `kubectl-client-side-apply` が持ち主として残っている。
   Portainer は server-side apply（持ち主 `portainer`）なので、**マニフェストから消した項目でも、ほかの持ち主が
   いると消さない**（#132 で Valkey の `nodeSelector` が残ったのはこれ。名札を 1 つずつ持つ map で起きる）。
   Service の `selector` は丸ごと 1 つの値（atomic）なので和にはならないが、ほかの持ち主がいると Portainer の反映が
   衝突するか、丸ごと上書きになる。どちらにしても持ち主を Portainer だけにしておく。
   先に `kubectl-client-side-apply` の持ち主の記録を外す（中身は変わらない。まず 1 つで試す）。手で `kubectl patch`・
   `kubectl edit` した資源は、`kubectl-patch`・`kubectl-edit` の記録も同じように外す:

   ```
   strip() {  # $1 = 資源（例: deploy/valkey）
     i=$(kubectl -n sycs get "$1" --show-managed-fields -o json        | jq '[.metadata.managedFields[].manager] | index("kubectl-client-side-apply")')
     [ "$i" = null ] || kubectl -n sycs patch "$1" --type=json        -p "[{\"op\":\"remove\",\"path\":\"/metadata/managedFields/$i\"}]"
   }
   strip deploy/valkey            # 1 つで試し、--show-managed-fields で portainer だけ（と状態の持ち主）になったか見る
   for r in $(kubectl -n sycs get deploy,sts,svc,cm -o name); do strip "$r"; done
   ```

   外したあと、**持ち主のいない項目は次の反映でも消えない**ので、もうマニフェストに無いもの（#132 で外した Valkey の
   `nodeSelector`）は一度だけ手で消す:

   ```
   kubectl -n sycs patch deploy/valkey --type=json -p '[{"op":"remove","path":"/spec/template/spec/nodeSelector"}]'
   ```

   これより後に作った資源（Portainer が初めから作ったもの）は Portainer だけが持ち主なので、手当ては要らない。

### 12.2 試す（止めない。アプリは前の Postgres のまま）

この節の PR（Cluster を作るだけ。Service の `postgres` は前の Postgres のまま）を merge すると、GitOps が Cluster
`sycs-pg` を作り、1 台目が `postgres-legacy`（前の Postgres）から 3 つの DB を写します（pg_dump。1 分ほど）。続けて
2 台目（複製）ができます。**アプリは前の Postgres につないだまま**なので、止まりません。

1. **できたかを見る:**

   ```
   kubectl -n sycs get cluster sycs-pg
   kubectl -n sycs get pods -l cnpg.io/cluster=sycs-pg -o wide
   ```

   `Cluster in healthy state`・`INSTANCES 2`・`READY 2`、Pod が k3s-01 と k3s-03 に 1 つずつ。import で落ちたら
   `kubectl -n sycs logs -l cnpg.io/cluster=sycs-pg --all-containers --tail=200` で `pg_restore` の誤りを見る。

2. **中身を見比べる**（前と新しいほうで、表ごとの行の数。新しいほうは Service の `sycs-pg-rw` で行ける）:

   ```
   for db in metal_prices sycs_runtime user_state_audit; do
     for host in postgres-legacy sycs-pg-rw; do
       kubectl -n sycs exec deploy/postgres-backup -- sh -c \
         "PGPASSWORD=\$(cat /shared/postgres_password) psql -h $host -U metal_user -d $db -Atc \
         \"select '$host', count(*) from information_schema.tables where table_schema='public'\""
     done
   done
   ```

   表の数が同じこと。表ごとの行の数も、いくつかの表（`metal_prices` の価格の表・`sycs_runtime` の `app_log` など）で
   `select count(*)` を比べる（試した時点のあとに前のほうへ書かれた分だけ、前のほうが多いのは正しい）。

3. **切り替えも試す**（アプリはまだつないでいないので、止まるものは無い）: `kubectl -n sycs delete pod <本体の Pod>`
   で本体を消し、30 秒〜1 分でもう 1 つが本体に上がる（`kubectl -n sycs get cluster sycs-pg` の `PRIMARY` が変わる）。
   消した Pod は複製として戻る。

ここまで通れば、12.3 に進む。通らなければ、`kubectl -n sycs delete cluster sycs-pg`（PVC も消える）で消して直す
（アプリには関係しない）。

### 12.3 切り替える（数分止まる）

Service の `postgres` を新しい本体に向ける PR（kustomization.yaml に Service の `selector` を `cnpg.io/cluster:
sycs-pg`・`cnpg.io/instanceRole: primary` に置き換える patch を足すもの）を用意してから、次の順で行う。12.2 で写した
中身は古くなっているので、**止めている間に写し直す**（DB が小さいので 1 分ほど）。

| 段 | 誰が | すること |
|---|---|---|
| A | DC | GitOps の自動の反映を止める: `kubectl -n portainer patch cronjob sycs-gitops-redeploy -p '{"spec":{"suspend":true}}'`（走っている Job が無いことも） |
| B | 開発 | 切り替えの PR を merge し、deploy/prod がその commit になるのを待つ（アプリは動いたまま） |
| C | DC | 書く側を止める: `kubectl -n sycs scale deploy/sycs-voldemort-bot deploy/sycs-voldemort-admin deploy/sycs-voldemort-web deploy/sycs-voldemort-cdn --replicas=0`（Pod が消えるのを待つ） |
| D | DC | 写し直す: `kubectl -n sycs delete cluster sycs-pg` のあと、反映を 1 回だけ手で: `kubectl -n portainer create job --from=cronjob/sycs-gitops-redeploy cutover-<番号>`（Cluster ができ直して写し、Service の `postgres` が新しい本体を指し、アプリが 2 台に戻る） |
| E | DC | 12.2 の 1.・2.（`sycs-pg-rw` の代わりに `postgres`）と、下の selector の確かめ、Bot・管理画面・`/metrics` の `sycs_up` |
| F | DC | 問題なければ、自動の反映を戻す（`suspend:false`） |

**selector の確かめ（E）:**

```
kubectl -n sycs get svc postgres -o jsonpath='{.spec.selector}'; echo
kubectl -n sycs get endpointslices -l kubernetes.io/service-name=postgres -o wide
```

`{"cnpg.io/cluster":"sycs-pg","cnpg.io/instanceRole":"primary"}` だけで、行き先が本体の Pod 1 つ。違っていたら
（12.1 の 4. の持ち主の問題）、`kubectl -n sycs get svc postgres --show-managed-fields -o yaml` で持ち主を見る。

**D で 5 分たっても `Cluster in healthy state` にならなければ、戻す:** Service の `postgres` の `selector` を手で
`{"app.kubernetes.io/name":"postgres"}` に戻し（`kubectl -n sycs patch svc postgres --type=merge -p
'{"spec":{"selector":{"cnpg.io/cluster":null,"cnpg.io/instanceRole":null,"app.kubernetes.io/name":"postgres"}}}'`）、
アプリが前の Postgres でつながるのを見てから、切り替えの PR を revert する。手で戻すと selector の持ち主に
`kubectl-patch` が入るので、revert が入ったあとで 12.1 の 4. と同じやり方でその記録を外す。

### 12.4 移したあと

**本番は 2026-12-03 15:33〜15:35 に切り替えた**（#136。アプリが止まったのは約 1.5 分。本体 `sycs-pg-1`〔k3s-03〕・
複製 `sycs-pg-2`〔k3s-01〕。前と新の表の数・行の数が一致）。

- **片付け**（2026-12-21 のメンテ。本人が承認）: 前の 1 つの Postgres を消す。マニフェストは、
  `overlays/prod` で base の StatefulSet の `postgres` を外し（base は compose と揃えるために残す）、
  `postgres-cnpg.yaml` から `bootstrap` の `import`・`externalClusters`・Service の `postgres-legacy` を外した
  （前の Postgres が無いと、Cluster を作り直したときの import が落ちるため。作ったあとの Cluster では bootstrap は
  使われないので、今の Cluster は変わらない。作り直しは 12.7 の 3.）。

  **Portainer の反映（10.）は「消す」を伝えない**ので、merge して反映したあと、本番に残ったものを手で消す:

  1. 前の Postgres に誰もつないでいないことを確かめる。アプリは Service の `postgres`（CNPG の本体）につないでいる:
     `kubectl -n sycs get svc postgres -o jsonpath='{.spec.selector}'` が `cnpg.io/cluster: sycs-pg`・
     `cnpg.io/instanceRole: primary`。前の Postgres の中身は 12-03 に写したあと更新されていない（念のための控えは
     PBS のスナップショットにある）
  2. 消す（PVC を消すと、前の Postgres のデータはノードのディスクから消えて戻せない）:

     ```
     kubectl -n sycs delete statefulset postgres
     kubectl -n sycs delete svc postgres-legacy
     kubectl -n sycs delete pvc data-postgres-0
     ```

  3. 名札 `sycs-voldemort/data` を外す（もう使わない）: `kubectl label node <データのノードだったノード> sycs-voldemort/data-`
  4. 確かめる: `kubectl -n sycs get sts,svc,pvc` に `postgres`（StatefulSet）・`postgres-legacy`・`data-postgres-0` が無く、
     Service の `postgres` は残っている。`kubectl -n sycs get cluster sycs-pg` が `Cluster in healthy state`。Bot・管理画面・
     `/metrics` の `sycs_up` が 1

  initdb が作った空の DB `app` は使っていない。消すなら本体で `DROP DATABASE app`（残しても害は無い）

  **本番は 2026-12-21 09:16 JST に消した**（#142 を 664ce4d で反映したあと）。反映で Cluster `sycs-pg` の spec から
  `import` と `externalClusters` が消えた（generation 2。Portainer の apply で消えたので、持ち主の問題は起きなかった）。
  消す前に、Service の `postgres` が本体（`sycs-pg-1`）を指し、`postgres-0` への接続が 0 なのを確かめた。消したのは
  StatefulSet の `postgres`・Service の `postgres-legacy`・PVC `data-postgres-0`（PV ごと）・k3s-01 の名札
  `sycs-voldemort/data`。消したあと、PVC は `postgres-backups`・`sycs-pg-1`・`sycs-pg-2` だけ、Cluster は healthy（2/2）、
  `sycs_up` は 4 つとも 1。前の Postgres の控えは PBS のスナップショット（CT 301、2026-12-20 12:01 UTC）
- **バックアップ**（`postgres-backup`）は、今までどおり Service の `postgres`（本体）から取る。複製から取らないのは、
  取ったあとに結果を `sycs_runtime` の表 `backup_run` へ書くため（複製は読むだけ）。DB は小さい（2026-12-03 に 59MB）
  ので、本体への負荷は気にしなくてよい。バックアップのイメージ（postgres:16-alpine）の pg_dump は、本体と同じか
  新しい minor であること（古いと 12.6 の `pg_attver` と同じことが起きうる）
- **パスワード**: Secret の `sycs-postgres-app` を変えると、operator が `metal_user` のパスワードを変える。アプリが
  読む `sycs-postgres` と同じ値に保つこと（片方だけ変えると、つながらなくなる）
- **版**: 前の Postgres（compose も）とバックアップのイメージを上げるときは、`imageName` も同じか新しい minor に上げる

### 12.5 あわせて（クラスターの DNS）

k3s の CoreDNS は 1 つだけで、k3s-01 に載っています（2026-12-03 に確認）。k3s-01 が止まると、別のノードで起き直す
まで（既定で 5 分あまり）**どのアプリも名前（`postgres` など）を引けません**。2 つにしておきます:

```
kubectl -n kube-system scale deploy/coredns --replicas=2
kubectl -n kube-system get pods -l k8s-app=kube-dns -o wide
```

（2 つが別々のノードに載ること。k3s を起こし直したあとも 2 つのままかを一度確かめる）

### 12.6 1 回目に落ちたこと（2026-12-03）

Service を切り替えると同時に写す形で、14:34 に切り替えた。import が 6 回とも落ちて Cluster が立ち上がらず、
アプリは DB を待ったまま止まった。14:43 に Service を手で前の Postgres に戻し、14:44 に復旧（約 10 分止まった。
データは失っていない）。#133 は #134 で revert した。原因は 2 つ:

1. `ERROR: unrecognized parameter "pg_attver"` — 前の Postgres（16.16）の列の `attoptions` には内部の属性
   `pg_attver` が付く（PostgreSQL 16 の文書の pg_attribute。「pg_ で始まる内部の属性は DDL では設定できない」）。
   import はイメージの中の pg_dump（`postgresql:16` は 16.15）で取るので、古い pg_dump がそれを普通の
   `ALTER COLUMN … SET (…)` として書き出し、復元で落ちた。16.16 の pg_dump は書き出さない（DC で確かめた）。
   → イメージを 16.16 に digest で固定した
2. `ERROR: role "metal_user" does not exist` — import の `roles` に書いても、前の DB を作ったスーパーユーザーの
   `metal_user` は作られず、DB の持ち主の付け替えで落ちた。→ initdb の `owner` で先に作るようにした

ほかに分かったこと: Portainer は server-side apply なので、`kubectl apply`（client-side）や `kubectl patch` で
書いた項目の持ち主が残ると、マニフェストから消しても消えない（12.1 の 4.）。また、写すのと切り替えるのを同時に
すると、写しが落ちたときにアプリが止まる。今は 12.2（止めずに試す）と 12.3（切り替える）に分けた。

### 12.7 戻す（2 台になってから）

止まり方ごとに、何が起きて、人が何をするかです。

1. **1 台（本体か複製）か、そのノード・ホストが止まった**: 人は何もしなくてよい。本体が止まれば複製が本体に上がる
   （本番で試して、入れ替わりまで約 2 秒、2 台が揃うまで約 13 秒。2026-12-03）。止まったほうが戻れば、複製として
   追いつく。止まっている間は 1 台で動く（その間にもう 1 台も止まると、DB が止まる）。
2. **1 台のディスク（ノード）が戻らない**: 消えたほうの Pod と PVC を消すと、operator が作り直して本体から写す。
   作り直す先は名札 `sycs-voldemort/db=true` のノードなので、残りのノードに付けてから消す:

   ```
   kubectl label node k3s-02 sycs-voldemort/db=true          # 例: k3s-01 が戻らないとき、代わりに k3s-02
   kubectl -n sycs get pods,pvc -l cnpg.io/cluster=sycs-pg -o wide
   kubectl -n sycs delete pvc <消えたほうの PVC> && kubectl -n sycs delete pod <消えたほうの Pod>
   ```

   名札を付けた k3s-02 にはバックアップ（`postgres-backup`）もいるので、ディスクの空きを見ること（2.4）。
3. **2 台とも失った・中身を前の状態に戻したい**（誤って消した、など）: 毎日のダンプ（バックアップのノードの PVC
   `postgres-backups`）から戻す。手順は [BACKUP.ja.md](BACKUP.ja.md) の 3.1 で、`docker compose` を次のように読み替える:
   - 書く側を止める: `kubectl -n sycs scale deploy/sycs-voldemort-bot deploy/sycs-voldemort-admin
     deploy/sycs-voldemort-web deploy/sycs-voldemort-cdn --replicas=0`
   - 戻す: `kubectl -n sycs exec deploy/postgres-backup -- sh -c '…'`（中身は 3.1 と同じ。`-h postgres` は本体を指す）
   - 2 台とも失って Cluster から作り直すときは、先に `kubectl -n sycs delete cluster sycs-pg` → 反映で作り直す
     （片付けの前は前の Postgres から import される。片付けのあとは空の DB ができる）→ 3 つの DB を
     `createdb` してから 3.1 で戻す
4. **戻せるかの確かめ**（復元のリハーサル。BACKUP.ja.md の 4. を k8s で）: 最新のダンプを、使い捨ての DB
   `restore_test` へ戻して行の数を比べ、消す。本番の DB には触らない（本体に `restore_test` を作って消すだけ）:

   ```
   kubectl -n sycs exec deploy/postgres-backup -- sh -c '
     set -eu
     export PGPASSWORD="$(cat /shared/postgres_password)"
     for db in metal_prices sycs_runtime user_state_audit; do
       LATEST="$(ls -t /backups/$db-*.dump | head -n 1)"
       echo "== $db: $LATEST"
       dropdb -h postgres -U metal_user --if-exists restore_test
       createdb -h postgres -U metal_user restore_test
       pg_restore -h postgres -U metal_user -d restore_test --no-owner "$LATEST"
       for d in "$db" restore_test; do
         psql -h postgres -U metal_user -d "$d" -Atc "select '"'"'$d'"'"', count(*) from information_schema.tables where table_schema='"'"'public'"'"'"
       done
     done
     dropdb -h postgres -U metal_user --if-exists restore_test'
   ```

   ダンプは毎日 4 時（JST）に取る。ダンプを取った時刻のあとに増えた行のぶんだけ、本番が多いのは正しい。
