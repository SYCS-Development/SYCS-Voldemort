//! 配信の経路（`/dlaudio/health`・`/dlaudio/files/<guild_id>/<token>`・`/dlaudio/info/<guild_id>/<token>`）。
//!
//! 本番の Python では、`services/djaudio_cdn.py` の `dlaudio_router` が管理画面のアプリ（`webapp_admin/app.py`）に
//! 入っていて、答えはその層を全部通ったものになる。ここはその層を、外から順に同じに写している。
//!
//! 1. セッション（starlette の `SessionMiddleware`。いちばん外）。配信はセッションを使わないが、管理画面の
//!    セッションの見張り（`session_serialization_guard_middleware`）がセッションに触るので、答えには必ず
//!    `Vary: Cookie` が付く。レート制限（slowapi の `SlowAPIMiddleware`）もこの内側にあるが、既定の 1 分 300 回は
//!    この経路には効いていない（基準の「回数の制限」で 301 回目も 410）。なので Rust も数えない
//! 2. セキュリティの見出し（`_apply_security_headers`。CSP・X-Frame-Options など。`FLASK_SECURE_COOKIES` なら HSTS）
//! 3. 数（`metrics_middleware`。`requests_total`・`http_responses_total`。拾えなかった例外は `exceptions_total` と 500）
//! 4. 経路（Starlette の引き方。戻したパスで引き、`$` は末尾の改行 1 つの前でも当たる。メソッド違いは 405、
//!    末尾の `/` の違いは 307 で付け替え先へ、どれでもなければ 404）
//! 5. 本体（`serve_file`・`file_info`。断るときは HTTPException → `_http_exception_response` → `_error_response`）
//!
//! **ファイルは、まず受け渡しの DB（`sycs_runtime`）の表を見る**（[`App::answer`]。`sycs_core::db::djaudio`。Bot が
//! 札と 1MiB の塊を入れる）。表に札があれば、確かめたあと（印の形 → 札 → 期限 → guild。古い置き場と同じ順）、
//! 塊を 1 つずつ短い問い合わせで読んで流す（[`ChunkBody`]。遅い相手でも DB の接続を持ち続けない）。見出しは
//! Content-Type・Content-Disposition（古い置き場と同じ書き方）・Content-Length・`Accept-Ranges: bytes`・ETag
//! （nginx と同じ形 `"<作った時刻の16進>-<大きさの16進>"`）・Last-Modified・`X-Accel-Buffering: no`（nginx に溜めさせない）。
//! Range は 1 区間だけ（[`parse_range`]。複数の区間は 200 で全部）、If-None-Match・If-Modified-Since で 304、
//! If-Range も見る。**期限切れでも消さない**（410 を返すだけ。消すのは Bot の掃除だけ）。
//!
//! 表に札が無ければ、古い置き場（[`App::respond`]。DB へ移す前に作ったリンク）を見る。そちらは中身を送らず、
//! `X-Accel-Redirect` で nginx の内側の場所（[`ACCEL_PREFIX`]）を指し、nginx が置き場から送る（Range・大きいファイル・
//! つなぎ直しは nginx に任せる）。Content-Type と Content-Disposition は nginx がそのまま使い、セキュリティの見出しは
//! nginx の設定が写す（`docker/nginx/sycs.conf.template`）。ファイルの大きさ・日付・ETag は nginx が付けるので、
//! Python（starlette の FileResponse）とは ETag の値だけが違う。
//!
//! DB に届かないとき: 古い置き場にそのリンクの情報があれば古い置き場から答え、無ければ 503 の案内（リンクが正しいか・
//! 期限内かを確かめられないので、410 とは言わない）。起動は止めない。
//!
//! Python と違うところ: `/dlaudio/` の外のパスには、管理画面のページの代わりに JSON の 404 を返す（nginx は
//! `/dlaudio/` の下しかここへ回さない）。

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::Stream;
use serde_json::{Map, Value, json};
use sycs_core::db::djaudio::{Entry, Store};
use sycs_core::env::Env;
use sycs_core::metrics::Reporter;
use sycs_web::metrics::HttpMetrics;
use sycs_web::proxy::{self, Forwarded, TrustedHosts};
use tracing::{error, info, warn};

use crate::cache::{self, Cache, Crash};
use crate::page;
use crate::python;

/// nginx の内側の場所（`internal`）。ここに `<token><拡張子>` を足したものを `X-Accel-Redirect` で返すと、nginx が
/// 置き場（`DJAUDIO_CACHE_DIR`）のそのファイルを送る。nginx の設定の `location /_sycs_djaudio/` と同じであること。
pub const ACCEL_PREFIX: &str = "/_sycs_djaudio/";
/// 置き場の既定（Python の config と Bot と同じ）。
pub const DEFAULT_CACHE_DIR: &str = "/app/data/djaudio_cache";
/// 数のラベル（`app="cdn"`）とログの名前（`cdn.log`・`cdn.jsonl`）。Python の `cdn_main.py` と同じ名前。
pub const APP_NAME: &str = "cdn";
/// DB に札を尋ねるのを待つ上限（過ぎたら届かないとみなす）。
pub const DB_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
/// 塊を 1 つ読むのを待つ上限（過ぎたら、その答えを途中で切る）。
pub const DB_CHUNK_TIMEOUT: Duration = Duration::from_secs(30);

/// 管理画面の CSP（`_apply_security_headers`。配信の応答にも付いている）。
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self' https://static.cloudflareinsights.com; \
     style-src 'self'; img-src 'self' https://cdn.discordapp.com data:; font-src 'self'; \
     connect-src 'self' https://static.cloudflareinsights.com; base-uri 'none'; form-action 'self'; \
     frame-ancestors 'none'";
/// Starlette の `RedirectResponse` が `Location` を逃がすときに残す記号。
const LOCATION_SAFE: &str = ":/%#?=@[]!$&'()*+,;";

/// 設定（環境変数）。
#[derive(Clone, Debug)]
pub struct Config {
    /// 古い置き場（`DJAUDIO_CACHE_DIR`。Bot と同じボリューム。読むだけ〔期限切れは消さない〕）。
    pub cache_dir: PathBuf,
    /// `FLASK_SECURE_COOKIES`（真なら HSTS を付ける。管理画面と同じ変数）。
    pub secure_cookies: bool,
    /// 信頼するプロキシ（`TRUSTED_PROXY_CIDRS`）。
    pub trusted: TrustedHosts,
}

impl Config {
    /// 環境変数から読む。
    pub fn from_env(env: &Env) -> Self {
        Self {
            cache_dir: env.path("DJAUDIO_CACHE_DIR", DEFAULT_CACHE_DIR),
            secure_cookies: env.boolean("FLASK_SECURE_COOKIES", false),
            trusted: proxy::trusted_from_process(),
        }
    }
}

/// いまの時刻（UNIX 時間の秒）を返すもの。テストでは止める。
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// 本当の時刻（Python の `datetime.now(timezone.utc).timestamp()` と同じく、マイクロ秒まで）。
pub fn system_clock() -> Clock {
    Arc::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_micros() as f64 / 1e6)
    })
}

