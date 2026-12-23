"""k8s（k3s）のマニフェスト（deploy/k8s/）が、docker-compose.yml と噛み合っていることのテスト。

compose（いまの本番）と k8s は、同じイメージを同じ環境変数で動かす。片方にだけ環境変数を足したり既定を変えたり
すると、k8s へ移した日に黙って振る舞いが変わる。その噛み合わせと、守り（読み取り専用の root・権限・上限）・
秘密がリポジトリに無いこと・信じる帯域に外が無いことを、文字のまま読んで確かめる（kubectl も YAML の部品も
使わない。標準ライブラリだけ）。k8s の形そのもの（項目の名前と型）は、CI の K8s（kubeconform）が見る。
"""

import ipaddress
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
COMPOSE = ROOT / "docker-compose.yml"
K8S = ROOT / "deploy" / "k8s"
BASE = K8S / "base"
PROD = K8S / "overlays" / "prod"
DOC = ROOT / "docs" / "K8S.ja.md"

# compose のサービス → base の名前（env/<名前>.env と <名前>.yaml）。
SERVICES = {
    "postgres": "postgres",
    "valkey": "valkey",
    "postgres-backup": "postgres-backup",
    "sycs-voldemort": "bot",
    "sycs-voldemort-admin": "admin",
    "sycs-voldemort-web": "web",
    "sycs-voldemort-cdn": "cdn",
    "sycs-voldemort-nginx": "nginx",
    "statuspage-report": "statuspage-report",
}
# compose にあって、k8s では別の形にしたもの。
REPLACED = {
    "postgres-secret-init": "Secret の sycs-postgres（kubectl create secret）",
    "postgres-user-state-init": "initContainer の ensure-databases（base/postgres/ensure-databases.sh）",
}

# k8s でわざと compose と違う値にしたもの（理由は env/ のファイルの注釈）。
CLUSTER = "sycs.svc.cluster.local"
CHANGED = {
    ("nginx", "SYCS_ADMIN_UPSTREAM"): f"sycs-voldemort-admin.{CLUSTER}:5001",
    ("nginx", "SYCS_WEB_UPSTREAM"): f"sycs-voldemort-web.{CLUSTER}:8000",
    ("nginx", "SYCS_CDN_UPSTREAM"): f"sycs-voldemort-cdn.{CLUSTER}:5002",
    ("postgres-backup", "BACKUP_FILES"): "false",
}
# k8s にだけあるもの。
ADDED = {
    ("postgres", "PGDATA"): "/var/lib/postgresql/data/pgdata",
    ("nginx", "SYCS_RESOLVER"): "auto",
    ("nginx", "SYCS_WORKER_PROCESSES"): "2",
    ("nginx", "SYCS_HEALTH_PORT"): "8081",
    ("statuspage-report", "STATUSPAGE_METRICS_URL"): f"http://sycs-voldemort-admin.{CLUSTER}:5001/metrics",
    ("statuspage-report", "STATUSPAGE_ADMIN_URL"): f"http://sycs-voldemort-nginx.{CLUSTER}:5001/admin/login",
    ("statuspage-report", "STATUSPAGE_WEB_URL"): f"http://sycs-voldemort-nginx.{CLUSTER}:8000/health",
}
# compose では既定（空）があるが、秘密として Secret から渡すもの。
SECRET_WITH_DEFAULT = {"STATUSPAGE_API_KEY"}

# overlays/prod が足す Pod の帯域（k3s の既定の --cluster-cidr）。
POD_CIDR = "10.42.0.0/16"
POD_CIDR_OVERRIDES = {
    "admin": ("TRUSTED_PROXY_CIDRS", "METRICS_ALLOWED_CIDRS"),
    "web": ("TRUSTED_PROXY_CIDRS",),
    "cdn": ("TRUSTED_PROXY_CIDRS",),
}

# 2 つ以上並べ、別のノードへ分けるもの。
SPREAD = ("bot", "admin", "web", "cdn", "nginx")
# DB を作る initContainer を付けるもの（compose で postgres-user-state-init か postgres の healthy を待っていたもの）。
WAITS_FOR_DATABASES = ("bot", "admin", "web", "postgres-backup")
# Postgres のパスワードのファイルを読むもの。
READS_PASSWORD = ("postgres", "postgres-backup", "bot", "admin", "web", "cdn", "statuspage-report")


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def compose_services() -> dict[str, str]:
    """compose のサービスの名前と、その文（次のサービスか volumes: の手前まで）。"""
    text = read(COMPOSE).split("\nvolumes:\n", 1)[0]
    found = list(re.finditer(r"^  ([a-z][a-z0-9-]*):\n", text, re.MULTILINE))
    result = {}
    for index, match in enumerate(found):
        end = found[index + 1].start() if index + 1 < len(found) else len(text)
        result[match.group(1)] = text[match.end() : end]
    return result


def compose_env(service: str) -> tuple[dict[str, str], set[str]]:
    """compose のサービスの環境変数（名前 → 既定）と、既定の無い ${…}（秘密）の名前。"""
    body = compose_services()[service]
    values: dict[str, str] = {}
    secrets: set[str] = set()
    for name, value in re.findall(r"^      - ([A-Z][A-Z0-9_]*)=(.*)$", body, re.MULTILINE):
        reference = re.fullmatch(r"\$\{[A-Z_]+(?::-(.*))?\}", value)
        if reference and reference.group(1) is None:
            secrets.add(name)
        elif name in SECRET_WITH_DEFAULT:
            secrets.add(name)
        else:
            values[name] = reference.group(1) if reference else value
    return values, secrets


