"""nginx が自分で返す Web の答えを、Python の Web と同じにするための道具と設定のテスト（W3-2）。

nginx の前の Web では、Python が返していたもののうち、中身がイメージを作るときに決まるもの
（/static/…・書き換えた index.html と sw.js・manifest・予約の 404）を nginx が自分で返す（docker/nginx/）。
ここでは nginx を立てずに確かめられることを確かめる（nginx を立てて比べるのは docker/nginx/smoke.sh）:

- 書き換えの script（docker/nginx/web_assets.sh）の出力が、webapp/asset_version.py の
  render_index_html・render_service_worker とバイトまで同じこと（本物の webapp/static と、作った例で）。
  sed では同じにできない形（CR・行をまたぐ値）では、黙って違うものを出さずに止まること
- 許すホストの map を作る script（docker/nginx/25-sycs-web-hosts.sh）の答えが、starlette の
  TrustedHostMiddleware と同じこと（同じ ALLOWED_HOSTS・同じ Host で、許すか断るか）
- nginx の設定に書き写した値（見出し・予約の先頭・Cache-Control・Vary と圧縮の型）が、Python と同じこと
- 突き合わせの道具（docker/nginx/web_golden.py）が、食い違いを見落とさないこと
- 基準の例の文書（rust/apps/web/tests/fixtures/static_files・web_shell）の形

script は sh で回す（CI の ubuntu の runner と、変異テストの python:3.13-slim。どちらも dash と GNU sed で、
nginx のイメージを作る段〔python:3.13-slim〕と同じ）。手元の PC では回さない。
"""

import ast
import asyncio
import gzip
import hashlib
import importlib.util
import json
import mimetypes
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import ModuleType
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from webapp import asset_version  # noqa: E402

NGINX = ROOT / "docker" / "nginx"
WEB_ASSETS = NGINX / "web_assets.sh"
HOSTS_SCRIPT = NGINX / "25-sycs-web-hosts.sh"
TEMPLATE = NGINX / "sycs.conf.template"
DOCKERFILE = NGINX / "Dockerfile"
SECURITY_HEADERS = NGINX / "sycs-web-security-headers.conf"
GZIP_CONF = NGINX / "sycs-web-gzip.conf"
STATIC = ROOT / "webapp" / "static"
APP_PY = ROOT / "webapp" / "app.py"
FIXTURES = ROOT / "rust" / "apps" / "web" / "tests" / "fixtures"
HOSTS_MAP = "sycs-web-hosts.map"


def _load(path: Path, name: str) -> ModuleType:
    """ファイルを、パスから module として読み込む（docker/ と fixtures/ はパッケージではないので）。"""
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _sh(script: Path, *args: str, env: dict[str, str] | None = None) -> subprocess.CompletedProcess:
    """sh で script を回す（標準出力と標準エラーは UTF-8 の文字で返す）。"""
    return subprocess.run(
        ["sh", str(script), *args],
        env=env,
        capture_output=True,
        encoding="utf-8",
        errors="replace",
        timeout=120,
    )


# ======================================================================
# docker/nginx/web_assets.sh（index.html と sw.js の書き換え）
# ======================================================================
APP = '<script src="static/app.js?v=2" defer></script>'
CSS = '<link href="static/styles.css?v=1">'
BASE_FILES = {
    "app.js": b"console.log('app');\n",
    "styles.css": b"body { color: red; }\n",
    "index.html": f"{CSS}\n{APP}\n".encode(),
    "sw.js": b'const CACHE_NAME = "metal-tracker-v23";\nconsole.log(CACHE_NAME);\n',
}
INDEX_VARIANTS = {
    "no_query": '<script src="static/app.js"></script><link href="static/styles.css">\n',
    "single_quotes": "<script src='static/app.js?v=old'></script>\n<link href='static/styles.css?v=x'>\n",
    "empty_value": '<script src="static/app.js?v="></script> <link href="static/styles.css?v=">\n',
    "ampersand": '<script src="static/app.js?v=1&x=2"></script>\n<link href="static/styles.css?v=a&b=c">\n',
    "repeated": f'{APP}\n<script src="static/app.js"></script>\n{CSS}{CSS}\n',
    "map_suffix": '<a href="static/app.js.map">x</a><link href="static/styles.css.map">\n',
    "swallowed": '<x data-a="static/app.js?v=1 static/styles.css?v=2"></x>\n',
    "bom_without_last_newline": f"﻿{APP}{CSS}",
    "japanese": f'<!-- 金と銀 -->\n<script src="static/app.js?v=日付">価格</script>\n{CSS}\n',
}
SW_VARIANTS = {
    "no_spaces": 'const CACHE_NAME="x";\n',
    "tabs": 'const\tCACHE_NAME\t=\t"x";\n',
    "empty_name": 'const CACHE_NAME = "";\n',
    "two_on_one_line": 'const CACHE_NAME = "a"; const CACHE_NAME = "b";\n',
    "mentions_elsewhere": 'const CACHE_NAME = "v1";\ncaches.open(CACHE_NAME);\nconst x = "static/app.js";\n',
    "no_last_newline": 'self.x = 1;\nconst CACHE_NAME = "v1";',
}
DEPENDENCY_VARIANTS = {
    "empty_styles": {"styles.css": b""},
    "binary_and_crlf_in_app_js": {"app.js": b"a\r\nb\x00c\r"},
}
# sed では Python と同じにできない形（と、書き換える意味が無い形）。名前 → (差し替えるファイル, 止まる文に出る言葉)
REFUSALS = {
    "crlf_index": ({"index.html": f"{APP}\r\n{CSS}\r\n".encode()}, "CR"),
    "cr_in_sw": ({"sw.js": b'const CACHE_NAME = "x";\r\n'}, "CR"),
    "open_app_value": ({"index.html": f'<script src="static/app.js?v=1\n"></script>{CSS}\n'.encode()}, "app.js?v="),
    "open_styles_value": ({"index.html": f"{APP}\n<link href=static/styles.css?v=1>\n".encode()}, "styles.css?v="),
    "no_declaration": ({"sw.js": b"self.addEventListener('install', () => {});\n"}, "CACHE_NAME"),
    "two_declarations": ({"sw.js": b'const CACHE_NAME = "a";\nconst CACHE_NAME = "b";\n'}, "CACHE_NAME"),
    "declaration_over_two_lines": ({"sw.js": b'const CACHE_NAME =\n  "a";\n'}, "CACHE_NAME"),
    "no_app_reference": ({"index.html": f"{CSS}\n".encode()}, "static/app.js"),
    "no_styles_reference": ({"index.html": f"{APP}\n".encode()}, "static/styles.css"),
}