/// 届いたリクエスト（答えを決めるのに使うものだけ）。
#[derive(Clone, Debug)]
pub struct Incoming {
    /// メソッド。
    pub method: Method,
    /// 戻す前のパス（`?` より前）。
    pub path: String,
    /// `?` より後（無ければ `None`）。
    pub query: Option<String>,
    /// 見出し。
    pub headers: HeaderMap,
    /// 直接つないできた相手（分からなければ `None`）。
    pub peer: Option<IpAddr>,
}

impl Incoming {
    /// axum のリクエストから作る（接続元は `ConnectInfo`）。
    pub fn from_request(request: &Request) -> Self {
        let uri = request.uri();
        Self {
            method: request.method().clone(),
            path: uri.path().to_string(),
            query: uri.query().map(str::to_string),
            headers: request.headers().clone(),
            peer: request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|info| info.0.ip()),
        }
    }
}

/// 返す答え（状態・見出し・本文）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    /// 状態。
    pub status: u16,
    /// 見出し（名前は小文字）。
    pub headers: Vec<(&'static str, String)>,
    /// 本文。
    pub body: Vec<u8>,
}

impl Reply {
    /// その名前の見出し。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.as_str())
    }

    /// 見出しを置き換える（Python の `response.headers[name] = value`）。
    fn set(&mut self, name: &'static str, value: &str) {
        self.headers.retain(|(n, _)| *n != name);
        self.headers.push((name, value.to_string()));
    }
}

impl IntoResponse for Reply {
    fn into_response(self) -> Response {
        build_response(self.status, self.headers, Body::from(self.body))
    }
}

/// 状態・見出し・本文から axum の答えを作る。
fn build_response(status: u16, headers: Vec<(&'static str, String)>, body: Body) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() =
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    for (name, value) in headers {
        match HeaderValue::from_bytes(value.as_bytes()) {
            Ok(value) => {
                response.headers_mut().append(name, value);
            }
            Err(_) => warn!("見出し {name} に入れられない文字があったので落としました"),
        }
    }
    response
}

/// 返す答え。全部を手元に持つもの（[`Reply`]）か、DB から塊ずつ流すもの（見出しと [`ChunkBody`]）。
#[derive(Debug)]
pub enum Answer {
    /// 全部を手元に持つ答え。
    Whole(Reply),
    /// 見出し（`head.body` は使わない）と、DB から流す本文。
    Stream {
        /// 状態と見出し。
        head: Reply,
        /// 流す本文。
        body: ChunkBody,
    },
}

impl Answer {
    /// 状態と見出し。
    pub fn head(&self) -> &Reply {
        match self {
            Self::Whole(reply) | Self::Stream { head: reply, .. } => reply,
        }
    }
}

impl IntoResponse for Answer {
    fn into_response(self) -> Response {
        match self {
            Self::Whole(reply) => reply.into_response(),
            Self::Stream { head, body } => build_response(
                head.status,
                head.headers,
                Body::from_stream(body.into_stream()),
            ),
        }
    }
}

/// DB から流す本文（札の塊を、`start` バイト目から `end` バイト目の手前まで）。
///
/// 塊は 1 つずつ短い問い合わせで読む（[`DB_CHUNK_TIMEOUT`]）。読めない・短いときは、そこで答えを途中で切る
/// （Content-Length に届かないので、相手には壊れたダウンロードとして見える。見出しはもう送ってある）。
#[derive(Clone, Debug)]
pub struct ChunkBody {
    store: Store,
    token: String,
    chunk_size: u64,
    start: u64,
    end: u64,
}

impl ChunkBody {
    /// 流す範囲（`start` から `end` の手前まで）。
    pub fn range(&self) -> (u64, u64) {
        (self.start, self.end)
    }

    /// 全部を読む（テストが中身を確かめるのに使う。流すのと同じ読み方）。
    pub async fn read_all(self) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut at = self.start;
        while at < self.end {
            let piece = self.piece(at).await?;
            at += piece.len() as u64;
            out.extend_from_slice(&piece);
        }
        Ok(out)
    }

    /// `at` バイト目から、その塊の終わり（か範囲の終わり）まで。
    async fn piece(&self, at: u64) -> io::Result<Vec<u8>> {
        let chunk_size = self.chunk_size.max(1);
        let want = (chunk_size - at % chunk_size).min(self.end - at);
        let too_big = |_| io::Error::new(io::ErrorKind::InvalidInput, "塊の位置が大きすぎる");
        let seq = i32::try_from(at / chunk_size).map_err(too_big)?;
        let offset = i32::try_from(at % chunk_size).map_err(too_big)?;
        let len = i32::try_from(want).map_err(too_big)?;
        let read = tokio::time::timeout(
            DB_CHUNK_TIMEOUT,
            self.store.chunk_part(&self.token, seq, offset, len),
        )
        .await;
        match read {
            Err(_) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "塊を読むのに時間がかかりすぎた",
            )),
            Ok(Err(e)) => Err(io::Error::other(e)),
            Ok(Ok(Some(bytes))) if bytes.len() as u64 == want => Ok(bytes),
            Ok(Ok(_)) => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "塊が無い・短い",
            )),
        }
    }

    /// 流れにする（読めなかったら誤りを 1 つ流して終わる）。
    fn into_stream(self) -> impl Stream<Item = io::Result<Bytes>> + Send + 'static {
        let start = self.start;
        futures_util::stream::unfold(Some((self, start)), |state| async move {
            let (body, at) = state?;
            if at >= body.end {
                return None;
            }
            match body.piece(at).await {
                Ok(piece) => {
                    let next = at + piece.len() as u64;
                    Some((Ok(Bytes::from(piece)), Some((body, next))))
                }
                Err(e) => {
                    warn!(
                        "DJAudio の塊を読めず、配信を途中で切りました（残りは送りません） token={} {}/{} バイト目: {e}",
                        body.token, at, body.end
                    );
                    Some((Err(e), None))
                }
            }
        })
    }
}

/// Range の見出しの読み方（[`parse_range`]）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByteRange {
    /// 全部を返す（Range が無い・読めない・複数の区間）。
    Full,
    /// 1 区間（`start` から `end` まで。どちらも含む）。
    Part {
        /// 最初のバイト。
        start: u64,
        /// 最後のバイト（含む）。
        end: u64,
    },
    /// 返せない（区間が大きさの外。416）。
    Unsatisfiable,
}