def env_file(short: str) -> dict[str, str]:
    """base/env/<名前>.env（# の行は注釈）。"""
    result: dict[str, str] = {}
    for line in read(BASE / "env" / f"{short}.env").splitlines():
        if not line.strip() or line.startswith("#"):
            continue
        name, value = line.split("=", 1)
        assert name not in result, f"{short}.env: {name} が 2 回"
        result[name] = value
    return result


def manifest(short: str) -> str:
    return read(BASE / f"{short}.yaml")


def all_manifests() -> dict[str, str]:
    """deploy/k8s の下の YAML（kustomization を含む）。"""
    return {path.relative_to(K8S).as_posix(): read(path) for path in sorted(K8S.rglob("*.yaml"))}


def secret_refs(text: str) -> dict[str, tuple[str, str]]:
    """環境変数の名前 → (Secret の名前, キー)。"""
    pattern = (
        r"- name: ([A-Z][A-Z0-9_]*)\n\s+valueFrom:\n\s+secretKeyRef:\n"
        r"\s+name: ([a-z0-9-]+)\n\s+key: ([A-Za-z0-9_]+)\n"
    )
    return {name: (secret, key) for name, secret, key in re.findall(pattern, text)}


def cidr_settings() -> list[tuple[str, str]]:
    """どこかに書いた TRUSTED_PROXY_CIDRS・METRICS_ALLOWED_CIDRS の値（どこに、値）。"""
    found = []
    for path in sorted(K8S.rglob("*")):
        if path.suffix not in (".env", ".yaml"):
            continue
        for value in re.findall(r"(?:TRUSTED_PROXY_CIDRS|METRICS_ALLOWED_CIDRS)=([^\"\n]+)", read(path)):
            found.append((path.relative_to(K8S).as_posix(), value))
    return found


class ComposeParityTests(unittest.TestCase):
    """compose と同じものを、同じ設定で動かすこと。"""

    def test_every_compose_service_has_a_place(self):
        """compose のサービスは全部、k8s のどれかか、置き換えた先がある（compose にだけ足したものを見逃さない）。"""
        self.assertEqual(set(compose_services()), set(SERVICES) | set(REPLACED))
        for short in SERVICES.values():
            self.assertTrue((BASE / f"{short}.yaml").is_file(), short)
            self.assertTrue((BASE / "env" / f"{short}.env").is_file(), short)

    def test_environment_matches_compose(self):
        """env/ のファイルは、compose の環境変数と同じ名前・同じ既定（違えてよいのは CHANGED と ADDED だけ）。"""
        for service, short in SERVICES.items():
            values, _ = compose_env(service)
            expected = dict(values)
            for (owner, name), value in CHANGED.items():
                if owner == short:
                    self.assertIn(name, expected, f"{short}: compose に {name} が無い（CHANGED を直す）")
                    expected[name] = value
            for (owner, name), value in ADDED.items():
                if owner == short:
                    self.assertNotIn(name, expected, f"{short}: compose にも {name} がある（ADDED から外す）")
                    expected[name] = value
            with self.subTest(service):
                self.assertEqual(env_file(short), expected)

    def test_secrets_come_from_the_app_secret(self):
        """compose で既定の無い ${…} だったもの（秘密）は、Secret の sycs-app から同じ名前で渡す。"""
        for service, short in SERVICES.items():
            _, secrets = compose_env(service)
            refs = secret_refs(manifest(short))
            with self.subTest(service):
                self.assertEqual(set(refs), secrets)
                for name, (secret, key) in refs.items():
                    self.assertEqual((secret, key), ("sycs-app", name))
                # 秘密は ConfigMap（env/）に入れない。
                self.assertFalse(secrets & set(env_file(short)))

    def test_images_match_compose(self):
        """イメージは compose と同じ名前と名札（自分たちのものは、環境変数で差し替える前の既定）。"""
        for service, short in SERVICES.items():
            line = re.search(r"^    image: (.+)$", compose_services()[service], re.MULTILINE)
            assert line is not None
            image = re.sub(r"^\$\{[A-Z_]+:-(.+)\}$", r"\1", line.group(1))
            images = re.findall(r"^\s+image: (\S+)$", manifest(short), re.MULTILINE)
            with self.subTest(service):
                # initContainer（DB を作る）は、compose の init と同じ postgres のイメージ。
                self.assertEqual(set(images) - {"postgres:16-alpine"}, {image} - {"postgres:16-alpine"})
                if image.startswith("ghcr.io/"):
                    self.assertIn("imagePullPolicy: Always", manifest(short))

    def test_prod_pins_every_image_of_ours(self):
        """overlays/prod の images が、自分たちのイメージを全部挙げている（版を決め打ちにする所が 1 つ）。"""
        ours = set(re.findall(r"image: (ghcr\.io/[a-z0-9/-]+):main$", "\n".join(all_manifests().values()), re.M))
        pattern = r"^  - name: (ghcr\.io/\S+)\n    newTag: main$"
        pinned = set(re.findall(pattern, read(PROD / "kustomization.yaml"), re.M))
        self.assertEqual(len(ours), 7)
        self.assertEqual(pinned, ours)

    def test_the_database_script_matches_the_compose_init(self):
        """DB を作るスクリプトは、compose の postgres-user-state-init と同じ DB を、同じ確かめ方で作る。"""
        init = compose_services()["postgres-user-state-init"]
        script = read(BASE / "postgres" / "ensure-databases.sh")
        for line in (
            'USER_STATE_DB="${USER_STATE_POSTGRES_DB:-user_state_audit}"',
            'RUNTIME_DB="${RUNTIME_POSTGRES_DB:-sycs_runtime}"',
            "''|*[!A-Za-z0-9_]*)",
        ):
            self.assertIn(line, init)
            self.assertIn(line.replace("''|", "'' | "), script)
        self.assertIn("SELECT 1 FROM pg_database WHERE datname='$1'", script)
        self.assertIn('CREATE DATABASE \\"$DB_NAME\\"', script)
        for short in WAITS_FOR_DATABASES:
            text = manifest(short)
            with self.subTest(short):
                self.assertIn('command: ["sh", "/sycs/ensure-databases.sh"]', text)
                self.assertIn("name: sycs-postgres-init", text)

    def test_base_lists_every_file(self):
        """base の kustomization が、base の YAML を全部挙げている（書いたのに apply されないものを作らない）。"""
        kustomization = read(BASE / "kustomization.yaml")
        listed = set(re.findall(r"^  - ([a-z-]+\.yaml)$", kustomization, re.MULTILINE))
        files = {path.name for path in BASE.glob("*.yaml")} - {"kustomization.yaml"}
        self.assertEqual(listed, files)
        for short in SERVICES.values():
            self.assertIn(f"  - name: sycs-{short}-env\n    envs: [env/{short}.env]\n", kustomization)