def _python_render(src: Path) -> tuple[bytes, bytes]:
    """Python の Web が返す index.html と sw.js の本文（HTMLResponse・PlainTextResponse は UTF-8 で書く）。"""
    asset_version._render_cache.clear()
    try:
        index = asset_version.render_index_html(src / "index.html", src / "app.js", src / "styles.css")
        worker = asset_version.render_service_worker(src / "sw.js", src / "app.js", src / "styles.css")
    finally:
        asset_version._render_cache.clear()
    return index.encode("utf-8"), worker.encode("utf-8")


def _write(directory: Path, files: dict[str, bytes]) -> Path:
    """置き場を作る（バイトのまま書く。改行を変えない）。"""
    directory.mkdir(parents=True, exist_ok=True)
    for name, content in files.items():
        (directory / name).write_bytes(content)
    return directory


def _synthetic_cases() -> dict[str, dict[str, bytes]]:
    """作った例（名前 → 置き場のファイル）。どれも、sed と Python で同じ答えになるはずの形。"""
    cases = {"base": dict(BASE_FILES)}
    for name, text in INDEX_VARIANTS.items():
        cases[f"index_{name}"] = {**BASE_FILES, "index.html": text.encode("utf-8")}
    for name, text in SW_VARIANTS.items():
        cases[f"sw_{name}"] = {**BASE_FILES, "sw.js": text.encode("utf-8")}
    for name, files in DEPENDENCY_VARIANTS.items():
        cases[f"deps_{name}"] = {**BASE_FILES, **files}
    return cases


class WebAssetsScriptTests(unittest.TestCase):
    """書き換えの script が、Python の書き換えとバイトまで同じものを出すこと。"""

    def setUp(self) -> None:
        """使い捨ての置き場を作る。"""
        self.tmp = tempfile.TemporaryDirectory(prefix="web-assets-test-")
        self.addCleanup(self.tmp.cleanup)
        self.base = Path(self.tmp.name)

    def _render(self, src: Path) -> tuple[subprocess.CompletedProcess, Path]:
        """script を回し、（結果, 書き出した先）を返す。"""
        out = self.base / f"out-{src.name}"
        return _sh(WEB_ASSETS, str(src), str(out)), out

    def _assert_same_as_python(self, src: Path) -> None:
        """script の出力が、Python の書き換えとバイトまで同じこと。"""
        done, out = self._render(src)
        self.assertEqual(done.returncode, 0, done.stderr)
        index, worker = _python_render(src)
        self.assertEqual((out / "index.html").read_bytes(), index)
        self.assertEqual((out / "sw.js").read_bytes(), worker)

    def test_the_real_static_files_match_python(self):
        """本物の webapp/static で、nginx のイメージに焼くものが Python の答えとバイトまで同じこと。

        違えば、nginx の index.html が指す ?v= と、ブラウザが 1 年持ち続ける static の中身が食い違う
        （Python の Web と nginx を行き来したとき、Service Worker のキャッシュ名も揺れる）。
        """
        self._assert_same_as_python(STATIC)

    def test_the_versions_are_content_hashes(self):
        """版が、中身のハッシュ（index は app.js・styles.css、sw.js は 3 つ）であること。

        Python と比べるテストは版の作り方の誤りも捕まえるが、ここでは何が入っているかを直に確かめる
        （asset_version と script が同じ誤りをしても、通らないように）。
        """
        src = _write(self.base / "versions", BASE_FILES)
        done, out = self._render(src)
        self.assertEqual(done.returncode, 0, done.stderr)
        joined = BASE_FILES["app.js"] + b"\0" + BASE_FILES["styles.css"] + b"\0"
        index_version = hashlib.sha256(joined).hexdigest()[:12]
        sw_version = hashlib.sha256(joined + BASE_FILES["sw.js"] + b"\0").hexdigest()[:12]
        index = (out / "index.html").read_bytes()
        self.assertIn(f"static/app.js?v={index_version}".encode(), index)
        self.assertIn(f"static/styles.css?v={index_version}".encode(), index)
        self.assertIn(f'CACHE_NAME = "metal-tracker-{sw_version}";'.encode(), (out / "sw.js").read_bytes())

    def test_made_up_inputs_match_python(self):
        """作った例でも Python と同じこと。

        ?v= の無い参照・引用符の種類・& を含む値・同じ行に 2 つ・.map・BOM・日本語・CACHE_NAME の
        空白の書き方・空のファイル・CR や NUL を含む app.js。
        """
        for name, files in _synthetic_cases().items():
            with self.subTest(name):
                self._assert_same_as_python(_write(self.base / name, files))

    def test_forms_sed_cannot_follow_are_refused(self):
        """sed では Python と同じにできない形では、何も書き出さずに止まること（黙って違うものを焼かない）。"""
        for name, (files, word) in REFUSALS.items():
            with self.subTest(name):
                src = _write(self.base / name, {**BASE_FILES, **files})
                done, out = self._render(src)
                self.assertNotEqual(done.returncode, 0)
                self.assertIn(word, done.stderr)
                self.assertFalse((out / "index.html").exists())
                self.assertFalse((out / "sw.js").exists())

    def test_a_missing_file_is_refused(self):
        """書き換えに要るファイル（styles.css）が無ければ止まること。

        Python は無いファイルを <missing> として数えるが、イメージに焼くときに欠けていれば誤り。
        """
        files = dict(BASE_FILES)
        del files["styles.css"]
        done, _ = self._render(_write(self.base / "missing", files))
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("styles.css", done.stderr)

    def test_the_static_directory_is_never_overwritten(self):
        """書き出す先に置き場そのものを渡されたら、置き場のファイルに触らずに止まること。

        以前、scripts/ の道具で静的ファイルを全部書き潰したことがある。同じことを起こさない。
        """
        src = _write(self.base / "same", BASE_FILES)
        done = _sh(WEB_ASSETS, str(src), str(src))
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("置き場と同じ", done.stderr)
        for name, content in BASE_FILES.items():
            self.assertEqual((src / name).read_bytes(), content, name)

    def test_wrong_arguments_print_the_usage(self):
        """引数が 2 つでなければ、使い方を出して 2 で終わること。"""
        done = _sh(WEB_ASSETS, str(STATIC))
        self.assertEqual(done.returncode, 2)
        self.assertIn("使い方", done.stderr)


