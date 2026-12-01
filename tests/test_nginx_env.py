"""nginx の、k8s へ向けて環境変数で変えられるようにしたところのテスト。

nginx の設定は、compose（いまの本番。1 台）と k8s（k3s。これから）の両方で同じイメージを使う。違うのは環境変数だけ:

- SYCS_RESOLVER          上流の名前を引く DNS。既定は compose の 127.0.0.11 のまま。空か auto なら、入口の
                         docker/nginx/15-sycs-env.envsh が /etc/resolv.conf の最初の nameserver にする
                         （IPv6 は [ ] で囲む）
- SYCS_WORKER_PROCESSES  働き手の数（既定 auto）。nginx.conf はテンプレートにしない（/etc/nginx は読み取り専用）ので、
                         一番外側に置く 1 行を sycs-main.conf.template から作り、nginx.conf が名指しで読む
- SYCS_HEALTH_PORT       死活の確かめ口（既定 8081。/_nginx_health が 204）。compose ではホストに出さない

ここでは nginx を立てずに確かめられることを確かめる（入口の決め直しを sh で回す・設定とイメージの作りの噛み合わせ）。
本物のイメージで、auto で引いた DNS で配信に届くこと・働き手の数・死活の確かめ口が 204 なことは、CI の
docker/nginx/smoke.sh が確かめる（ここではその確かめがあることだけを見る）。

script は sh で回す（CI の ubuntu の runner と、変異テストの python:3.13-slim。どちらも dash）。本物は nginx の alpine
のイメージの busybox の ash が読み込む。手元の PC では回さない。
"""

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NGINX = ROOT / "docker" / "nginx"
ENV_SCRIPT = NGINX / "15-sycs-env.envsh"
MAIN_TEMPLATE = NGINX / "sycs-main.conf.template"
TEMPLATE = NGINX / "sycs.conf.template"
NGINX_CONF = NGINX / "nginx.conf"
DOCKERFILE = NGINX / "Dockerfile"
SMOKE = NGINX / "smoke.sh"
COMPOSE = ROOT / "docker-compose.yml"
TESTS_WORKFLOW = ROOT / ".github" / "workflows" / "tests.yml"

# 読み込んだあとに、決めた 3 つと、script が残してはいけない変数を書き出す（- は「置かれていない」）。
REPORT = (
    '. "$0"; printf "%s\\n" "$SYCS_RESOLVER" "$SYCS_WORKER_PROCESSES" "$SYCS_HEALTH_PORT" '
    '"${sycs_env_ns--}" "${sycs_env_resolv_conf--}"; '
    "if command -v sycs_env_fail >/dev/null 2>&1; then echo left; else echo gone; fi"
)

K3S_RESOLV_CONF = """search sycs.svc.cluster.local svc.cluster.local cluster.local
nameserver 10.43.0.10
options ndots:5
"""


def _source(env: dict[str, str], resolv_conf: str | None = None) -> subprocess.CompletedProcess:
    """入口と同じく、script を sh の中で読み込む（. で）。resolv_conf を渡せば、その中身のファイルを読ませる。"""
    with tempfile.TemporaryDirectory(prefix="nginx-env-test-") as tmp:
        full = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), **env}
        if resolv_conf is not None:
            path = Path(tmp) / "resolv.conf"
            path.write_text(resolv_conf, encoding="utf-8")
            full["SYCS_RESOLV_CONF"] = str(path)
        elif "SYCS_RESOLV_CONF" not in full:
            full["SYCS_RESOLV_CONF"] = str(Path(tmp) / "missing-resolv.conf")
        return subprocess.run(
            ["sh", "-c", REPORT, str(ENV_SCRIPT)],
            env=full,
            capture_output=True,
            encoding="utf-8",
            errors="replace",
            timeout=60,
        )