class HardeningTests(unittest.TestCase):
    """compose と同じ守り（読み取り専用・特権を上げない・権限を落とす・上限）が、どのコンテナにもあること。"""

    def test_every_container_is_locked_down(self):
        """コンテナの数だけ、読み取り専用の root・特権を上げない・権限を全部落とす・メモリの上限がある。"""
        for name, text in all_manifests().items():
            containers = len(re.findall(r"^\s+image: ", text, re.MULTILINE))
            if not containers:
                continue
            with self.subTest(name):
                self.assertEqual(text.count("readOnlyRootFilesystem: true"), containers)
                self.assertEqual(text.count("allowPrivilegeEscalation: false"), containers)
                self.assertEqual(text.count('drop: ["ALL"]'), containers)
                self.assertEqual(len(re.findall(r"limits:\n\s+memory: \d+[MG]i\n", text)), containers)
                self.assertEqual(len(re.findall(r"requests:\n\s+cpu: \d+m\n\s+memory: \d+Mi\n", text)), containers)
                for forbidden in ("privileged: true", "hostNetwork", "hostPID", "hostPath", "hostPort"):
                    self.assertNotIn(forbidden, text)

    def test_pods_do_not_get_api_tokens_or_service_links(self):
        """Pod は k8s の API の鍵を持たず、Service の名前から作る環境変数（POSTGRES_PORT=tcp://…）も受けない。"""
        for name, text in all_manifests().items():
            pods = len(re.findall(r"^kind: (?:Deployment|StatefulSet)$", text, re.MULTILINE))
            with self.subTest(name):
                self.assertEqual(text.count("automountServiceAccountToken: false"), pods)
                self.assertEqual(text.count("enableServiceLinks: false"), pods)
                self.assertEqual(text.count("type: RuntimeDefault"), pods)

    def test_tmp_is_writable_and_bot_tmp_is_on_disk(self):
        """どのコンテナも /tmp だけは書ける。Bot の /tmp はディスク（yt-dlp が書き出して実行する。MP3 も置く）。"""
        for short in SERVICES.values():
            self.assertIn("mountPath: /tmp\n", manifest(short), short)
        bot = manifest("bot")
        tmp = re.search(r"^        - name: tmp\n          emptyDir:\n((?:            .*\n)+)", bot, re.MULTILINE)
        assert tmp is not None
        self.assertNotIn("medium", tmp.group(1))

    def test_password_file_is_the_postgres_secret(self):
        """パスワードは Secret の sycs-postgres を compose と同じ /shared/postgres_password に 1 ファイルだけ付ける。"""
        mount = (
            "- name: postgres-password\n"
            r"\s+mountPath: /shared/postgres_password\n"
            r"\s+subPath: postgres_password\n"
            r"\s+readOnly: true\n"
        )
        for short in READS_PASSWORD:
            text = manifest(short)
            with self.subTest(short):
                self.assertEqual(env_file(short)["POSTGRES_PASSWORD_FILE"], "/shared/postgres_password")
                self.assertRegex(text, mount)
                self.assertIn("secretName: sycs-postgres\n", text)