# ======================================================================
# docker/nginx/25-sycs-web-hosts.sh（許すホストの map）
# ======================================================================
# ALLOWED_HOSTS の書き方（None は無いとき）。compose の既定と、基準の FIXTURE_ENV も入れる。
HOST_CONFIGS = [
    None,
    "",
    "   ",
    " , ,",
    "testserver,localhost,127.0.0.1,::1",
    "metals.kawasaki-n3t.f5.si,localhost,127.0.0.1,::1",
    " a.example.com , *.example.org ",
    "example.com",
    "*.example.com",
    "*",
    "*,example.com",
    "[::1],::1,localhost:8000",
    "[2001:DB8::1],[::ffff:192.0.2.1],[1.2.3.4],[g::1],[]",
    "Example.COM",
    "exa_mple.com,ex-ample.com",
    "*.",
    "www.example.com",
    # host に使える記号（starlette の _HOST_RE の 1 つ目の形）。正規表現で意味を持つ文字（. $ ( ) +）を含む。
    "a~b.example,x$y.example,p+q.example,(paren).example,it's.example,semi;colon.example,100%.example",
    "a=b.example,a&b.example,a!b.example,*.w$x.example",
]
# 送る Host（None は Host の無い要求）。
HOST_HEADERS = [
    None,
    "",
    "testserver",
    "testserver:8000",
    "TESTSERVER",
    "localhost",
    "localhost:8000",
    "127.0.0.1",
    "127.0.0.1:18502",
    "::1",
    "[::1]",
    "[::1]:8000",
    "evil.example",
    "example.com",
    "example.com:443",
    "examplexcom",
    "a.example.com",
    "a.example.com:8443",
    "b.a.example.com",
    ".example.com",
    "a.example.com.evil",
    "x:a.example.com",
    "a.example.org",
    "example.org",
    "Example.COM",
    "example.COM",
    "metals.kawasaki-n3t.f5.si",
    "exa_mple.com",
    "ex-ample.com",
    "www.example.com",
    "trailing.dot.",
    # ポートは数字だけ（starlette 1.10.0 は、形の違う Host を見出しごと断る）。
    "example.com:",
    "example.com:abc",
    "example.com:80:80",
    "EXAMPLE.com:8080",
    "a.example.com:x",
    "localhost:65536",
    # host に使えない文字。
    "a b.example.com",
    "a/b.example.com",
    "user@example.com",
    "a^b.example.com",
    # [ ] で囲んだ IP の書き方。
    "[::1",
    "::1]",
    "[::1]x",
    "[::1]:x",
    "[0:0:0:0:0:0:0:1]",
    "[2001:db8::1]",
    "[2001:DB8::1]:443",
    "[2001:db8::2]",
    "[::ffff:192.0.2.1]",
    "[::ffff:192x0.2.1]",
    "[1.2.3.4]",
    "[g::1]",
    "[v1.fe]",
    "[]",
    # host に使える記号。
    "a~b.example",
    "A~B.Example:8000",
    "x$y.example",
    "xy.example",
    "x$y_example",
    "p+q.example",
    "ppq.example",
    "pq.example",
    "(paren).example",
    "paren.example",
    "it's.example",
    "semi;colon.example",
    "100%.example",
    "a=b.example",
    "a&b.example",
    "a!b.example",
    "sub.w$x.example",
    "sub.wx.example",
    "s~u.b.w$x.example:1",
]
# Python（starlette）が起動時に止まる書き方。nginx も起動しない。
INVALID_HOST_CONFIGS = ["a*b", "*example.com", "**", "localhost,*x"]
# Host の見出しの host になりえない文字（引用符・空白・{ } など）を含む項目。Python でもどの Host にも合わない。
# map に書くと設定を壊しうるので、書かない。
UNUSABLE_HOST_CONFIG = 'a"b,c d,e;f{g},localhost'


def _run_hosts(value: str | None) -> tuple[subprocess.CompletedProcess, str | None, list[str]]:
    """map を作る script を回し、（結果, map の中身〔無ければ None〕, 置き場に残ったファイル）を返す。"""
    with tempfile.TemporaryDirectory(prefix="web-hosts-test-") as tmp:
        env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "NGINX_ENVSUBST_OUTPUT_DIR": tmp}
        if value is not None:
            env["SYCS_WEB_ALLOWED_HOSTS"] = value
        done = _sh(HOSTS_SCRIPT, env=env)
        written = Path(tmp) / HOSTS_MAP
        text = written.read_text(encoding="utf-8") if written.exists() else None
        left = sorted(path.name for path in Path(tmp).iterdir())
    return done, text, left