/// Range の見出し（`bytes=a-b`・`bytes=a-`・`bytes=-n`）を、大きさ `size` のものについて読む（RFC 9110 の 14.1.2）。
///
/// 1 区間だけを扱う。複数の区間（`,` を含む）・読めない形・`a > b` は、Range が無いものとして全部を返す。
/// `b` が大きさを超えるときは終わりまで、`-n` が大きさを超えるときは全部。`a` が大きさ以上・`-0`・大きさ 0 は返せない。
pub fn parse_range(header: Option<&str>, size: u64) -> ByteRange {
    let Some(value) = header.map(str::trim) else {
        return ByteRange::Full;
    };
    let Some(spec) = value
        .get(..6)
        .filter(|unit| unit.eq_ignore_ascii_case("bytes="))
        .map(|_| &value[6..])
    else {
        return ByteRange::Full;
    };
    if spec.contains(',') {
        return ByteRange::Full;
    }
    let Some((first, last)) = spec.split_once('-') else {
        return ByteRange::Full;
    };
    let (first, last) = (first.trim(), last.trim());
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if first.is_empty() {
        if !digits(last) {
            return ByteRange::Full;
        }
        let suffix = last.parse::<u64>().unwrap_or(u64::MAX);
        if suffix == 0 || size == 0 {
            return ByteRange::Unsatisfiable;
        }
        return ByteRange::Part {
            start: size - suffix.min(size),
            end: size - 1,
        };
    }
    if !digits(first) || (!last.is_empty() && !digits(last)) {
        return ByteRange::Full;
    }
    let start = first.parse::<u64>().unwrap_or(u64::MAX);
    let end = if last.is_empty() {
        u64::MAX
    } else {
        last.parse::<u64>().unwrap_or(u64::MAX)
    };
    if end < start {
        return ByteRange::Full;
    }
    if start >= size {
        return ByteRange::Unsatisfiable;
    }
    ByteRange::Part {
        start,
        end: end.min(size - 1),
    }
}

/// nginx と同じ形の ETag（`"<更新時刻の16進>-<大きさの16進>"`）。
pub fn etag_of(modified: i64, size: u64) -> String {
    format!("\"{modified:x}-{size:x}\"")
}

/// HTTP の日付（`Sun, 06 Nov 1994 08:49:37 GMT`）。
pub fn http_date(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .map(|at| at.format("%a, %d %b %Y %H:%M:%S GMT").to_string())
        .unwrap_or_default()
}

/// HTTP の日付を読む（RFC 1123 の形だけ。読めなければ無い）。
pub fn parse_http_date(text: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc2822(text.trim())
        .ok()
        .map(|at| at.timestamp())
}

/// 見出しの値（ASCII で読めるものだけ）。
fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// If-None-Match の並びに、この ETag（弱い比べ方。`W/` は外して比べる）か `*` があるか。
fn etag_listed(list: &str, etag: &str) -> bool {
    list.split(',')
        .map(str::trim)
        .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag)
}

/// 変わっていない（304 を返す）か。If-None-Match があればそれだけで決め、無ければ If-Modified-Since（読めなければ
/// 見ない）。
pub fn not_modified(headers: &HeaderMap, etag: &str, modified: i64) -> bool {
    if let Some(list) = header_text(headers, "if-none-match") {
        return etag_listed(list, etag);
    }
    header_text(headers, "if-modified-since")
        .and_then(parse_http_date)
        .is_some_and(|since| modified <= since)
}

/// Range に従ってよいか（If-Range が無い、または ETag〔強い比べ方〕か日付がちょうど同じ）。
fn range_applies(headers: &HeaderMap, etag: &str, modified: i64) -> bool {
    match header_text(headers, "if-range").map(str::trim) {
        None => true,
        Some(value) if value.starts_with('"') => value == etag,
        Some(value) => parse_http_date(value) == Some(modified),
    }
}

/// 配信の 3 つの経路。Starlette の経路と同じ引き方（[`Route::find`]）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route<'a> {
    /// `/dlaudio/health`。
    Health,
    /// `/dlaudio/files/{guild_id}/{token}`。
    Files {
        /// URL の guild_id。
        guild_id: &'a str,
        /// URL の印。
        token: &'a str,
    },
    /// `/dlaudio/info/{guild_id}/{token}`。
    Info {
        /// URL の guild_id。
        guild_id: &'a str,
        /// URL の印。
        token: &'a str,
    },
}

impl<'a> Route<'a> {
    /// 戻したパスから経路を引く（メソッドは見ない）。
    ///
    /// Starlette は経路を `^…$` の正規表現にして `re.match` で引く。Python の `$` は末尾の改行 1 つの前でも当たる
    /// ので、`/dlaudio/health` に改行を 1 つ足したもの（`%0A`）も当たる。`{guild_id}`・`{token}` は `/` を含まない
    /// 1 文字以上（`[^/]+`。最後のものは末尾の改行も含む）。
    pub fn find(path: &'a str) -> Option<Self> {
        const HEALTH: &str = "/dlaudio/health";
        if path == HEALTH || path.strip_suffix('\n') == Some(HEALTH) {
            return Some(Self::Health);
        }
        if let Some((guild_id, token)) = two_segments(path, "/dlaudio/files/") {
            return Some(Self::Files { guild_id, token });
        }
        if let Some((guild_id, token)) = two_segments(path, "/dlaudio/info/") {
            return Some(Self::Info { guild_id, token });
        }
        None
    }
}

/// `<prefix>{a}/{b}`（どちらも `/` を含まない 1 文字以上）。
fn two_segments<'a>(path: &'a str, prefix: &str) -> Option<(&'a str, &'a str)> {
    let rest = path.strip_prefix(prefix)?;
    let (first, second) = rest.split_once('/')?;
    (!first.is_empty() && !second.is_empty() && !second.contains('/')).then_some((first, second))
}

/// 配信のアプリ。
pub struct App {
    config: Config,
    cache: Cache,
    store: Option<Store>,
    clock: Clock,
    metrics: HttpMetrics,
}

impl App {
    /// 作る（古い置き場が無ければ作る）。DB の置き場は持たない（持たせるのは [`App::with_store`]）。
    pub fn new(config: Config, clock: Clock, reporter: Arc<Reporter>) -> Self {
        Self {
            cache: Cache::new(config.cache_dir.clone()),
            store: None,
            clock,
            metrics: HttpMetrics::new(APP_NAME, reporter),
            config,
        }
    }

    /// DB の置き場（受け渡しの DB の表）を持たせる。持たせると、[`App::answer`] がまず表を見る。
    pub fn with_store(mut self, store: Store) -> Self {
        self.store = Some(store);
        self
    }

    /// 設定。
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// 数え口（テストで中身を見る）。
    pub fn metrics(&self) -> &HttpMetrics {
        &self.metrics
    }