class SecretTests(unittest.TestCase):
    """秘密の値はリポジトリに入れない。"""

    def test_no_secret_objects_or_generators(self):
        """Secret は kubectl create secret で作る（docs/K8S.ja.md）。リポジトリには Secret も、その元も無い。"""
        for name, text in all_manifests().items():
            with self.subTest(name):
                self.assertNotRegex(text, r"(?m)^kind: Secret$")
                self.assertNotIn("secretGenerator", text)
                self.assertNotIn("stringData", text)
        for path in K8S.rglob("*"):
            self.assertNotIn(path.suffix, (".pem", ".key", ".crt"), path)
            self.assertFalse(path.name.startswith(".env"), path)

    def test_secrets_named_in_the_doc(self):
        """手順書が、作る Secret の名前とキーを全部挙げている（値は書かない）。"""
        doc = read(DOC)
        keys = set()
        for short in SERVICES.values():
            keys |= {key for secret, key in secret_refs(manifest(short)).values() if secret == "sycs-app"}
        self.assertEqual(len(keys), 13)
        for key in sorted(keys):
            self.assertIn(f"--from-literal={key}=", doc)
        self.assertIn("kubectl -n sycs create secret generic sycs-postgres", doc)
        self.assertIn("--from-file=postgres_password=", doc)
        self.assertIn("kubectl -n sycs create secret generic sycs-cloudflared", doc)


class NetworkTests(unittest.TestCase):
    """信じる帯域・上流の名前・外への出し方。"""

    def test_trusted_ranges_are_never_outside(self):
        """信じるプロキシと /metrics の帯域は、私用かループバックだけ（外の帯域を入れると、なりすませる）。"""
        settings = cidr_settings()
        self.assertGreaterEqual(len(settings), 7)
        for where, value in settings:
            for item in value.split(","):
                network = ipaddress.ip_network(item.strip())
                with self.subTest(where=where, cidr=item):
                    self.assertTrue(network.is_private or network.is_loopback)
                    self.assertGreaterEqual(network.prefixlen, 8 if network.version == 4 else 64)

    def test_prod_adds_the_pod_range(self):
        """overlays/prod は、compose の値に Pod の帯域（10.42.0.0/16）だけを足す。"""
        text = read(PROD / "kustomization.yaml")
        for short, names in POD_CIDR_OVERRIDES.items():
            pattern = rf"  - name: sycs-{short}-env\n    behavior: merge\n    literals:\n((?:      .*\n)+)"
            block = re.search(pattern, text)
            assert block is not None, short
            for name in names:
                found = re.search(rf'"{name}=([^"]+)"', block.group(1))
                assert found is not None, (short, name)
                with self.subTest(short=short, name=name):
                    self.assertEqual(found.group(1), f"{env_file(short)[name]},{POD_CIDR}")

    def test_nginx_reaches_upstreams_by_fqdn(self):
        """nginx はクラスターの DNS（auto）で、上流を FQDN で引く。probe は死活の口、止めるときは 5 秒待つ。"""
        env = env_file("nginx")
        self.assertEqual(env["SYCS_RESOLVER"], "auto")
        for name in ("SYCS_ADMIN_UPSTREAM", "SYCS_WEB_UPSTREAM", "SYCS_CDN_UPSTREAM"):
            self.assertRegex(env[name], rf"^sycs-voldemort-[a-z]+\.{re.escape(CLUSTER)}:\d+$")
            service = env[name].split(".", 1)[0]
            port = env[name].rsplit(":", 1)[1]
            short = service.removeprefix("sycs-voldemort-")
            self.assertIn(f"  name: {service}\n", manifest(short))
            self.assertIn(f"containerPort: {port}\n", manifest(short))
        nginx = manifest("nginx")
        self.assertIn(f"containerPort: {env['SYCS_HEALTH_PORT']}\n", nginx)
        self.assertEqual(nginx.count("path: /_nginx_health\n"), 2)
        self.assertIn('command: ["sleep", "5"]', nginx)
        self.assertNotIn("kind: Ingress", "\n".join(all_manifests().values()))

    def test_both_tunnel_shapes_build_on_prod(self):
        """トンネルの 2 つの形（ホストの cloudflared・クラスターの中の cloudflared）が、どちらも prod の上に組める。"""
        for shape in ("host", "cluster"):
            text = read(K8S / "overlays" / f"prod-tunnel-{shape}" / "kustomization.yaml")
            with self.subTest(shape):
                self.assertIn("resources:\n  - ../prod\n", text)
                self.assertIn(f"components:\n  - ../../components/tunnel-{shape}\n", text)
                self.assertIn("namespace: sycs\n", text)
        public = read(K8S / "components" / "tunnel-host" / "nginx-public.yaml")
        self.assertIn("type: LoadBalancer", public)
        self.assertRegex(public, r"port: 5001\n\s+targetPort: admin\n")
        self.assertRegex(public, r"port: 8001\n\s+targetPort: web\n")
        cloudflared = read(K8S / "components" / "tunnel-cluster" / "cloudflared.yaml")
        self.assertIn("replicas: 2", cloudflared)
        self.assertEqual(secret_refs(cloudflared), {"TUNNEL_TOKEN": ("sycs-cloudflared", "token")})
        self.assertRegex(cloudflared, r"image: cloudflare/cloudflared:\d{4}\.\d+\.\d+\n")