def _nginx_allows(map_text: str, host: str | None) -> bool:
    """nginx がその map で、その Host を許すか（正規表現のどれかに合えば 1。無ければ default）。

    nginx の map は、`~` で始まる鍵を正規表現として、`~*` なら大文字小文字を問わずに当てる。
    """
    regexes = re.findall(r'^    "~(\*?)(.*)" 1;$', map_text, re.MULTILINE)
    default = re.search(r"^    default ([01]);$", map_text, re.MULTILINE)
    assert default is not None, map_text
    for caseless, pattern in regexes:
        if re.search(pattern, host or "", re.IGNORECASE if caseless else 0):
            return True
    return default.group(1) == "1"


def _python_hosts(value: str | None) -> list[str]:
    """Python の Web が ALLOWED_HOSTS から作る並び（webapp/security.py の load_allowed_hosts）。"""
    from webapp.security import load_allowed_hosts

    with patch.dict(os.environ):
        os.environ.pop("ALLOWED_HOSTS", None)
        if value is not None:
            os.environ["ALLOWED_HOSTS"] = value
        return load_allowed_hosts()


def _python_answer(hosts: list[str], host: str | None) -> str:
    """starlette の TrustedHostMiddleware が、その Host を通すか（allow・refuse・redirect）。"""
    from starlette.middleware.trustedhost import TrustedHostMiddleware

    reached: list[bool] = []
    sent: list[dict] = []

    async def app(scope, receive, send):
        """通ったら印を付ける（答えは返さない）。"""
        reached.append(True)

    async def receive():
        """本文の無い要求。"""
        return {"type": "http.request", "body": b"", "more_body": False}

    async def send(message):
        """断ったときの答えを控える。"""
        sent.append(message)

    headers = [] if host is None else [(b"host", host.encode("latin-1"))]
    scope = {
        "type": "http",
        "http_version": "1.1",
        "method": "GET",
        "scheme": "http",
        "path": "/",
        "raw_path": b"/",
        "root_path": "",
        "query_string": b"",
        "headers": headers,
        "server": ("testserver", 80),
    }
    asyncio.run(TrustedHostMiddleware(app, allowed_hosts=hosts)(scope, receive, send))
    if reached:
        return "allow"
    return "redirect" if sent and sent[0]["status"] in (301, 302, 307, 308) else "refuse"


class AllowedHostsMapTests(unittest.TestCase):
    """許すホストの map が、Python の TrustedHostMiddleware と同じ Host を許し、同じ Host を断ること。"""

    def test_the_map_decides_like_trusted_host_middleware(self):
        """同じ ALLOWED_HOSTS・同じ Host で、許すか断るかが Python と同じこと。

        違うと、nginx が返す index.html や /static だけが 400 になる（または Python が断る Host を通す）。
        比べる相手は、入っている starlette（requirements.txt の 1.10.0）。Host を `host[:数字のポート]` として
        読む・形の違う Host は断る・大文字小文字を問わない・*. は終わりで比べる・[ ] で囲んだ IP は囲みごと
        比べる・. や $ はその文字だけに合う、をまとめて確かめる（www への 307 と、IPv6 として正しくない
        項目は、別のテスト）。

        最初は starlette 1.6 のソース（: で割るだけ・大文字小文字を区別）を読んで写していて、このテストが
        8 か所で落ちて分かった（2026-11-30）。
        """
        for value in HOST_CONFIGS:
            done, text, _ = _run_hosts(value)
            self.assertEqual(done.returncode, 0, f"{value!r}: {done.stderr}")
            assert text is not None
            hosts = _python_hosts(value)
            for host in HOST_HEADERS:
                with self.subTest(allowed=value, host=host):
                    python = _python_answer(hosts, host)
                    if python == "redirect":
                        self.assertFalse(_nginx_allows(text, host))
                    else:
                        self.assertEqual(_nginx_allows(text, host), python == "allow")

    def test_www_redirect_is_answered_with_400(self):
        """www.example.com だけを許すとき、Host: example.com を、Python は www へ回し、nginx は 400 にすること。

        本番の ALLOWED_HOSTS に www. の項目は無いので起きない。写していないことをここに残す
        （script の説明の「Python と変えたところ」と同じ）。
        """
        done, text, _ = _run_hosts("www.example.com")
        self.assertEqual(done.returncode, 0, done.stderr)
        assert text is not None
        self.assertEqual(_python_answer(_python_hosts("www.example.com"), "example.com"), "redirect")
        self.assertFalse(_nginx_allows(text, "example.com"))

    def test_a_bracketed_entry_is_not_checked_as_an_address(self):
        """[1:2]（IPv6 として読めない）を許すホストに書いたとき、Python はどの Host も通さず、nginx はその書き方の
        Host を通すこと。

        script は [ ] の中の文字（16 進・:・.）しか確かめない（sh で IPv6 を読み切らない）。書き間違えた項目
        そのままの Host が通るだけで、本番の ALLOWED_HOSTS に [ ] の項目は無い。写していないことをここに残す。
        """
        done, text, _ = _run_hosts("[1:2],localhost")
        self.assertEqual(done.returncode, 0, done.stderr)
        assert text is not None
        self.assertEqual(_python_answer(_python_hosts("[1:2],localhost"), "[1:2]"), "refuse")
        self.assertTrue(_nginx_allows(text, "[1:2]"))
        self.assertFalse(_nginx_allows(text, "[1:3]"))

    def test_an_ipvfuture_entry_is_left_out(self):
        """[v1.fe]（IP の将来の書き方）を許すホストに書いたとき、Python はその Host を通し、nginx は断ること。

        starlette の Host の読み方は [v<16 進>.…] の形も受けるが、使われていない書き方なので script は書かない
        （標準エラーに出す）。断る側に倒れるだけで、本番の ALLOWED_HOSTS には無い。写していないことをここに残す。
        """
        done, text, _ = _run_hosts("[v1.fe],localhost")
        self.assertEqual(done.returncode, 0, done.stderr)
        assert text is not None
        self.assertIn("書かない", done.stderr)
        self.assertEqual(_python_answer(_python_hosts("[v1.fe],localhost"), "[v1.fe]"), "allow")
        self.assertFalse(_nginx_allows(text, "[v1.fe]"))
        self.assertTrue(_nginx_allows(text, "localhost"))

    def test_bad_wildcards_stop_both(self):
        """* の書き方の誤りで、Python は起動時に止まり（assert）、script も止まって map を書かないこと。"""
        from starlette.middleware.trustedhost import TrustedHostMiddleware

        for value in INVALID_HOST_CONFIGS:
            with self.subTest(value):
                with self.assertRaises(AssertionError):
                    TrustedHostMiddleware(None, allowed_hosts=_python_hosts(value))
                done, text, left = _run_hosts(value)
                self.assertNotEqual(done.returncode, 0)
                self.assertIn("*", done.stderr)
                self.assertIsNone(text)
                self.assertEqual(left, [])

    def test_unusable_entries_are_left_out_without_being_copied(self):
        """引用符・空白・; などを含む項目は map に書かず（設定を壊さない）、ほかの項目は効くこと。"""
        done, text, left = _run_hosts(UNUSABLE_HOST_CONFIG)
        self.assertEqual(done.returncode, 0, done.stderr)
        assert text is not None
        for raw in ('a"b', "c d", "e;f", "{g}"):
            self.assertNotIn(raw, text)
        self.assertIn("書かない", done.stderr)
        self.assertTrue(_nginx_allows(text, "localhost"))
        self.assertFalse(_nginx_allows(text, "evil.example"))
        self.assertEqual(left, [HOSTS_MAP])

    def test_the_map_is_where_the_template_reads_it(self):
        """script が書く場所と、テンプレートが include する場所が同じこと（違えば nginx が起動しない）。"""
        dockerfile = DOCKERFILE.read_text(encoding="utf-8")
        self.assertIn(f"include /tmp/nginx/{HOSTS_MAP};", TEMPLATE.read_text(encoding="utf-8"))
        self.assertIn("NGINX_ENVSUBST_OUTPUT_DIR=/tmp/nginx", dockerfile)
        self.assertIn("25-sycs-web-hosts.sh /docker-entrypoint.d/", dockerfile)