    /// 1 つのリクエストに答える（本番の入口。[`router`] が呼ぶ）。
    ///
    /// GET の `/dlaudio/files/…`・`/dlaudio/info/…` で印の形が正しく、DB の置き場を持っていれば、まず表を見る。札が
    /// あれば表から答え（`answer_from_store`）、無ければ古い置き場（[`App::respond`]。ファイルを読むので
    /// spawn_blocking で）。表に届かなければ、古い置き場に情報が無いものは 503。
    pub async fn answer(self: Arc<Self>, request: Incoming) -> Answer {
        let mut db_down = false;
        if let Some(store) = &self.store
            && request.method == Method::GET
        {
            let path = sycs_web::path::decoded(&request.path);
            if let Some((guild_id, token, info)) = store_target(&path) {
                match tokio::time::timeout(DB_LOOKUP_TIMEOUT, store.get(token)).await {
                    Ok(Ok(Some(entry))) => {
                        let now = (self.clock)();
                        return self.answer_from_store(
                            &request, &path, guild_id, info, &entry, store, now,
                        );
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => {
                        warn!(
                            "DJAudio の置き場（DB）に届きません（古い置き場を見ます） token={}: {e}",
                            sycs_core::log::short_secret(&token)
                        );
                        db_down = true;
                    }
                    Err(_) => {
                        warn!(
                            "DJAudio の置き場（DB）が {} 秒で答えませんでした（古い置き場を見ます） token={token}",
                            DB_LOOKUP_TIMEOUT.as_secs()
                        );
                        db_down = true;
                    }
                }
            }
        }
        match tokio::task::spawn_blocking(move || self.respond_with(&request, db_down)).await {
            Ok(reply) => Answer::Whole(reply),
            Err(e) => {
                error!("配信の処理が途中で落ちました（500 を返します）: {e}");
                Answer::Whole(Reply {
                    status: 500,
                    headers: vec![("content-type", "text/plain; charset=utf-8".to_string())],
                    body: b"Internal Server Error".to_vec(),
                })
            }
        }
    }

    /// 古い置き場（ファイル）だけを見て答える（DB は見ない。ファイルを読むので、非同期の処理の外で呼ぶこと）。
    /// Python と同じ答えを返すことは、基準（`tests/fixtures/dlaudio/`）が確かめる。
    pub fn respond(&self, request: &Incoming) -> Reply {
        self.respond_with(request, false)
    }

    /// 古い置き場だけを見て答える。`db_down` なら、情報のファイルが無いリンクは 410 ではなく 503。
    fn respond_with(&self, request: &Incoming, db_down: bool) -> Reply {
        let path = sycs_web::path::decoded(&request.path);
        let peer = request.peer.map(|ip| ip.to_string());
        let forwarded = proxy::resolve(&self.config.trusted, peer.as_deref(), &request.headers);
        let now = (self.clock)();
        let outcome = self.route(request, &path, &forwarded, now, db_down);
        self.finish(request, &path, outcome)
    }

    /// 本体の答えに、外側の層（数・セキュリティの見出し・セッション）を通す。
    fn finish(&self, request: &Incoming, path: &str, outcome: Result<Reply, Crash>) -> Reply {
        // 3〜5. 数と、経路と本体。
        let mut reply = match outcome {
            Ok(reply) => {
                if !path.starts_with("/static") {
                    self.metrics.record_request();
                    self.metrics.record_response(reply.status);
                }
                reply
            }
            Err(crash) => {
                // Python の `_unhandled_request_response`。この経路では requests_total と http_responses_total は
                // 数えない（Python の metrics_middleware も、例外のときは数える前に抜ける）。
                self.metrics.record_exception(crash.kind);
                error!(
                    "要求の処理で拾えなかった失敗が起きました（500 を返します） method={} path={path} root={} detail={}",
                    request.method, crash.kind, crash.message
                );
                error_reply(request, path, 500, page::SERVER_ERROR, None, None)
            }
        };
        // 2. セキュリティの見出し。
        self.add_security_headers(path, &mut reply);
        // 1. セッション（いちばん外）。
        reply.set("vary", "Cookie");
        reply
    }

    /// 表の札から答える（確かめの順は古い置き場と同じ: 期限 → guild。印の形は呼ぶ前に確かめてある）。
    /// **期限切れでも消さない**（410 を返すだけ）。
    #[allow(clippy::too_many_arguments)]
    fn answer_from_store(
        &self,
        request: &Incoming,
        path: &str,
        guild_id: &str,
        info: bool,
        entry: &Entry,
        store: &Store,
        now: f64,
    ) -> Answer {
        let token = entry.token.as_str();
        if entry.is_expired(now) {
            let reply = http_exception(request, path, 410, Some(page::LINK_EXPIRED), false);
            return Answer::Whole(self.finish(request, path, Ok(reply)));
        }
        if entry.guild_id != guild_id {
            if !info {
                // リンクを別のサーバーへ転送されたとき。期限切れとは別に、ログに残す。
                info!(
                    "別のサーバーの URL で開かれたので断りました（403 を返します） URL={guild_id} meta={} token={token}",
                    entry.guild_id
                );
            }
            let reply = http_exception(request, path, 403, Some(page::LINK_WRONG_GUILD), false);
            return Answer::Whole(self.finish(request, path, Ok(reply)));
        }
        if info {
            let remaining = ((entry.expires_at - now).trunc() as i64).max(0);
            let minutes = remaining / 60;
            let body = json!({
                "token": token,
                "title": entry.title,
                "filename": entry.filename,
                "expires_at": entry.expires_at,
                "remaining_seconds": remaining,
                "remaining_minutes": minutes,
            });
            return Answer::Whole(self.finish(request, path, Ok(json_reply(200, &body))));
        }
        let extension = entry.extension.as_str();
        let filename = Value::String(entry.filename.clone());
        let name = download_name(Some(&filename), token, extension)
            .unwrap_or_else(|_| format!("{token}{extension}"));
        let size = u64::try_from(entry.size_bytes).unwrap_or(0);
        let modified = entry.created_at.floor() as i64;
        let etag = etag_of(modified, size);
        let last_modified = http_date(modified);
        if not_modified(&request.headers, &etag, modified) {
            let reply = Reply {
                status: 304,
                headers: vec![("etag", etag), ("last-modified", last_modified)],
                body: Vec::new(),
            };
            return Answer::Whole(self.finish(request, path, Ok(reply)));
        }
        let range = if range_applies(&request.headers, &etag, modified) {
            parse_range(header_text(&request.headers, "range"), size)
        } else {
            ByteRange::Full
        };
        let (status, start, end) = match range {
            ByteRange::Full => (200, 0, size),
            ByteRange::Part { start, end } => (206, start, end + 1),
            ByteRange::Unsatisfiable => {
                let mut reply = http_exception(request, path, 416, None, false);
                reply.set("content-range", &format!("bytes */{size}"));
                return Answer::Whole(self.finish(request, path, Ok(reply)));
            }
        };
        let mut head = Reply {
            status,
            headers: vec![
                (
                    "content-type",
                    cache::content_type_for(extension).to_string(),
                ),
                ("content-disposition", disposition(&name)),
                ("content-length", (end - start).to_string()),
                ("accept-ranges", "bytes".to_string()),
                ("etag", etag),
                ("last-modified", last_modified),
                // nginx に溜めさせず、相手が読む速さで流す（nginx の一時ファイルにも書かせない）。
                ("x-accel-buffering", "no".to_string()),
            ],
            body: Vec::new(),
        };
        if status == 206 {
            head.set(
                "content-range",
                &format!("bytes {start}-{}/{size}", end - 1),
            );
        }
        info!(
            "配信: guild={guild_id} token={} → {name}（DB {start}-{end}/{size}）",
            sycs_core::log::short_secret(&token)
        );
        let head = self.finish(request, path, Ok(head));
        if start == end {
            return Answer::Whole(head);
        }
        Answer::Stream {
            head,
            body: ChunkBody {
                store: store.clone(),
                token: token.to_string(),
                chunk_size: u64::try_from(entry.chunk_size).unwrap_or(1).max(1),
                start,
                end,
            },
        }
    }

    /// 経路を引いて、本体に渡す。Starlette の `Router.__call__`。
    fn route(
        &self,
        request: &Incoming,
        path: &str,
        forwarded: &Forwarded,
        now: f64,
        db_down: bool,
    ) -> Result<Reply, Crash> {
        let Some(route) = Route::find(path) else {
            return Ok(not_routed(request, path, forwarded));
        };
        // 3 つとも GET だけ（FastAPI の経路は HEAD を足さないので、HEAD も 405）。Starlette は理由を渡さずに断るので、
        // 理由には英語の既定の文が入る（管理画面がそれを落とす）。
        if request.method != Method::GET {
            let detail = page::default_reason_phrase(405);
            return Ok(http_exception(request, path, 405, Some(detail), true));
        }
        match route {
            Route::Health => Ok(json_reply(200, &json!({"status": "ok"}))),
            Route::Files { guild_id, token } => {
                self.serve_file(request, path, guild_id, token, now, db_down)
            }
            Route::Info { guild_id, token } => {
                self.file_info(request, path, guild_id, token, now, db_down)
            }
        }
    }

    /// ファイルを返す。Python の `serve_file`（中身は nginx に送らせる）。
    fn serve_file(
        &self,
        request: &Incoming,
        path: &str,
        guild_id: &str,
        token: &str,
        now: f64,
        db_down: bool,
    ) -> Result<Reply, Crash> {
        if !valid_link(guild_id, token) {
            return Ok(http_exception(
                request,
                path,
                404,
                Some(page::LINK_INVALID),
                false,
            ));
        }
        if db_down && !self.cache.has_meta(token) {
            return Ok(unavailable(request, path));
        }
        let Some(meta) = self.cache.get_meta(token, now)? else {
            return Ok(http_exception(
                request,
                path,
                410,
                Some(page::LINK_EXPIRED),
                false,
            ));
        };
        if !same_guild(&meta, guild_id) {
            // リンクを別のサーバーへ転送されたとき。期限切れとは別に、ログに残す。
            info!(
                "別のサーバーの URL で開かれたので断りました（403 を返します） URL={guild_id} meta={} token={token}",
                python::str_of(meta.get("guild_id"))
            );
            return Ok(http_exception(
                request,
                path,
                403,
                Some(page::LINK_WRONG_GUILD),
                false,
            ));
        }
        let Some((payload, extension)) = self.cache.payload_of(token, &meta) else {
            return Ok(http_exception(
                request,
                path,
                410,
                Some(page::LINK_EXPIRED),
                false,
            ));
        };
        let name = download_name(meta.get("filename"), token, extension)?;
        check_regular_file(&payload)?;
        info!(
            "配信: guild={guild_id} token={} → {name}",
            sycs_core::log::short_secret(&token)
        );
        Ok(file_reply(token, extension, &name))
    }

    /// ファイルの情報を返す。Python の `file_info`（本体は落とさず、残り時間などだけ）。
    fn file_info(
        &self,
        request: &Incoming,
        path: &str,
        guild_id: &str,
        token: &str,
        now: f64,
        db_down: bool,
    ) -> Result<Reply, Crash> {
        if !valid_link(guild_id, token) {
            return Ok(http_exception(
                request,
                path,
                404,
                Some(page::LINK_INVALID),
                false,
            ));
        }
        if db_down && !self.cache.has_meta(token) {
            return Ok(unavailable(request, path));
        }
        let Some(meta) = self.cache.get_meta(token, now)? else {
            return Ok(http_exception(
                request,
                path,
                410,
                Some(page::LINK_EXPIRED),
                false,
            ));
        };
        if !same_guild(&meta, guild_id) {
            return Ok(http_exception(
                request,
                path,
                403,
                Some(page::LINK_WRONG_GUILD),
                false,
            ));
        }
        let remaining = remaining_seconds(meta.get("expires_at"), now)?;
        let body = json!({
            "token": token,
            "title": meta.get("title").cloned().unwrap_or_else(|| json!("")),
            "filename": meta.get("filename").cloned().unwrap_or_else(|| json!("")),
            "expires_at": meta.get("expires_at").cloned().unwrap_or(Value::Null),
            "remaining_seconds": remaining,
            "remaining_minutes": remaining / 60,
        });
        Ok(json_reply(200, &body))
    }

    /// セキュリティの見出し。Python の `_apply_security_headers`（ここが CSP の唯一の定義と同じ文字）。
    fn add_security_headers(&self, path: &str, reply: &mut Reply) {
        if path.starts_with("/static") {
            reply.set("cache-control", "no-cache, max-age=0, must-revalidate");
            reply.set("pragma", "no-cache");
            reply.set("expires", "0");
        }
        reply.set("x-content-type-options", "nosniff");
        reply.set("x-frame-options", "DENY");
        reply.set("referrer-policy", "strict-origin-when-cross-origin");
        if self.config.secure_cookies {
            reply.set(
                "strict-transport-security",
                "max-age=31536000; includeSubDomains",
            );
        }
        reply.set("content-security-policy", CONTENT_SECURITY_POLICY);
    }
}

/// DB の札を見る経路か（GET の `/dlaudio/files/…`・`/dlaudio/info/…` で、印と guild_id の形が正しいもの）。
/// guild_id・印・情報の経路か。
fn store_target(path: &str) -> Option<(&str, &str, bool)> {
    let (guild_id, token, info) = match Route::find(path)? {
        Route::Files { guild_id, token } => (guild_id, token, false),
        Route::Info { guild_id, token } => (guild_id, token, true),
        Route::Health => return None,
    };
    valid_link(guild_id, token).then_some((guild_id, token, info))
}

/// DB に届かず、古い置き場にも情報が無いとき（503。リンクが正しいか・期限内かを確かめられない）。
fn unavailable(request: &Incoming, path: &str) -> Reply {
    http_exception(request, path, 503, Some(page::LINK_UNAVAILABLE), false)
}

/// どの経路にも当たらなかったとき。Starlette の `redirect_slashes`（末尾の `/` を足す・全部落とすと当たるなら 307）と、
/// 当たらなければ 404。付け替えはメソッドを見ない（POST でも付け替え先へ送る）。
fn not_routed(request: &Incoming, path: &str, forwarded: &Forwarded) -> Reply {
    if path != "/" {
        let candidate = if path.ends_with('/') {
            path.trim_end_matches('/').to_string()
        } else {
            format!("{path}/")
        };
        if Route::find(&candidate).is_some() {
            return redirect(request, &candidate, forwarded);
        }
    }
    // Starlette の `not_found` も理由を渡さずに断る（英語の既定の文が入り、管理画面がそれを落とす）。
    http_exception(
        request,
        path,
        404,
        Some(page::default_reason_phrase(404)),
        false,
    )
}

/// 付け替え先への 307。Starlette の `URL(scope=…)` と `RedirectResponse`（Host の見出しと scheme から組み立て、
/// 問い合わせを付け、`quote` で逃がす）。Host が無ければパスだけにする（Python は待ち受けの口を使う）。
fn redirect(request: &Incoming, candidate: &str, forwarded: &Forwarded) -> Reply {
    let host = request
        .headers
        .get("host")
        .map(|v| proxy::latin1(v.as_bytes()));
    let mut url = match host {
        Some(host) => format!("{}://{host}{candidate}", forwarded.scheme),
        None => candidate.to_string(),
    };
    if let Some(query) = request.query.as_deref().filter(|q| !q.is_empty()) {
        url.push('?');
        url.push_str(query);
    }
    Reply {
        status: 307,
        headers: vec![("location", python::quote(&url, LOCATION_SAFE))],
        body: Vec::new(),
    }
}

/// HTTPException を答えにする。管理画面の `_http_exception_response`（コードごとの日本語の文と、理由の補足）。
///
/// 理由（`detail`）が英語の既定の文（Starlette が理由を渡さずに断ったときに入れるもの）なら落とす。日本語の文と
/// 同じなら、補足としては出さない。405 には `Allow: GET` を付ける。
fn http_exception(
    request: &Incoming,
    path: &str,
    status: u16,
    detail: Option<&str>,
    allow_get: bool,
) -> Reply {
    let message = page::admin_message(status);
    let detail = detail.filter(|d| !d.is_empty() && *d != page::default_reason_phrase(status));
    let description = detail.filter(|d| *d != message);
    let mut reply = error_reply(request, path, status, message, detail, description);
    if allow_get {
        reply.set("allow", "GET");
    }
    reply
}

/// エラーを、相手に応じて JSON か HTML で返す。管理画面の `_error_response`。
///
/// fetch する相手（`Accept` で判断）には `{"detail": 理由か文}`、配信のリンク（`/dlaudio/`）を開いたブラウザには
/// 単体で立つ案内のページ。管理画面のページ（`error.html`）はここには無いので、`/dlaudio/` の外も JSON にする。
fn error_reply(
    request: &Incoming,
    path: &str,
    status: u16,
    message: &str,
    detail: Option<&str>,
    description: Option<&str>,
) -> Reply {
    let accept = request
        .headers
        .get("accept")
        .map(|v| proxy::latin1(v.as_bytes()))
        .unwrap_or_default();
    if path.starts_with("/admin/api/")
        || page::wants_json(&accept)
        || !path.starts_with("/dlaudio/")
    {
        return json_reply(status, &json!({"detail": detail.unwrap_or(message)}));
    }
    let shown = detail.or(description).unwrap_or(message);
    html_reply(status, page::render_link_error_page(status, shown))
}

fn json_reply(status: u16, value: &Value) -> Reply {
    Reply {
        status,
        headers: vec![("content-type", "application/json".to_string())],
        body: value.to_string().into_bytes(),
    }
}

fn html_reply(status: u16, html: String) -> Reply {
    Reply {
        status,
        headers: vec![("content-type", "text/html; charset=utf-8".to_string())],
        body: html.into_bytes(),
    }
}

/// 印と guild_id の形。Python の `_validate_guild_id`（`isdigit`）と `_validate_token`（`isalnum` で 32 文字）。
///
/// どちらも Python の判定なので、Unicode の数字・英数字も通す（実在の照合は情報の JSON で行う）。
fn valid_link(guild_id: &str, token: &str) -> bool {
    python::isdigit(guild_id) && python::isalnum(token) && token.chars().count() == 32
}

/// 情報の guild_id が URL と同じ文字か（Python の `meta.get("guild_id") != guild_id`。数の 999 は "999" と違う）。
fn same_guild(meta: &Map<String, Value>, guild_id: &str) -> bool {
    matches!(meta.get("guild_id"), Some(Value::String(stored)) if stored == guild_id)
}

/// ダウンロードのときのファイル名。Python の `serve_file` の `safe_name`。
///
/// 情報の `filename`（無ければ `<token><拡張子>`）を Python と同じに回し、英数字と ` ._-` だけを残して前後の空白を
/// 落とし、空なら `<token><拡張子>`、拡張子で終わらなければ拡張子を足す。`filename` が文字でないとき: 並びは中身を、
/// 辞書は鍵を回す（中に文字でないものがあれば例外）。null・数・真偽は回せないので例外（Python と同じく 500）。
fn download_name(raw: Option<&Value>, token: &str, extension: &str) -> Result<String, Crash> {
    let fallback = format!("{token}{extension}");
    let pieces: Vec<String> = match raw {
        None => fallback.chars().map(String::from).collect(),
        Some(Value::String(text)) => text.chars().map(String::from).collect(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => Ok(text.clone()),
                other => Err(Crash::no_attribute(other, "isalnum")),
            })
            .collect::<Result<_, _>>()?,
        Some(Value::Object(map)) => map.keys().cloned().collect(),
        Some(other) => {
            return Err(Crash::new(
                "TypeError",
                format!("'{}' object is not iterable", python::type_name(other)),
            ));
        }
    };
    // Python の `c.isalnum() or c in " ._-"`（並びの中身は何文字でもよく、`in` は文字の並びとして含まれるかを見る）。
    let kept: String = pieces
        .iter()
        .filter(|piece| python::isalnum(piece) || " ._-".contains(piece.as_str()))
        .map(String::as_str)
        .collect();
    let stripped = python::strip(&kept);
    let mut name = if stripped.is_empty() {
        fallback
    } else {
        stripped.to_string()
    };
    if !name.ends_with(extension) {
        name.push_str(extension);
    }
    Ok(name)
}