class RolloutTests(unittest.TestCase):
    """並べ方と入れ替え方。"""

    def test_singletons_are_replaced_not_doubled(self):
        """Statuspage への報告とバックアップは 1 つだけで、古いものを止めてから起こす（2 つあると二重に送る・取る）。"""
        for short in ("statuspage-report", "postgres-backup"):
            text = manifest(short)
            with self.subTest(short):
                self.assertIn("  replicas: 1\n", text)
                self.assertIn("  strategy:\n    type: Recreate\n", text)
        self.assertIn("  replicas: 1\n", manifest("postgres"))
        self.assertIn("  replicas: 1\n", manifest("valkey"))

    def test_spread_services_have_two_pods_on_different_nodes(self):
        """並べるものは 2 つ、別のノードへ（preferred）。ノードを止めるときに全部は止めない（PDB）。"""
        for short in SPREAD:
            text = manifest(short)
            with self.subTest(short):
                self.assertIn("  replicas: 2\n", text)
                self.assertIn("preferredDuringSchedulingIgnoredDuringExecution", text)
                self.assertIn("topologyKey: kubernetes.io/hostname", text)
                self.assertIn("kind: PodDisruptionBudget\n", text)
                self.assertIn("  minAvailable: 1\n", text)
                self.assertIn("      maxSurge: 1\n      maxUnavailable: 0\n", text)

    def test_old_revisions_are_not_hoarded(self):
        """Deployment・StatefulSet は古い版を 2 つまでしか残さない（古いものは消したイメージを指すことがある）。"""
        for name, text in all_manifests().items():
            controllers = len(re.findall(r"^kind: (?:Deployment|StatefulSet)$", text, re.MULTILINE))
            with self.subTest(name):
                self.assertEqual(text.count("\n  revisionHistoryLimit: 2\n"), controllers)

    def test_bot_has_time_to_step_down(self):
        """Bot の猶予は、compose の docker stop（10 秒）より長く、担当の待ち（BOT_LEADER_GRACE_SECONDS）より短い。"""
        grace = re.search(r"terminationGracePeriodSeconds: (\d+)\n", manifest("bot"))
        assert grace is not None
        seconds = int(grace.group(1))
        self.assertGreater(seconds, 10)
        self.assertLess(seconds, int(env_file("bot")["BOT_LEADER_GRACE_SECONDS"]))
        self.assertEqual(env_file("bot")["BOT_LEADER_ELECTION"], "true")

    def test_data_services_are_pinned_to_one_node(self):
        """バックアップは名札 backup のノードに置く（切り替えない）。Valkey は固定しない。

        本番の Postgres は CloudNativePG の 2 台（名札 db）で、base の 1 つの Postgres（StatefulSet）は本番では作らない
        （2026-12-21 に片付けた。名札 data はもう使わない）。
        """
        text = read(PROD / "kustomization.yaml")
        self.assertNotIn("(postgres|valkey)", text)
        pattern = (
            r"      group: apps\n      name: postgres-backup\n    patch: \|-\n      - op: add\n"
            r"        path: /spec/template/spec/nodeSelector\n        value:\n"
            r'          sycs-voldemort/backup: "true"\n'
        )
        self.assertRegex(text, pattern)
        self.assertEqual(text.count("sycs-voldemort/data: "), 0)
        self.assertEqual(text.count("sycs-voldemort/backup: "), 1)
        doc = read(DOC)
        self.assertIn("kubectl label node <バックアップのノード> sycs-voldemort/backup=true\n", doc)
        self.assertIn("storageClassName: local-path", manifest("postgres-backup"))

    def test_the_single_postgres_is_left_out_of_production(self):
        """base の 1 つの Postgres（StatefulSet。compose と揃えるために base に残す）は、本番の overlay で外す。"""
        text = read(PROD / "kustomization.yaml")
        self.assertIn(
            "  - target:\n      group: apps\n      kind: StatefulSet\n      name: postgres\n    patch: |-\n"
            "      $patch: delete\n      apiVersion: apps/v1\n      kind: StatefulSet\n      metadata:\n"
            "        name: postgres\n",
            text,
        )
        # 外したものへの patch（置き場の名札・PVC の大きさ）は残さない。
        self.assertNotIn("/spec/volumeClaimTemplates/0/spec/resources/requests/storage", text)
        self.assertIn("kind: StatefulSet\nmetadata:\n  name: postgres\n", read(BASE / "postgres.yaml"))
        # 本番に残ったものを手で消す手順が、手順書にある（Portainer の反映は「消す」を伝えない）。
        doc = read(DOC)
        for want in (
            "kubectl -n sycs delete statefulset postgres\n",
            "kubectl -n sycs delete svc postgres-legacy\n",
            "kubectl -n sycs delete pvc data-postgres-0\n",
        ):
            with self.subTest(want=want):
                self.assertIn(want, doc)

    def test_postgres_runs_as_two_instances_with_failover(self):
        """本番の Postgres は CloudNativePG の 2 台（別々のノード・非同期）。アプリの postgres は本体を指す。"""
        text = read(PROD / "postgres-cnpg.yaml")
        for want in (
            "kind: Cluster\nmetadata:\n  name: sycs-pg\n",
            "  instances: 2\n",
            # 前の Postgres（16.16）と同じ minor を digest で固定（古い pg_dump は pg_attver を書き出して落ちる）。
            "  imageName: ghcr.io/cloudnative-pg/postgresql:16.16-standard-bookworm@sha256:",
            # metal_user は initdb で先に作る（import の roles では作られなかった）。
            "      database: app\n      owner: metal_user\n      secret:\n        name: sycs-postgres-app\n",
            "    enablePodAntiAffinity: true\n    podAntiAffinityType: required\n",
            '    nodeSelector:\n      sycs-voldemort/db: "true"\n',
            "    storageClass: local-path\n",
            "      - name: metal_user\n        ensure: present\n        login: true\n        superuser: true\n",
            "          name: sycs-postgres-app\n",
        ):
            with self.subTest(want=want):
                self.assertIn(want, text)
        # 同期の複製（2 台で待つと、複製が止まったら書き込みも止まる）にしない。
        self.assertNotIn("minSyncReplicas", text)
        self.assertNotIn("synchronous", text)
        # 前の Postgres から写す import と、前の Postgres への道は、片付けたので無い（2026-12-21。12.4）。
        for gone in ("      import:\n", "  externalClusters:\n", "postgres-legacy\n"):
            with self.subTest(gone=gone):
                self.assertNotIn(gone, text)
        kust = read(PROD / "kustomization.yaml")
        self.assertIn("  - postgres-cnpg.yaml\n", kust)
        # Service の postgres は本体を指す（selector を丸ごと置き換える。docs/K8S.ja.md の 12.3）。
        self.assertIn(
            "      kind: Service\n      name: postgres\n    patch: |-\n"
            "      - op: replace\n        path: /spec/selector\n"
            "        value:\n          cnpg.io/cluster: sycs-pg\n          cnpg.io/instanceRole: primary\n",
            kust,
        )
        # 手順書に、入れる前の 3 つ（operator・Secret・名札）と、移し方・戻し方がある。
        doc = read(DOC)
        for want in (
            "## 12. Postgres を 2 台にする",
            "sycs-postgres-app",
            "sycs-voldemort/db=true",
            "postgres-legacy",
            "pg_attver",
            "### 12.2 試す",
            "### 12.3 切り替える",
        ):
            with self.subTest(doc=want):
                self.assertIn(want, doc)
        # CI は Cluster（CRD）だけを形の確かめから外す。
        self.assertEqual(read(ROOT / ".github/workflows/k8s.yml").count("-skip Cluster"), 2)

    def test_single_movable_pods_leave_a_dead_node_in_30_seconds(self):
        """1 つしかなく、どのノードでも動けるもの（Valkey・warp-proxy・Statuspage への報告）は 30 秒で移る。

        既定（300 秒）のままだと、ノードが止まってから 5 分あまり Valkey が無く、Web の回数の制限や心拍が止まる。
        """
        text = read(PROD / "kustomization.yaml")
        block = (
            "      kind: Deployment\n      name: (valkey|warp-proxy|statuspage-report)\n    patch: |-\n"
            "      - op: add\n        path: /spec/template/spec/tolerations\n        value:\n"
        )
        self.assertIn(block, text)
        after = text.split(block, 1)[1].split("  - target:", 1)[0]
        for key in ("node.kubernetes.io/not-ready", "node.kubernetes.io/unreachable"):
            with self.subTest(key):
                self.assertIn(
                    f"          - key: {key}\n            operator: Exists\n            effect: NoExecute\n"
                    "            tolerationSeconds: 30\n",
                    after,
                )
        # 固定する（PVC がノードのディスクにある）ものには付けない。移っても動けない。
        moved = (
            r"name: \([^)]*postgres[^)]*\)\n    patch: \|-\n"
            r"      - op: add\n        path: /spec/template/spec/tolerations"
        )
        self.assertNotRegex(text, moved)

    def test_doc_builds_three_servers_and_the_cluster_tunnel(self):
        """手順書は 3 台とも server（1 台目は --cluster-init）で立て、トンネルはクラスターの中（決めた形）。"""
        doc = read(DOC)
        self.assertEqual(doc.count("  --cluster-init \\\n"), 1)
        self.assertIn("  --server https://<1 台目の IP>:6443 \\\n", doc)
        self.assertEqual(doc.count("  --disable traefik \\\n"), 2)
        self.assertIn("kubectl apply -k deploy/k8s/overlays/prod-tunnel-cluster\n", doc)