# ======================================================================
# nginx の設定に書いた値と、Python の値
# ======================================================================
def _app_assignments() -> dict[str, ast.expr]:
    """webapp/app.py の、名前 1 つへの代入（import すると環境変数を読むので、文字のまま読む）。"""
    tree = ast.parse(APP_PY.read_text(encoding="utf-8"))
    found: dict[str, ast.expr] = {}
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            found[node.targets[0].id] = node.value
    return found


def _app_constant(name: str) -> object:
    """webapp/app.py の、文字や集合の定数。"""
    return ast.literal_eval(_app_assignments()[name])


def _manifest_cache_control() -> str:
    """manifest の Cache-Control（_cache_headers に、PURITY_OPTIONS_CACHE_SECONDS の既定を渡したもの）。"""
    tree = ast.parse(APP_PY.read_text(encoding="utf-8"))
    function = next(n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == "_cache_headers")
    namespace: dict = {}
    exec(compile(ast.Module(body=[function], type_ignores=[]), str(APP_PY), "exec"), namespace)
    call = _app_assignments()["PURITY_OPTIONS_CACHE_SECONDS"]
    assert isinstance(call, ast.Call)
    return namespace["_cache_headers"](ast.literal_eval(call.args[1]))["Cache-Control"]


def _python_security_headers() -> dict[str, str]:
    """SecurityHeadersMiddleware が答えに付ける見出し（名前は小文字）。"""
    from starlette.responses import Response

    from webapp.security import SecurityHeadersMiddleware

    async def call_next(_request):
        """中身の無い答え。"""
        return Response("")

    response = asyncio.run(SecurityHeadersMiddleware(None).dispatch(None, call_next))
    return {name: value for name, value in response.headers.items() if name != "content-length"}


def _excluded_types() -> tuple[set[str], set[str]]:
    """starlette の GZipMiddleware が圧縮しない型（そのままの型, 「x/*」の x）。"""
    from starlette.middleware.gzip import DEFAULT_EXCLUDED_CONTENT_TYPES

    exact = {kind for kind in DEFAULT_EXCLUDED_CONTENT_TYPES if not kind.endswith("/*")}
    prefixes = {kind[:-2] for kind in DEFAULT_EXCLUDED_CONTENT_TYPES if kind.endswith("/*")}
    return exact, prefixes