/// 本体が普通のファイルか。starlette の `FileResponse` は、送る前に stat して、普通のファイルでなければ例外にする。
fn check_regular_file(path: &Path) -> Result<(), Crash> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(_) => Err(Crash::new(
            "RuntimeError",
            format!("File at path {} is not a file.", path.display()),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(Crash::new(
            "RuntimeError",
            format!("File at path {} does not exist.", path.display()),
        )),
        Err(e) => Err(Crash::from_io(&e)),
    }
}

/// ファイルの答え。Content-Type と Content-Disposition（[`disposition`]）は starlette の `FileResponse` と同じ。
/// 中身は nginx が送る。
fn file_reply(token: &str, extension: &str, name: &str) -> Reply {
    Reply {
        status: 200,
        headers: vec![
            (
                "content-type",
                cache::content_type_for(extension).to_string(),
            ),
            ("content-disposition", disposition(name)),
            (
                "x-accel-redirect",
                format!("{ACCEL_PREFIX}{token}{extension}"),
            ),
        ],
        body: Vec::new(),
    }
}

/// Content-Disposition（starlette の `FileResponse` と同じ書き方。古い置き場と DB で同じ）。
///
/// ファイル名が `quote` で変わらない（ASCII の英数字と `._-` だけ）なら `filename="…"`、変わるなら
/// `filename*=utf-8''<逃がしたもの>`（空白や日本語を含むとき）。
fn disposition(name: &str) -> String {
    let quoted = python::quote(name, "/");
    if quoted == name {
        format!("attachment; filename=\"{name}\"")
    } else {
        format!("attachment; filename*=utf-8''{quoted}")
    }
}