def prod_literals(short: str) -> dict[str, str]:
    """overlays/prod が sycs-<名前>-env に足す（上書きする）値。"""
    pattern = rf"  - name: sycs-{short}-env\n    behavior: merge\n    literals:\n((?:      .*\n)+)"
    block = re.search(pattern, read(PROD / "kustomization.yaml"))
    if block is None:
        return {}
    return dict(re.findall(r'^      - "([A-Z][A-Z0-9_]*)=([^"]*)"$', block.group(1), re.MULTILINE))


def prod_storage(target: str) -> str:
    """overlays/prod が、名前 target の PVC（StatefulSet なら volumeClaimTemplates）に入れる大きさ。"""
    pattern = (
        rf"      name: {target}\n    patch: \|-\n"
        r"      - op: replace\n        path: \S+/storage\n        value: (\d+Gi)\n"
    )
    found = re.search(pattern, read(PROD / "kustomization.yaml"))
    assert found is not None, target
    return found.group(1)


class StorageTests(unittest.TestCase):
    """ノードのディスク（1 台 32GB）に収める値（docs/K8S.ja.md の 2.4）。"""

    # ファイルのログを書くもの（/app/data の emptyDir）。
    WRITES_LOG_FILES = ("bot", "admin", "web", "cdn")

    def test_file_logs_are_short_and_bounded(self):
        """ファイルのログは数日だけ（長く残すのは DB の app_log）。emptyDir に上限。compose の既定は変えない。"""
        for short in self.WRITES_LOG_FILES:
            with self.subTest(short):
                self.assertEqual(env_file(short)["LOG_RETENTION_DAYS"], "3650")
                days = int(prod_literals(short)["LOG_RETENTION_DAYS"])
                self.assertLessEqual(days, 7)
                pattern = r"^        - name: data\n          emptyDir:\n            sizeLimit: (\d+)Mi\n"
                data = re.search(pattern, manifest(short), re.M)
                assert data is not None, short
                self.assertLessEqual(int(data.group(1)), 512)

    def test_database_log_retention_is_set_for_the_admin_only(self):
        """app_log の期限は、手入れをする管理画面にだけ渡す。手順書の値と同じ。compose の既定（30）は変えない。"""
        self.assertEqual(env_file("admin")["LOG_DB_RETENTION_DAYS"], "30")
        days = prod_literals("admin")["LOG_DB_RETENTION_DAYS"]
        self.assertGreater(int(days), 30)
        self.assertIn(f"LOG_DB_RETENTION_DAYS={days}", read(DOC))
        for short in ("bot", "web", "cdn"):
            self.assertNotIn("LOG_DB_RETENTION_DAYS", prod_literals(short))

    def test_djaudio_total_fits_one_file(self):
        """配信の音声の合計の上限は、32GB に合わせて小さくするが、1 つの上限以上（下回ると Bot が警告する）。"""
        total = int(prod_literals("bot")["DJAUDIO_CACHE_MAX_TOTAL_BYTES"])
        self.assertLess(total, int(env_file("bot")["DJAUDIO_CACHE_MAX_TOTAL_BYTES"]))
        self.assertGreaterEqual(total, int(env_file("bot")["DJAUDIO_MAX_FILE_BYTES"]))

    def test_volume_sizes_match_the_doc(self):
        """PVC の大きさは overlays/prod で決め、手順書の 2.4 と同じ値。どれも 1 台のディスク（32GB）より小さい。"""
        doc = read(DOC)
        # Postgres のデータは CloudNativePG の 1 台あたりの大きさ。バックアップは overlays/prod の patch。
        cnpg = re.search(r"\n  storage:\n    size: (\d+Gi)\n", read(PROD / "postgres-cnpg.yaml"))
        assert cnpg is not None
        sizes = {"postgres": cnpg.group(1), "postgres-backups": prod_storage("postgres-backups")}
        for size in sizes.values():
            self.assertIn(f"**{size}**", doc)
        for size in sizes.values():
            self.assertLess(int(size.removesuffix("Gi")), 32)