class NginxConfigMatchesPythonTests(unittest.TestCase):
    """nginx の設定に書き写した値が、Python の Web の値と同じこと（写し間違いと、片方だけの変更を捕まえる）。"""

    @classmethod
    def setUpClass(cls) -> None:
        """テンプレートを読む。"""
        cls.template = TEMPLATE.read_text(encoding="utf-8")

    def test_security_headers_match_the_middleware(self):
        """nginx が付ける 8 つの見出しが、SecurityHeadersMiddleware と同じ名前・同じ値であること。"""
        pattern = re.compile(r'^add_header (\S+) "([^"]*)" always;$')
        nginx = {}
        for line in SECURITY_HEADERS.read_text(encoding="utf-8").splitlines():
            found = pattern.match(line)
            if found:
                nginx[found.group(1).lower()] = found.group(2)
        self.assertEqual(nginx, _python_security_headers())

    def test_reserved_prefixes_match_the_app(self):
        """予約の 404 の正規表現の名前が、webapp/app.py の RESERVED_TOP_LEVEL_PATHS と同じこと。

        足りないと、その名前の下が受け皿（index.html）になる。多いと、受け皿のはずの経路が 404 になる。
        """
        found = re.search(r"location ~ \^/\(([^)]*)\)\(/\|\$\) \{", self.template)
        assert found is not None
        names = {part.replace("\\", "") for part in found.group(1).split("|")}
        self.assertEqual(names, _app_constant("RESERVED_TOP_LEVEL_PATHS"))

    def test_static_cache_control_matches_the_app(self):
        """/static の Cache-Control（版つきは 1 年・版なしは 5 分）が、VersionedStaticFiles と同じ文であること。

        Range に答える 206 にも同じ文を付ける（Python は、206 にする前の答えに付けるので、206 にも付いている。
        最初は付けない設定にしていて、基準との突き合わせで分かった）。
        """
        for status in ("200", "206"):
            with self.subTest(status=status):
                immutable = re.search(rf'"{status}:1" "([^"]*)";', self.template)
                default = re.search(rf'"{status}:0" "([^"]*)";', self.template)
                assert immutable is not None and default is not None
                self.assertEqual(immutable.group(1), _app_constant("STATIC_IMMUTABLE_CACHE_CONTROL"))
                self.assertEqual(default.group(1), _app_constant("STATIC_DEFAULT_CACHE_CONTROL"))

    def test_static_405_allow_matches_starlette(self):
        """/static の 405 に付ける Allow が、入っている starlette の StaticFiles と同じこと。

        starlette 1.6 までは付けず、1.10.0 は「GET, HEAD」を付ける。版が変わったら、ここで分かる。
        """
        from starlette.exceptions import HTTPException
        from starlette.staticfiles import StaticFiles

        scope = {"type": "http", "method": "POST", "path": "/styles.css", "root_path": "", "headers": []}
        with self.assertRaises(HTTPException) as caught:
            asyncio.run(StaticFiles(directory=str(STATIC))(scope, None, None))
        self.assertEqual(caught.exception.status_code, 405)
        block = re.search(r"location @sycs_web_static_not_allowed \{(.*?)\n    \}", self.template, re.DOTALL)
        assert block is not None
        self.assertEqual(
            re.findall(r'add_header Allow "([^"]*)" always;', block.group(1)),
            [(caught.exception.headers or {}).get("Allow")],
        )

    def test_unknown_extensions_get_the_type_starlette_gives(self):
        """型の分からない拡張子に付ける型が、入っている starlette の FileResponse と同じこと。

        starlette 1.6 までは text/plain、1.10.0 は application/octet-stream。Python 3.13 の mimetypes は
        .woff・.woff2 を知らないので、Web のフォントがこの型で出る（基準との突き合わせで分かった）。
        """
        from starlette.responses import FileResponse

        static_types = _load(NGINX / "static_types.py", "nginx_static_types")
        with tempfile.TemporaryDirectory(prefix="unknown-type-test-") as tmp:
            path = Path(tmp) / "file.sycs-unknown-extension"
            path.write_bytes(b"x")
            python = FileResponse(path).media_type
            rendered = static_types.render([tmp])
        self.assertEqual(static_types.UNKNOWN_TYPE, python)
        self.assertIn(f"default_type {python};", rendered)

    def test_shell_cache_control_matches_the_app(self):
        """index.html・sw.js の no-store と、manifest の 1 時間が、webapp/app.py と同じ文であること。"""
        values = re.findall(r'add_header Cache-Control "([^"$]*)" always;', self.template)
        no_store = [value for value in values if "no-store" in value]
        self.assertEqual(no_store, [_app_constant("NO_STORE_CACHE_CONTROL")] * 2)
        self.assertIn(_manifest_cache_control(), values)

    def test_vary_exclusions_match_starlette(self):
        """Vary を付けない型が、starlette の DEFAULT_EXCLUDED_CONTENT_TYPES と同じこと。

        starlette の版が変わって型が増えると、Python は Vary を付けなくなるのに nginx は付け続ける。
        """
        exact, prefixes = _excluded_types()
        listed = re.search(r'"~\*\^\(([^)]*)\)\(;\|\$\)" "";', self.template)
        wild = re.search(r'"~\*\^\(([^)]*)\)/" "";', self.template)
        assert listed is not None and wild is not None
        self.assertEqual({part.replace("\\", "") for part in listed.group(1).split("|")}, exact)
        self.assertEqual(set(wild.group(1).split("|")), prefixes)

    def test_gzip_types_follow_starlette(self):
        """圧縮する型に、焼き込むファイルの型と JSON・text が全部入り、starlette が圧縮しない型が無いこと。

        型の名前は static_types.py と同じく Python の mimetypes に聞く（nginx の型の表と同じ）。
        text/html は nginx がいつも圧縮するので、書かない（書くと nginx が警告を出す）。
        """
        found = re.search(r"^gzip_types (.*);$", GZIP_CONF.read_text(encoding="utf-8"), re.MULTILINE)
        assert found is not None
        listed = set(found.group(1).split())
        exact, prefixes = _excluded_types()

        def excluded(kind: str) -> bool:
            """starlette が圧縮しない型か。"""
            return kind in exact or kind.split("/", 1)[0] in prefixes

        static_types = _load(NGINX / "static_types.py", "nginx_static_types")
        extensions = static_types.extensions([STATIC])
        served = {mimetypes.guess_type("x." + ext)[0] or static_types.UNKNOWN_TYPE for ext in extensions}
        needed = served | {"application/json", "text/plain", "application/javascript", "application/manifest+json"}
        missing = sorted(kind for kind in needed - {"text/html"} if not excluded(kind) and kind not in listed)
        self.assertEqual(sorted(kind for kind in listed if excluded(kind)), [])
        self.assertNotIn("text/html", listed)
        self.assertEqual(missing, [])

    def test_every_included_file_is_copied_into_the_image(self):
        """テンプレートと include の中で読む /etc/nginx/sycs-web-*.conf を、Dockerfile が全部焼き込むこと。"""
        texts = [self.template] + [path.read_text(encoding="utf-8") for path in NGINX.glob("sycs-web-*.conf")]
        included = set()
        for text in texts:
            included.update(re.findall(r"include /etc/nginx/(sycs-web-[a-z-]+\.conf);", text))
        self.assertTrue(included)
        dockerfile = DOCKERFILE.read_text(encoding="utf-8")
        for name in sorted(included):
            self.assertIn(f"docker/nginx/{name}", dockerfile)
            self.assertTrue((NGINX / name).is_file(), name)