/// 残りの秒数。Python の `max(0, int(meta["expires_at"] - now))`（0 の方へ切り捨て）。
fn remaining_seconds(expires_at: Option<&Value>, now: f64) -> Result<i64, Crash> {
    let expires_at = match expires_at {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(other) => {
            return Err(Crash::new(
                "TypeError",
                format!(
                    "unsupported operand type(s) for -: '{}' and 'float'",
                    python::type_name(other)
                ),
            ));
        }
        None => return Err(Crash::new("KeyError", "'expires_at'")),
    };
    Ok(((expires_at - now).trunc() as i64).max(0))
}

/// axum の組み立て。`/health` と、それ以外の全部（配信の経路は [`App::respond`] が自分で引く）。
pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route(sycs_web::health::PATH, get(sycs_web::health::health))
        .fallback(dispatch)
        .with_state(app)
}

/// 答えは [`App::answer`] が決める（古い置き場のファイルを読むところは spawn_blocking の中）。
async fn dispatch(State(app): State<Arc<App>>, request: Request) -> Response {
    let incoming = Incoming::from_request(&request);
    app.answer(incoming).await.into_response()
}

#[cfg(test)]
mod tests {
    use sycs_core::metrics::Labels;
    use sycs_web::proxy::DEFAULT_TRUSTED_PROXIES;

    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn app(dir: &Path) -> (App, Arc<Reporter>) {
        let reporter = Arc::new(Reporter::new("test", None));
        let config = Config {
            cache_dir: dir.to_path_buf(),
            secure_cookies: false,
            trusted: TrustedHosts::parse(DEFAULT_TRUSTED_PROXIES),
        };
        (
            App::new(config, Arc::new(|| 1_800_000_000.25), Arc::clone(&reporter)),
            reporter,
        )
    }