class CiTests(unittest.TestCase):
    """CI の K8s のジョブ。"""

    def test_tools_are_pinned_and_checked(self):
        """kustomize と kubeconform は版を決め、sha256 を比べてから使う。k8s の版は手順書の k3s と同じ。"""
        workflow = read(ROOT / ".github" / "workflows" / "k8s.yml")
        for name in ("KUSTOMIZE", "KUBECONFORM"):
            self.assertRegex(workflow, rf'{name}_VERSION: "\d+\.\d+\.\d+"')
            self.assertRegex(workflow, rf'{name}_SHA256: "[0-9a-f]{{64}}"')
        self.assertEqual(workflow.count("sha256sum -c -"), 2)
        # CloudNativePG の Cluster（CRD）だけを飛ばす。ほかは -strict のまま。
        self.assertIn('kubeconform -strict -summary -skip Cluster -kubernetes-version "$KUBERNETES_VERSION"', workflow)
        version = re.search(r'KUBERNETES_VERSION: "(\d+\.\d+\.\d+)"', workflow)
        assert version is not None
        self.assertIn(f"INSTALL_K3S_VERSION=v{version.group(1)}+k3s1", read(DOC))
        self.assertIn("for dir in deploy/k8s/base deploy/k8s/overlays/*/; do", workflow)
        # クラスターは立てない。
        for word in ("kind create", "k3d", "minikube", "kubectl apply"):
            self.assertNotIn(word, workflow)

    def test_ci_calls_the_job_and_the_gate_waits_for_it(self):
        """入口の ci.yml が呼び、Merge gate が待つ。"""
        ci = read(ROOT / ".github" / "workflows" / "ci.yml")
        self.assertIn("  k8s:\n    name: K8s\n    uses: ./.github/workflows/k8s.yml\n", ci)
        self.assertIn("    needs: [format, python, rust, mutation, k8s, supply-chain]\n", ci)

    def test_the_production_render_follows_the_gate(self):
        """本番の展開（Portainer が読む deploy/prod）は、main への push で Merge gate のあとにだけ積む。"""
        ci = read(ROOT / ".github" / "workflows" / "ci.yml")
        job = ci[ci.index("  k8s-deploy:") : ci.index("  gate:")]
        self.assertIn("    needs: [gate]\n", job)
        self.assertIn("github.event_name == 'push' && github.ref == 'refs/heads/main'", job)
        self.assertIn("      deploy: true\n", job)
        self.assertIn("      contents: write\n", job)
        workflow = read(ROOT / ".github" / "workflows" / "k8s.yml")
        self.assertIn('tools/k8s/render-prod.sh "sha-$GITHUB_SHA"', workflow)
        self.assertIn("BRANCH: deploy/prod", workflow)
        # 展開は、イメージの参照のほかは overlay と同じであることと、秘密を入れないことを確かめる。
        script = read(ROOT / "tools" / "k8s" / "render-prod.sh")
        self.assertIn("deploy/k8s/overlays/prod-tunnel-cluster", script)
        self.assertIn('select(.kind == "Secret")', script)
        self.assertIn('.metadata.name == "sycs-site"', script)
        self.assertIn("differs from the overlay in more than the image references", script)

    def test_the_volume_claim_template_carries_the_label(self):
        """postgres の volumeClaimTemplates は名札を自分で書く（付くかが kustomize の版で違う。あとで変えられない）。"""
        self.assertRegex(
            read(BASE / "postgres.yaml"),
            r"  volumeClaimTemplates:\n    - metadata:\n        name: data\n(?:        #.*\n)*"
            r"        labels:\n          app\.kubernetes\.io/part-of: sycs-voldemort\n",
        )
        self.assertIn("lack app.kubernetes.io/part-of=sycs-voldemort", read(ROOT / "tools" / "k8s" / "render-prod.sh"))

    def test_the_single_stores_are_left_out_of_the_reloader(self):
        """1 つしかない Postgres と Valkey は、オブジェクト自身の注釈で Reloader から外す。"""
        for name, kind in (("postgres", "StatefulSet"), ("valkey", "Deployment")):
            with self.subTest(name):
                self.assertRegex(
                    read(BASE / f"{name}.yaml"),
                    rf"kind: {kind}\nmetadata:\n  name: {name}\n(?:  .*\n)*?"
                    r"  annotations:\n    reloader\.stakater\.com/auto: \"false\"\nspec:\n",
                )