# ======================================================================
# docker/nginx/web_golden.py（nginx の答えと基準の突き合わせ）
# ======================================================================
def _expected(body: bytes = b"hello") -> dict:
    """基準の答え 1 つ（web_shell の 1 つと同じ形）。"""
    return {
        "status": 200,
        "headers": [
            ["cache-control", "no-store"],
            ["content-length", str(len(body))],
            ["content-type", "text/plain; charset=utf-8"],
            ["etag", "<mtime>"],
            ["vary", "Accept-Encoding"],
        ],
        "body_length": len(body),
        "body_sha256": hashlib.sha256(body).hexdigest(),
    }


NGINX_PAIRS = [
    ("cache-control", "no-store"),
    ("content-length", "5"),
    ("content-type", "text/plain; charset=utf-8"),
    ("vary", "Accept-Encoding"),
    ("date", "Mon, 30 Nov 2026 01:00:00 GMT"),
    ("server", "nginx"),
    ("etag", '"6766f0a2-5"'),
    ("last-modified", "Mon, 30 Nov 2026 00:00:00 GMT"),
]


class WebGoldenCompareTests(unittest.TestCase):
    """突き合わせの道具が、食い違いを見落とさず、決めた違い（ETag など）だけを見逃すこと。

    道具が甘いと、smoke.sh は nginx の答えが Python と違っても通り、「基準と同じ」と言えなくなる。
    """

    @classmethod
    def setUpClass(cls) -> None:
        """道具を読み込む。"""
        cls.golden = _load(NGINX / "web_golden.py", "nginx_web_golden")

    def _compare(self, pairs: list, body: bytes = b"hello", status: int = 200, override: dict | None = None) -> list:
        """基準の答え（_expected）と、作った nginx の答えを比べる。"""
        return self.golden.compare(_expected(), (status, pairs, body), override or {})

    def test_the_same_answer_passes(self):
        """同じ答えなら食い違いが無いこと（日付・サーバー名・ETag・Last-Modified の違いは見ない）。"""
        self.assertEqual(self._compare(NGINX_PAIRS), [])

    def test_a_different_status_is_reported(self):
        """状態の違いを捕まえること。"""
        self.assertEqual(len(self._compare(NGINX_PAIRS, status=404)), 1)

    def test_a_different_or_missing_header_is_reported(self):
        """見出しの値の違いと、無い見出しを捕まえること。"""
        changed = [(name, "public" if name == "cache-control" else value) for name, value in NGINX_PAIRS]
        missing = [(name, value) for name, value in NGINX_PAIRS if name != "vary"]
        self.assertEqual(len(self._compare(changed)), 1)
        self.assertEqual(len(self._compare(missing)), 1)

    def test_an_unexpected_header_is_reported(self):
        """基準に無い見出しと、同じ見出しが 2 つあるのを捕まえること（決めた NGINX_EXTRA のほか）。"""
        self.assertEqual(len(self._compare([*NGINX_PAIRS, ("x-extra", "1")])), 1)
        self.assertEqual(len(self._compare([*NGINX_PAIRS, ("vary", "Accept-Encoding")])), 1)

    def test_a_different_body_is_reported(self):
        """本文の違いを捕まえること。"""
        self.assertEqual(len(self._compare(NGINX_PAIRS, body=b"hellO")), 1)

    def test_a_gzip_answer_is_decoded_before_comparing(self):
        """nginx が圧縮した本文は戻してから比べ、圧縮した答えの Accept-Ranges の有無は見ないこと。"""
        expected = _expected()
        expected["headers"] = [
            ["accept-ranges", "bytes"],
            ["content-encoding", "gzip"],
            ["content-type", "text/plain; charset=utf-8"],
            ["vary", "Accept-Encoding"],
        ]
        pairs = [
            ("content-encoding", "gzip"),
            ("content-type", "text/plain; charset=utf-8"),
            ("vary", "Accept-Encoding"),
            ("transfer-encoding", "chunked"),
        ]
        self.assertEqual(self.golden.compare(expected, (200, pairs, gzip.compress(b"hello")), {}), [])
        self.assertEqual(len(self.golden.compare(expected, (200, pairs, b"not gzip"), {})), 2)

    def test_overrides_limit_what_is_compared(self):
        """例の "nginx" の status は状態だけを、ignore_headers は書いた見出しを除いて比べること。"""
        only_status = {"status": 404, "why": "x"}
        self.assertEqual(self._compare([], body=b"", status=404, override=only_status), [])
        self.assertEqual(len(self._compare([], body=b"", status=200, override=only_status)), 1)
        missing = [(name, value) for name, value in NGINX_PAIRS if name != "vary"]
        self.assertEqual(self._compare(missing, override={"ignore_headers": ["vary"], "why": "x"}), [])

    def test_a_document_for_other_hosts_is_refused(self):
        """基準を作ったときの許すホストと、nginx に渡した並びが違えば止まること。"""
        document = {"env": {"ALLOWED_HOSTS": "testserver"}, "base_url": "http://testserver", "cases": [{}]}
        with self.assertRaises(SystemExit):
            self.golden.check_document("http://127.0.0.1:9", "localhost", document, "x")

    def test_an_unreachable_nginx_is_a_failure(self):
        """nginx に尋ねられなかった要求は、食い違いとして数えること（黙って飛ばさない）。"""
        step = {"request": {"method": "GET", "target": "/", "headers": []}, "response": _expected()}
        document = {
            "env": {"ALLOWED_HOSTS": "x"},
            "base_url": "http://testserver",
            "cases": [{"name": "one", "nginx": {"status": 200, "why": "例"}, "steps": [step]}],
        }
        checked, failures, notes = self.golden.check_document("http://127.0.0.1:9", "x", document, "t")
        self.assertEqual(checked, 0)
        self.assertEqual(len(failures), 1)
        self.assertEqual(notes, ["t one: 例"])

    def test_main_needs_arguments_and_the_documents(self):
        """引数が足りなければ 2 で終わり、基準のファイルが無ければ止まること（CI が作る前に回したとき）。"""
        self.assertEqual(self.golden.main(["http://127.0.0.1:9"]), 2)
        with self.assertRaises(SystemExit):
            self.golden.main(["http://127.0.0.1:9", "x", str(FIXTURES / "no-such" / "expected.json")])