def _decided(env: dict[str, str], resolv_conf: str | None = None) -> tuple[str, str, str]:
    """決めた（resolver, 働き手の数, 死活の口）。script が止まれば、テストを落とす。"""
    done = _source(env, resolv_conf)
    assert done.returncode == 0, done.stderr
    lines = done.stdout.splitlines()
    # 最後の 3 行が、残してはいけないもの（どれも消えていること）。
    assert lines[-3:] == ["-", "-", "gone"], lines
    resolver, workers, port = lines[-6:-3]
    return resolver, workers, port


def _read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def _directives(text: str) -> str:
    """注釈の行を除いたもの（注釈に書いた説明の言葉に当たらないように）。"""
    return "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))


class ResolverTests(unittest.TestCase):
    """SYCS_RESOLVER の決め直し（auto なら resolv.conf の最初の nameserver）。"""

    def test_an_explicit_value_is_kept(self):
        """値を渡したときは、そのまま（compose の既定の 127.0.0.11 も、複数の書き方も）。resolv.conf は読まない。"""
        for value in ("127.0.0.11", "10.0.0.1 10.0.0.2", "[fd00::10]"):
            with self.subTest(value):
                self.assertEqual(_decided({"SYCS_RESOLVER": value})[0], value)

    def test_auto_reads_the_first_nameserver(self):
        """auto と空は、resolv.conf の最初の nameserver（k3s の形: search・options の行があっても）。"""
        for value in ("auto", ""):
            with self.subTest(value=value):
                self.assertEqual(_decided({"SYCS_RESOLVER": value}, K3S_RESOLV_CONF)[0], "10.43.0.10")
        # 置かれていないときも auto と同じ（イメージには既定があるので、本物では起きない）。
        self.assertEqual(_decided({}, K3S_RESOLV_CONF)[0], "10.43.0.10")

    def test_comments_and_later_nameservers_are_skipped(self):
        """注釈の行（# と ;）は読まず、2 つ目からの nameserver は使わない。行末の CR も落とす。"""
        conf = "# nameserver 1.1.1.1\n; nameserver 8.8.8.8\n  nameserver\t192.0.2.53  \r\nnameserver 192.0.2.54\n"
        self.assertEqual(_decided({"SYCS_RESOLVER": "auto"}, conf)[0], "192.0.2.53")

    def test_compose_reads_the_same_value_as_the_default(self):
        """compose のネットワークの resolv.conf（127.0.0.11）なら、auto でも既定と同じ値になる。"""
        conf = "nameserver 127.0.0.11\nsearch .\noptions edns0 trust-ad ndots:0\n"
        self.assertEqual(_decided({"SYCS_RESOLVER": "auto"}, conf)[0], "127.0.0.11")

    def test_ipv6_is_bracketed(self):
        """IPv6 は [ ] で囲む（囲まないと、nginx は最後の : の後ろをポートとして読む）。"""
        self.assertEqual(_decided({"SYCS_RESOLVER": "auto"}, "nameserver fd00::10\n")[0], "[fd00::10]")
        self.assertEqual(_decided({"SYCS_RESOLVER": "auto"}, "nameserver ::1\n")[0], "[::1]")

    def test_unusable_resolv_conf_stops_the_entrypoint(self):
        """nameserver が無い・読めない・% 付き（nginx が読めない形）なら止まる（nginx は起動しない）。"""
        cases = {
            "no nameserver": "search example\noptions ndots:5\n",
            "zone id": "nameserver fe80::1%eth0\n",
            "empty value": "nameserver\n",
        }
        for name, conf in cases.items():
            with self.subTest(name):
                done = _source({"SYCS_RESOLVER": "auto"}, conf)
                self.assertNotEqual(done.returncode, 0)
                self.assertIn("15-sycs-env.envsh:", done.stderr)
        done = _source({"SYCS_RESOLVER": "auto"})
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("読めない", done.stderr)