    fn get(target: &str) -> Incoming {
        Incoming {
            method: Method::GET,
            path: target.to_string(),
            query: None,
            headers: HeaderMap::new(),
            peer: None,
        }
    }

    fn labels(pairs: &[(&str, &str)]) -> Labels {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    /// 経路の引き方が Starlette と同じこと（末尾の改行・空の区切り・3 つ目の区切り）。
    #[test]
    fn routes_are_found_like_starlette() {
        assert_eq!(Route::find("/dlaudio/health"), Some(Route::Health));
        assert_eq!(Route::find("/dlaudio/health\n"), Some(Route::Health));
        assert_eq!(Route::find("/dlaudio/health\n\n"), None);
        assert_eq!(
            Route::find("/dlaudio/files/1/t\n"),
            Some(Route::Files {
                guild_id: "1",
                token: "t\n"
            })
        );
        assert_eq!(Route::find("/dlaudio/files//t"), None);
        assert_eq!(Route::find("/dlaudio/files/1/t/"), None);
        assert_eq!(Route::find("/dlaudio/info/1/t/x"), None);
    }

    /// 数え方が管理画面の metrics_middleware と同じこと（断ったものも数え、拾えなかった例外は exceptions_total だけ）。
    #[test]
    fn requests_are_counted_like_the_admin_middleware() {
        let dir = tempfile::tempdir().unwrap();
        let (app, reporter) = app(dir.path());
        assert_eq!(app.respond(&get("/dlaudio/nothing")).status, 404);
        assert_eq!(
            app.respond(&get(&format!("/dlaudio/files/999/{TOKEN}")))
                .status,
            410
        );
        std::fs::create_dir(dir.path().join(format!("{TOKEN}.json"))).unwrap();
        assert_eq!(
            app.respond(&get(&format!("/dlaudio/info/999/{TOKEN}")))
                .status,
            500
        );
        let mut drained = reporter.counters().drain();
        drained.sort();
        assert_eq!(
            drained,
            vec![
                (
                    "exceptions_total".to_string(),
                    labels(&[("app", "cdn"), ("type", "IsADirectoryError")]),
                    1
                ),
                (
                    "http_responses_total".to_string(),
                    labels(&[("app", "cdn"), ("code", "404")]),
                    1
                ),
                (
                    "http_responses_total".to_string(),
                    labels(&[("app", "cdn"), ("code", "410")]),
                    1
                ),
                ("requests_total".to_string(), labels(&[("app", "cdn")]), 2),
            ]
        );
    }

    /// 回数で断らないこと（Python の管理画面の既定の 1 分 300 回は、この経路には効いていない）。
    /// どの答えにも `Vary: Cookie` が付き、全部が数に入ること。
    #[test]
    fn many_requests_are_not_refused_like_python() {
        let dir = tempfile::tempdir().unwrap();
        let (app, reporter) = app(dir.path());
        let files = get(&format!("/dlaudio/files/999/{TOKEN}"));
        for _ in 0..400 {
            let reply = app.respond(&files);
            assert_eq!(reply.status, 410);
            assert_eq!(reply.header("vary"), Some("Cookie"));
        }
        let counted: i64 = reporter
            .counters()
            .drain()
            .into_iter()
            .filter(|(name, _, _)| name == "requests_total")
            .map(|(_, _, n)| n)
            .sum();
        assert_eq!(counted, 400);
    }

    /// ファイルは中身を送らず、nginx の内側の場所を指し、名前の書き方が starlette の FileResponse と同じこと。
    #[test]
    fn files_are_handed_to_nginx() {
        let dir = tempfile::tempdir().unwrap();
        let (app, _) = app(dir.path());
        std::fs::write(
            dir.path().join(format!("{TOKEN}.json")),
            r#"{"guild_id": "999", "filename": "曲 A.ogg", "extension": ".ogg", "expires_at": 1800000600}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join(format!("{TOKEN}.ogg")), b"OggS").unwrap();
        let reply = app.respond(&get(&format!("/dlaudio/files/999/{TOKEN}")));
        assert_eq!(reply.status, 200);
        assert!(reply.body.is_empty());
        assert_eq!(
            reply.header("x-accel-redirect"),
            Some(format!("{ACCEL_PREFIX}{TOKEN}.ogg").as_str())
        );
        assert_eq!(reply.header("content-type"), Some("audio/ogg"));
        assert_eq!(
            reply.header("content-disposition"),
            Some("attachment; filename*=utf-8''%E6%9B%B2%20A.ogg")
        );
        assert_eq!(reply.header("x-frame-options"), Some("DENY"));
    }

    /// Range は 1 区間だけを読み、範囲の外は返せない（416）とし、読めない形・複数の区間は全部（200）にすること。
    #[test]
    fn ranges_are_read_like_rfc_9110() {
        let part = |start, end| ByteRange::Part { start, end };
        let read = |header: &str| parse_range(Some(header), 10);
        assert_eq!(parse_range(None, 10), ByteRange::Full);
        assert_eq!(read("bytes=0-3"), part(0, 3));
        assert_eq!(read("bytes=2-"), part(2, 9));
        assert_eq!(read("bytes=-4"), part(6, 9));
        assert_eq!(read("bytes=-40"), part(0, 9));
        assert_eq!(read("bytes=5-999"), part(5, 9));
        assert_eq!(read("Bytes = 1-1"), ByteRange::Full);
        assert_eq!(read("BYTES=1-1"), part(1, 1));
        assert_eq!(read(" bytes=9-9 "), part(9, 9));
        assert_eq!(read("bytes=10-"), ByteRange::Unsatisfiable);
        assert_eq!(read("bytes=10-20"), ByteRange::Unsatisfiable);
        assert_eq!(read("bytes=-0"), ByteRange::Unsatisfiable);
        assert_eq!(
            read("bytes=99999999999999999999999-"),
            ByteRange::Unsatisfiable
        );
        assert_eq!(read("bytes=-99999999999999999999999"), part(0, 9));
        assert_eq!(read("bytes=0-1,4-5"), ByteRange::Full);
        assert_eq!(read("bytes=5-2"), ByteRange::Full);
        assert_eq!(read("bytes=a-2"), ByteRange::Full);
        assert_eq!(read("bytes=1-x"), ByteRange::Full);
        assert_eq!(read("bytes=-"), ByteRange::Full);
        assert_eq!(read("items=0-1"), ByteRange::Full);
        assert_eq!(read("bytes"), ByteRange::Full);
        assert_eq!(read("あいうえおか"), ByteRange::Full);
        assert_eq!(parse_range(Some("bytes=0-"), 0), ByteRange::Unsatisfiable);
    }

    /// ETag は nginx と同じ形、日付は HTTP の形で、読み直すと同じ秒になること。
    #[test]
    fn validators_look_like_nginx() {
        assert_eq!(etag_of(0x5f5e_1000, 0x1a), "\"5f5e1000-1a\"");
        assert_eq!(http_date(784_111_777), "Sun, 06 Nov 1994 08:49:37 GMT");
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(parse_http_date("きのう"), None);
    }

    /// If-None-Match があればそれだけで決め（弱い比べ方・`*`）、無ければ If-Modified-Since で決めること。If-Range は
    /// ETag（強い比べ方）か日付がちょうど同じときだけ Range に従わせること。
    #[test]
    fn conditional_requests_follow_rfc_9110() {
        let headers = |pairs: &[(&'static str, &str)]| {
            let mut map = HeaderMap::new();
            for (name, value) in pairs {
                map.append(*name, HeaderValue::from_str(value).unwrap());
            }
            map
        };
        let etag = etag_of(784_111_777, 10);
        let date = "Sun, 06 Nov 1994 08:49:37 GMT";
        assert!(not_modified(
            &headers(&[("if-none-match", etag.as_str())]),
            &etag,
            784_111_777
        ));
        let weak = format!("\"x\", W/{etag}");
        assert!(not_modified(
            &headers(&[("if-none-match", weak.as_str())]),
            &etag,
            784_111_777
        ));
        assert!(not_modified(
            &headers(&[("if-none-match", "*")]),
            &etag,
            784_111_777
        ));
        // If-None-Match が合わなければ、If-Modified-Since が合っていても 304 にしない。
        assert!(!not_modified(
            &headers(&[("if-none-match", "\"x\""), ("if-modified-since", date)]),
            &etag,
            784_111_777
        ));
        assert!(not_modified(
            &headers(&[("if-modified-since", date)]),
            &etag,
            784_111_777
        ));
        assert!(!not_modified(
            &headers(&[("if-modified-since", date)]),
            &etag,
            784_111_778
        ));
        assert!(!not_modified(&headers(&[]), &etag, 784_111_777));
        assert!(range_applies(&headers(&[]), &etag, 784_111_777));
        assert!(range_applies(
            &headers(&[("if-range", etag.as_str())]),
            &etag,
            784_111_777
        ));
        let weak_only = format!("W/{etag}");
        assert!(!range_applies(
            &headers(&[("if-range", weak_only.as_str())]),
            &etag,
            784_111_777
        ));
        assert!(range_applies(
            &headers(&[("if-range", date)]),
            &etag,
            784_111_777
        ));
        assert!(!range_applies(
            &headers(&[("if-range", date)]),
            &etag,
            784_111_778
        ));
    }

    /// DB の札を見る経路は、GET の files・info で、印と guild_id の形が正しいものだけであること。
    #[test]
    fn only_well_formed_links_go_to_the_store() {
        assert_eq!(
            store_target(&format!("/dlaudio/files/999/{TOKEN}")),
            Some(("999", TOKEN, false))
        );
        assert_eq!(
            store_target(&format!("/dlaudio/info/999/{TOKEN}")),
            Some(("999", TOKEN, true))
        );
        assert_eq!(store_target("/dlaudio/files/999/short"), None);
        assert_eq!(store_target(&format!("/dlaudio/files/x9/{TOKEN}")), None);
        assert_eq!(store_target("/dlaudio/health"), None);
    }

    /// DB に届かないときは、古い置き場に情報が無いリンクを 503 にし、情報があれば古い置き場から答えること。
    #[test]
    fn an_unreachable_store_is_503_unless_the_old_cache_has_the_link() {
        let dir = tempfile::tempdir().unwrap();
        let (app, _) = app(dir.path());
        let files = get(&format!("/dlaudio/files/999/{TOKEN}"));
        let reply = app.respond_with(&files, true);
        assert_eq!(reply.status, 503);
        assert!(
            String::from_utf8_lossy(&reply.body).contains(page::LINK_UNAVAILABLE),
            "{}",
            String::from_utf8_lossy(&reply.body)
        );
        assert_eq!(app.respond_with(&files, false).status, 410);
        std::fs::write(
            dir.path().join(format!("{TOKEN}.json")),
            r#"{"guild_id": "999", "filename": "a.mp3", "expires_at": 1800000600}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join(format!("{TOKEN}.mp3")), b"ID3").unwrap();
        assert_eq!(app.respond_with(&files, true).status, 200);
        let info = get(&format!("/dlaudio/info/999/{TOKEN}"));
        assert_eq!(app.respond_with(&info, true).status, 200);
    }

    /// ダウンロードの名前の作り方が Python と同じこと（記号を落とし、拡張子を足し、空なら印の名前、並びは中身を回す）。
    #[test]
    fn download_names_are_made_like_python() {
        let name = |raw: Value| download_name(Some(&raw), TOKEN, ".mp3");
        assert_eq!(
            name(json!("曲名【公式】 (MV).mp3")).unwrap(),
            "曲名公式 MV.mp3"
        );
        assert_eq!(name(json!("abc")).unwrap(), "abc.mp3");
        assert_eq!(name(json!("???")).unwrap(), format!("{TOKEN}.mp3"));
        assert_eq!(name(json!(["ab", " ", "c?", ".mp3"])).unwrap(), "ab.mp3");
        assert_eq!(name(json!({"x y": 1, "zz": 2})).unwrap(), "zz.mp3");
        assert_eq!(name(json!(null)).unwrap_err().kind, "TypeError");
        assert_eq!(name(json!([1])).unwrap_err().kind, "AttributeError");
        assert_eq!(
            download_name(None, TOKEN, ".zip").unwrap(),
            format!("{TOKEN}.zip")
        );
    }
}