# ======================================================================
# 基準の例の文書（static_files・web_shell）
# ======================================================================
class NginxFixtureCasesTests(unittest.TestCase):
    """基準の例の文書の形。道具は回さない（回すのは CI の「基準」）。"""

    @classmethod
    def setUpClass(cls) -> None:
        """例の文書と、道具の共通部分を読む。"""
        cls.documents = {
            name: json.loads((FIXTURES / name / "cases.json").read_text(encoding="utf-8"))
            for name in ("static_files", "web_shell")
        }
        cls.served = _load(FIXTURES / "nginx_served.py", "nginx_served_fixture")

    def test_requests_are_complete(self):
        """要求ごとに method と target（/ から始まる）があり、expect_status は整数、見出しは文字であること。"""
        for name, document in self.documents.items():
            for case in document["cases"]:
                self.assertTrue(case["requests"], case["name"])
                for request in case["requests"]:
                    with self.subTest(document=name, case=case["name"]):
                        self.assertIn(request["method"], {"GET", "HEAD", "POST", "PUT"})
                        self.assertTrue(request["target"].startswith("/"))
                        self.assertIsInstance(request.get("expect_status", 0), int)
                        for key, value in (request.get("headers") or {}).items():
                            self.assertEqual(key, key.lower())
                            self.assertIsInstance(value, str)

    def test_names_are_unique_and_leave_room_for_generated_cases(self):
        """例の名前が重ならず、道具が足す例の頭（file:・gzip:）を使っていないこと。"""
        for name, document in self.documents.items():
            names = [case["name"] for case in document["cases"]]
            self.assertEqual(len(names), len(set(names)), name)
            self.assertEqual([n for n in names if n.startswith(("file:", "gzip:"))], [], name)

    def test_overrides_say_why(self):
        """nginx をわざと Python と違えた例には、理由と、比べ方（status か ignore_headers）があること。"""
        for name, document in self.documents.items():
            for case in document["cases"]:
                if "nginx" in case:
                    with self.subTest(document=name, case=case["name"]):
                        self.served.check_override(case)
                        self.assertTrue({"status", "ignore_headers"} & set(case["nginx"]))

    def test_every_static_file_gets_a_case(self):
        """道具が webapp/static の全部のファイルと、全部の拡張子の gzip の例を足すこと。"""
        generator = _load(FIXTURES / "static_files" / "generate.py", "nginx_static_files_fixture")
        cases = generator.file_cases()
        files = [path for path in STATIC.rglob("*") if path.is_file()]
        suffixes = {path.suffix.lower() for path in files}
        self.assertEqual(len([c for c in cases if c["name"].startswith("file:")]), len(files))
        self.assertEqual({c["name"][len("gzip:") :] for c in cases if c["name"].startswith("gzip:")}, suffixes)

    def test_bodies_become_hashes_and_mtime_headers_are_masked(self):
        """道具が、本文を sha256 と長さにし（大きい本文は残さない）、ETag と Last-Modified の値を印に替えること。

        値を残すと、checkout のたびに mtime が変わり、CI の「基準」が作るたびに差分を出す。
        """
        headers = [["etag", '"1"'], ["last-modified", "x"], ["vary", "a"]]
        big = {"status": 200, "headers": headers, "body": "a" * 2000}
        small = {"status": 404, "headers": [], "body": '{"detail":"Not Found"}'}
        binary = {"status": 200, "headers": [], "body_base64": "AAEC"}
        for response in (big, small, binary):
            self.served.summarize(response)
        self.assertNotIn("body", big)
        self.assertEqual(big["body_length"], 2000)
        self.assertEqual(big["body_sha256"], hashlib.sha256(b"a" * 2000).hexdigest())
        self.assertEqual(big["headers"], [["etag", "<mtime>"], ["last-modified", "<mtime>"], ["vary", "a"]])
        self.assertEqual(small["body"], '{"detail":"Not Found"}')
        self.assertEqual((binary["body_length"], "body_base64" in binary), (3, False))

    def test_unreadable_overrides_stop_the_generator(self):
        """理由の無い・知らない鍵の・形の違う "nginx" で、道具が止まること。"""
        for override in (
            {"status": 404},
            {"status": 404, "why": "x", "skip": True},
            {"status": "404", "why": "x"},
            {"ignore_headers": ["Accept-Ranges"], "why": "x"},
        ):
            with self.subTest(override):
                with self.assertRaises(SystemExit):
                    self.served.check_override({"name": "bad", "nginx": override})

    def test_every_reserved_prefix_is_asked(self):
        """web_shell が、予約の先頭を全部尋ねること（api は上流へ回すので除く）。"""
        reserved = _app_constant("RESERVED_TOP_LEVEL_PATHS")
        assert isinstance(reserved, set)
        asked = set()
        for case in self.documents["web_shell"]["cases"]:
            for request in case["requests"]:
                asked.add(request["target"].split("?", 1)[0].split("/")[1])
        self.assertEqual(sorted(reserved - {"api"} - asked), [])


if __name__ == "__main__":
    unittest.main()