class WorkerAndHealthPortTests(unittest.TestCase):
    """SYCS_WORKER_PROCESSES と SYCS_HEALTH_PORT の確かめ。"""

    def test_defaults(self):
        """空なら auto と 8081。"""
        env = {"SYCS_RESOLVER": "127.0.0.11", "SYCS_WORKER_PROCESSES": "", "SYCS_HEALTH_PORT": ""}
        self.assertEqual(_decided(env)[1:], ("auto", "8081"))
        self.assertEqual(_decided({"SYCS_RESOLVER": "127.0.0.11"})[1:], ("auto", "8081"))

    def test_good_values_are_kept(self):
        for workers, port in (("auto", "8081"), ("1", "1"), ("4", "9091"), ("16", "65535")):
            with self.subTest(workers=workers, port=port):
                env = {"SYCS_RESOLVER": "127.0.0.11", "SYCS_WORKER_PROCESSES": workers, "SYCS_HEALTH_PORT": port}
                self.assertEqual(_decided(env)[1:], (workers, port))

    def test_bad_worker_counts_stop_the_entrypoint(self):
        for value in ("0", "-1", "04", "two", "auto ", "1.5"):
            with self.subTest(value):
                done = _source({"SYCS_RESOLVER": "127.0.0.11", "SYCS_WORKER_PROCESSES": value})
                self.assertNotEqual(done.returncode, 0)
                self.assertIn("SYCS_WORKER_PROCESSES", done.stderr)

    def test_bad_health_ports_stop_the_entrypoint(self):
        """数でない・範囲の外・管理画面と Web の口（5001・8000）と同じなら止まる。"""
        for value in ("0", "65536", "123456", "99999999999999999999", "08081", "http", "5001", "8000"):
            with self.subTest(value):
                done = _source({"SYCS_RESOLVER": "127.0.0.11", "SYCS_HEALTH_PORT": value})
                self.assertNotEqual(done.returncode, 0)
                self.assertIn("SYCS_HEALTH_PORT", done.stderr)


