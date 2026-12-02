"""docker-compose.yml の全部のサービスが、作り済みのイメージを取ってくる形になっていることのテスト。

本番のサーバーでは何も作らない（2026-11-30 の本人の決定）。compose のサービスは、公式のイメージか、CI が作って
GHCR に置いたイメージを取ってくる。この形は、compose と CI（`.github/workflows/rust.yml` の publish）が同じ名前を
持っていて初めて成り立つ。compose にだけ新しいイメージを書くと、本番は「そんなイメージは無い」で上がらない。CI にだけ
足すと、置いたイメージを誰も使わない。その噛み合わせを、文字のまま読んで確かめる（docker も compose も動かさない）。
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
COMPOSE = ROOT / "docker-compose.yml"
RUST_WORKFLOW = ROOT / ".github" / "workflows" / "rust.yml"

REGISTRY = "ghcr.io/sycs-development/sycs-voldemort-"
# 自分たちのイメージの書き方: ${<頭>_IMAGE:-ghcr.io/…/sycs-voldemort-<名前>:main}（環境変数で差し替えられる）。
OURS = re.compile(r"\$\{([A-Z]+)_IMAGE:-" + re.escape(REGISTRY) + r"([a-z-]+):main\}")
# 公式のイメージ（版を決め打ちにして使うもの）。
OFFICIAL = {"alpine:3.21", "postgres:16-alpine", "valkey/valkey:8-alpine"}


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def services() -> dict[str, str]:
    """compose のサービスの名前と、その文（次のサービスか volumes: の手前まで）。"""
    text = read(COMPOSE).split("\nvolumes:\n", 1)[0]
    found = list(re.finditer(r"^  ([a-z][a-z0-9-]*):\n", text, re.MULTILINE))
    result = {}
    for index, match in enumerate(found):
        end = found[index + 1].start() if index + 1 < len(found) else len(text)
        result[match.group(1)] = text[match.end() : end]
    return result


def image_line(body: str) -> str:
    found = re.findall(r"^    image: (.+)$", body, re.MULTILINE)
    assert len(found) == 1, found
    return found[0]


def published() -> dict[str, str]:
    """publish が GHCR に置くイメージ（置く名前 → CI の中での名前）。"""
    pattern = r'^            "(sycs-[a-z-]+:final) (sycs-voldemort-[a-z-]+)"'
    pairs = re.findall(pattern, read(RUST_WORKFLOW), re.MULTILINE)
    return {remote: local for local, remote in pairs}


class ComposeImagesTests(unittest.TestCase):
    """compose のサービスが、作り済みのイメージだけで立つこと。"""

    def test_nothing_is_built_on_the_server(self):
        """どのサービスにも build が無い（本番のサーバーで作らない）。profile で隠したサービスも無い。"""
        for name, body in services().items():
            self.assertNotRegex(body, r"(?m)^    build:", name)
            self.assertNotRegex(body, r"(?m)^    profiles:", name)
        self.assertNotIn("dockerfile:", read(COMPOSE))

    def test_every_image_is_official_or_published_by_ci(self):
        """イメージは、版を決めた公式のものか、CI が置くもの（環境変数で差し替えられる形）。"""
        ours = published()
        used = set()
        for name, body in services().items():
            image = image_line(body)
            if image in OFFICIAL:
                continue
            found = OURS.fullmatch(image)
            self.assertIsNotNone(found, f"{name}: {image}")
            assert found is not None
            prefix, short = found.groups()
            remote = f"sycs-voldemort-{short}"
            self.assertIn(remote, ours, f"{name}: CI が {remote} を置いていない")
            used.add(remote)
            # 取り直し方も、同じ頭の環境変数で差し替えられる（GHCR に届かないときに missing にできる）。
            self.assertIn(f"    pull_policy: ${{{prefix}_PULL_POLICY:-always}}\n", body, name)
        # CI が置くイメージは、どれも compose のどこかで使っている（置いたまま誰も使わないものを作らない）。
        self.assertEqual(sorted(used), sorted(ours))

    def test_ci_checks_every_image_before_publishing(self):
        """publish は、イメージを作るジョブが全部通ってから動く（確かめていないイメージを置かない）。"""
        workflow = read(RUST_WORKFLOW)
        needs = re.search(r"^  publish:\n(?:.*\n)*?    needs: \[([^\]]+)\]", workflow, re.MULTILINE)
        assert needs is not None
        wanted = {name.strip() for name in needs.group(1).split(",")}
        for job in (
            "lint",
            "test",
            "image",
            "web-images",
            "admin-image",
            "web-app-image",
            "backup-image",
            "statuspage-image",
            "stack",
        ):
            self.assertIn(job, wanted)
        # それぞれのイメージに、本番の compose と同じ付け方で起こす確かめがある。
        for script in (
            "docker/nginx/smoke.sh",
            "docker/admin-rs-smoke.sh",
            "docker/web-rs-smoke.sh",
            "docker/postgres-backup-smoke.sh",
            "docker/statuspage-report-smoke.sh",
        ):
            self.assertIn(f"sh {script} ", workflow)
            self.assertTrue((ROOT / script).is_file(), script)

    def test_only_nginx_listens_on_the_host(self):
        """ホストに口を出すのは nginx だけ（管理画面・Web・配信は、nginx を通してだけ届く）。"""
        with_ports = [name for name, body in services().items() if re.search(r"(?m)^    ports:", body)]
        self.assertEqual(with_ports, ["sycs-voldemort-nginx"])
        nginx = services()["sycs-voldemort-nginx"]
        self.assertIn('      - "${NGINX_ADMIN_HOST_PORT:-5001}:5001"\n', nginx)
        self.assertIn('      - "${NGINX_WEB_HOST_PORT:-8001}:8000"\n', nginx)
        # 上流は、同じ compose のコンテナの名前と、それぞれが待ち受ける口。
        self.assertIn("      - SYCS_ADMIN_UPSTREAM=${NGINX_ADMIN_UPSTREAM:-sycs-voldemort-admin:5001}\n", nginx)
        self.assertIn("      - SYCS_WEB_UPSTREAM=${NGINX_WEB_UPSTREAM:-sycs-voldemort-web:8000}\n", nginx)
        self.assertIn("      - SYCS_CDN_UPSTREAM=${NGINX_CDN_UPSTREAM:-sycs-voldemort-cdn:5002}\n", nginx)
        for upstream in ("sycs-voldemort-admin", "sycs-voldemort-web", "sycs-voldemort-cdn"):
            self.assertIn(f"    container_name: {upstream}\n", services()[upstream])

    def test_no_service_is_started_with_a_python_command(self):
        """どのサービスも Python を起動しない（イメージの ENTRYPOINT のまま動く）。"""
        self.assertNotRegex(read(COMPOSE), r"(?m)^    command: python\b")

    def test_the_whole_stack_is_started_from_this_compose_file(self):
        """全部を一緒に起こす確かめ（stack）は、本番と同じ compose のファイルを、CI が作ったイメージで起こす。

        イメージごとの確かめは 1 つずつ別々に起こすので、サービスどうしの噛み合わせはここでしか見ていない。
        compose にサービスを足したのに、ここで起こし忘れると、そのサービスの噛み合わせだけ誰も見なくなる。
        """
        workflow = read(RUST_WORKFLOW)
        self.assertRegex(workflow, r"(?m)^        run: sh docker/stack-smoke\.sh$")
        smoke = read(ROOT / "docker" / "stack-smoke.sh")
        self.assertIn('docker compose -p "$PROJECT" -f docker-compose.yml "$@"', smoke)
        found = re.search(r'^SERVICES="([^"]+)"$', smoke, re.MULTILINE)
        assert found is not None
        started = found.group(1).split()
        for name in started:
            self.assertIn(name, services())
        # 自分たちのイメージのサービスは、Bot（Discord のトークンが要る）のほか、全部起こしている。
        ours = {name for name, body in services().items() if REGISTRY in image_line(body)}
        self.assertEqual(ours - set(started), {"sycs-voldemort"})
        # 起こすのは、同じ run で作ったイメージ（compose の環境変数で差し替える。GHCR へは取りに行かない）。
        built = published()
        for name in sorted(ours & set(started)):
            found = OURS.fullmatch(image_line(services()[name]))
            assert found is not None
            prefix, short = found.groups()
            local = built[f"sycs-voldemort-{short}"]
            self.assertIn(f"export {prefix}_IMAGE={local} {prefix}_PULL_POLICY=never\n", smoke, name)
        # その成果物を、イメージを作るジョブが毎回（プルリクでも）渡している。
        self.assertEqual(workflow.count("          name: image-stack-"), 5)
        self.assertIn("          pattern: image-stack-*\n", workflow)

    def test_the_restore_drill_follows_the_backup_document(self):
        """復元の通し稽古（stack-smoke.sh の 8.・9.）は、docs/BACKUP.ja.md の 3.2・3.3 と同じ文を流す。

        文書の手順は、人が通すのは事故のときだけ。CI が通しているのが文書と別の手順だと、文書の手順は確かめられて
        いないことになる。要になる文（起動のときのバックアップを止める・metal_user の行を落としてロールを流す・
        戻すときの印・鍵の写し方）が、両方に同じ形であることを見る。
        """
        smoke = read(ROOT / "docker" / "stack-smoke.sh")
        document = read(ROOT / "docs" / "BACKUP.ja.md")
        for line in (
            "BACKUP_RUN_ON_START=never",
            'grep -v "^ALTER ROLE metal_user " "$(ls -t /backups/globals-*.sql | head -n 1)"',
            'f="$(ls -t /backups/$db-*.dump | head -n 1)"',
            "--clean --if-exists --no-owner --single-transaction",
            "mkdir -p /tmp/restore /shared/vapid",
            "cp -p /tmp/restore/secrets/private_key.pem /tmp/restore/secrets/public_key.txt /shared/vapid/",
            "cp -p /tmp/restore/data/.admin_session_secret /app/data/",
        ):
            self.assertIn(line, smoke, line)
            self.assertIn(line, document, line)
        # 通し稽古は、文書の 5.（持ち出し）と 3.3 の 2.（戻し）と同じく、バックアップのボリュームを tar で運ぶ。
        self.assertIn("tar czf /out/sycs-backups.tar.gz -C /backups .", smoke)
        self.assertIn("tar xzf /in/sycs-backups.tar.gz -C /backups", smoke)
        self.assertRegex(document, r'tar czf "/out/sycs-backups-\$\(date \+%Y%m%d\)\.tar\.gz" -C /backups \.')
        self.assertRegex(document, r"tar xzf /in/sycs-backups-\d+\.tar\.gz -C /backups")


if __name__ == "__main__":
    unittest.main()