class WarpProxyTests(unittest.TestCase):
    """本番だけ、Groq へは Cloudflare WARP（wireproxy）を通す（本番のグローバル IP は Groq に 403 で断られる）。"""

    PROXY = f"http://warp-proxy.{CLUSTER}:8080"

    def test_only_groq_goes_through_the_proxy_in_prod(self):
        """overlays/prod は Bot・管理画面・Web の GROQ_PROXY を warp-proxy に向ける。base（compose と同じ）は空。"""
        for short in ("bot", "admin", "web"):
            with self.subTest(short):
                self.assertEqual(env_file(short)["GROQ_PROXY"], "")
                self.assertEqual(prod_literals(short)["GROQ_PROXY"], self.PROXY)
        for short in ("cdn", "nginx", "statuspage-report", "postgres-backup"):
            self.assertNotIn("GROQ_PROXY", prod_literals(short) | env_file(short), short)
        # ニュース（Google News の RSS）も、本番だけ Bot が同じ warp-proxy を通す。
        self.assertEqual(env_file("bot")["NEWS_PROXY"], "")
        self.assertEqual(prod_literals("bot")["NEWS_PROXY"], self.PROXY)

    def test_the_proxy_is_one_pod_with_the_secret_key(self):
        """warp-proxy は 1 つだけ（同じ WARP の鍵で 2 つはつながらない）。鍵は Secret の sycs-warp から読む。"""
        kustomization = read(PROD / "kustomization.yaml")
        self.assertIn("  - warp-proxy.yaml\n", kustomization)
        self.assertIn("  - name: sycs-warp-proxy\n    files: [config=warp-proxy.conf]\n", kustomization)
        text = read(PROD / "warp-proxy.yaml")
        self.assertIn("  replicas: 1\n", text)
        self.assertIn("  strategy:\n    type: Recreate\n", text)
        self.assertRegex(text, r"secretName: sycs-warp\n\s+items:\n\s+- key: wg\.conf\n\s+path: wg\.conf\n")
        self.assertRegex(text, r"image: ghcr\.io/windtf/wireproxy:[0-9a-f]{40}@sha256:[0-9a-f]{64}\n")
        self.assertIn('args: ["--config", "/etc/wireproxy/config", "--info", "0.0.0.0:9080"]', text)
        # 死活は --info の口に TCP でつなぐだけ（プロキシの口や /readyz を叩くと、1 回ごとにログが出る）。
        self.assertEqual(text.count("tcpSocket:\n              port: info\n"), 2)
        self.assertNotIn("path: /readyz", text)
        self.assertIn("containerPort: 9080\n", text)
        self.assertRegex(text, r"- name: config\n\s+mountPath: /etc/wireproxy\n")
        self.assertRegex(text, r"- name: wg\n\s+mountPath: /run/warp\n")
        self.assertIn("name: sycs-warp-proxy\n", text)
        # 権限もトンネルのデバイスも足さない（注釈の行は「要らない」と書いているので除いて見る）。
        body = "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))
        for forbidden in ("NET_ADMIN", "/dev/net/tun", "add: ["):
            self.assertNotIn(forbidden, body)
        self.assertIn("kubectl -n sycs create secret generic sycs-warp --from-file=wg.conf=", read(DOC))

    def test_the_ports_line_up(self):
        """wireproxy が受ける口・コンテナの口・Service の口・GROQ_PROXY の口が同じ。鍵の置き場も付けた場所と同じ。"""
        config = read(PROD / "warp-proxy.conf")
        self.assertIn("WGConfig = /run/warp/wg.conf\n", config)
        self.assertIn("[http]\nBindAddress = 0.0.0.0:8080\n", config)
        text = read(PROD / "warp-proxy.yaml")
        self.assertIn("containerPort: 8080\n", text)
        self.assertRegex(text, r"port: 8080\n\s+targetPort: http\n")
        self.assertIn("  name: warp-proxy\n", text)
        self.assertTrue(self.PROXY.endswith(":8080"))


if __name__ == "__main__":
    unittest.main()