class WiringTests(unittest.TestCase):
    """設定・イメージ・compose・CI の噛み合わせ。"""

    def test_the_image_sources_the_script_before_the_templates_are_filled(self):
        """.envsh として、20-envsubst-on-templates.sh より前の番号で、実行できる印を付けて置く。"""
        dockerfile = _read(DOCKERFILE)
        self.assertIn(
            "COPY --chmod=0755 docker/nginx/15-sycs-env.envsh /docker-entrypoint.d/15-sycs-env.envsh\n", dockerfile
        )
        self.assertLess("15-sycs-env.envsh", "20-envsubst-on-templates.sh")

    def test_the_defaults_keep_compose_as_it_was(self):
        """イメージの既定: DNS は Docker の 127.0.0.11 のまま（auto にしない）・働き手 auto・死活の口 8081。"""
        dockerfile = _read(DOCKERFILE)
        for line in ("SYCS_RESOLVER=127.0.0.11 \\", "SYCS_WORKER_PROCESSES=auto \\", "SYCS_HEALTH_PORT=8081 \\"):
            self.assertIn(f"    {line}\n", dockerfile)
        # compose は 3 つとも渡さない（イメージの既定のまま）。
        compose = _read(COMPOSE)
        for name in ("SYCS_RESOLVER", "SYCS_WORKER_PROCESSES", "SYCS_HEALTH_PORT"):
            self.assertNotIn(name, compose)

    def test_worker_processes_come_from_the_main_template(self):
        """nginx.conf は働き手の数を自分で書かず、テンプレートから作った 1 行を名指しで読む（無ければ起動しない）。"""
        conf = _directives(_read(NGINX_CONF))
        self.assertNotIn("worker_processes", conf)
        self.assertIn("include /tmp/nginx/main/sycs-main.conf;", conf)
        # 一番外側（events と http より前）。
        self.assertLess(conf.index("include /tmp/nginx/main/sycs-main.conf;"), conf.index("events {"))
        self.assertIn("worker_processes  ${SYCS_WORKER_PROCESSES};", _directives(_read(MAIN_TEMPLATE)))
        self.assertIn(
            "COPY docker/nginx/sycs-main.conf.template /etc/nginx/templates/main/sycs-main.conf.template\n",
            _read(DOCKERFILE),
        )
        # 書き出す先が入口の決まり（NGINX_ENVSUBST_OUTPUT_DIR の下に、templates の下と同じ並びで書く）と合うこと。
        self.assertIn("NGINX_ENVSUBST_OUTPUT_DIR=/tmp/nginx", _read(DOCKERFILE))

    def test_the_resolver_reads_the_variable(self):
        template = _directives(_read(TEMPLATE))
        found = re.findall(r"^resolver .*$", template, re.M)
        self.assertEqual(found, ["resolver ${SYCS_RESOLVER} valid=10s ipv6=off;"])

    def test_the_health_server_answers_204_without_logging(self):
        """死活の確かめ口: 自分の口で、/_nginx_health に 204。ログに出さず、上流へは回さない。"""
        template = _read(TEMPLATE)
        start = template.index("    listen ${SYCS_HEALTH_PORT};")
        block = template[start : template.index("\n}\n", start)]
        self.assertIn("    access_log off;\n", block)
        self.assertRegex(block, r"(?s)    location = /_nginx_health \{\n        return 204;\n    \}")
        self.assertNotIn("proxy_pass", block)
        # 管理画面と Web の server より前（テストが 5001 から後ろを、管理画面と Web の server として読むため）。
        self.assertLess(start, template.index("    listen 5001;"))
        # 管理画面と Web の口には /_nginx_health を置かない（いままでどおり、管理画面へ回る・Web は 404）。
        self.assertEqual(template.count("/_nginx_health"), 1)

    def test_compose_does_not_publish_the_health_port(self):
        nginx = _read(COMPOSE).split("\n  sycs-voldemort-nginx:\n", 1)[1].split("\n\n", 1)[0]
        ports = re.findall(r'^      - "([^"]+)"$', nginx, re.M)
        self.assertEqual(ports, ["${NGINX_ADMIN_HOST_PORT:-5001}:5001", "${NGINX_WEB_HOST_PORT:-8001}:8000"])
        self.assertNotIn("8081", _directives(_read(DOCKERFILE)).split("EXPOSE", 1)[1].splitlines()[0])

    def test_the_cdn_location_keeps_x_accel_and_only_shortens_the_read_timeout(self):
        """/dlaudio/ は 60 秒で切るだけ。溜め方は変えない（流すときは配信が X-Accel-Buffering: no を付ける）。

        X-Accel-Redirect の内側の場所は、そのまま残す（いまは nginx が置き場から送っている）。
        """
        template = _read(TEMPLATE)
        start = template.index("    location /dlaudio/ {\n")
        block = _directives(template[start : template.index("\n    }\n", start)])
        self.assertIn("        proxy_read_timeout 60s;", block)
        self.assertNotIn("proxy_buffering", _directives(template))
        internal = template[template.index("    location /_sycs_djaudio/ {\n") :]
        self.assertIn("        internal;\n        alias ${SYCS_DJAUDIO_CACHE_DIR}/;\n", internal)

    def test_the_smoke_test_checks_the_variables_on_the_real_image(self):
        smoke = _read(SMOKE)
        for text in (
            "-e SYCS_RESOLVER=auto",
            "-e SYCS_WORKER_PROCESSES=3",
            "-e SYCS_HEALTH_PORT=9091",
            'status_is 204 "死活の確かめ口"',
            'status_is 200 "SYCS_RESOLVER=auto で配信へ"',
            "grep -qx 'resolver 127.0.0.11 valid=10s ipv6=off;'",
            "-e SYCS_WORKER_PROCESSES=0",
        ):
            self.assertIn(text, smoke)

    def test_ci_checks_the_syntax_of_the_sourced_script(self):
        """.envsh も sh -n に掛ける（.sh だけを拾う形だと漏れる）。"""
        self.assertIn("docker/*/*.envsh", _read(TESTS_WORKFLOW))


if __name__ == "__main__":
    unittest.main()
