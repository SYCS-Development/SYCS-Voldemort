//! 層の組み立て。Python の `webapp/app.py` の `app.add_middleware` の順（書いた順の逆が外側）と、例外の係。
//!
//! 外から順に（帰り道は内から外。計画の 1.2）:
//!
//! 1. `ServerErrorMiddleware`: 内側から拾えなかった例外（[`Crash`]）が来たら、素の 500 `Internal Server Error`
//!    （text/plain）。外側の層を通らないので、セキュリティの見出しも `Vary` も付かない
//! 2. `GZipMiddleware`: `Vary: Accept-Encoding` を足す（Python は `BaseHTTPMiddleware` が答えを流れの形にするので、
//!    圧縮しない答えにもいつも付いた）。圧縮は nginx に任せる（計画 11. の 4）
//! 3. `SecurityHeadersMiddleware`: 見出し 8 つ（[`crate::security`]）
//! 4. `RateLimitMiddleware`: `request.url.path` が `/api/` で始まる要求を数え、超えたら 429 `{"detail":"Too Many Requests"}`
//!    （`Retry-After: 60`）。`REQUIRE_CF_CONNECTING_IP` で CF-Connecting-IP を使えなければ 403 `{"detail":"Forbidden"}`。
//!    **許すホストの確かめより外なので、断った Host の要求も数える**（基準 `bad_host_still_counts_toward_the_limit`）
//! 5. `TrustedHostMiddleware`: 400 `Invalid host header`（text/plain）か、`www.` への 307（[`crate::hosts`]）
//! 6. 経路と係（[`crate::routes`]・`sycs_web::routing`）。係が返した [`Failure`] は FastAPI の例外の係と同じ答えにする
//!    （405 `{"detail":"Method Not Allowed"}` と `Allow`、404 `{"detail":"Not Found"}`、422、`HTTPException`）
//!
//! 接続元（`client`）は、uvicorn が `X-Forwarded-For` で直したあとのもの（`sycs_web::proxy::resolve`。[`router`] が
//! 直してから渡す）。レート制限は、そこからもう一度 X-Real-IP などを読む（Python と同じ二重の読み方。計画の 12.）。

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, Method};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use sycs_web::proxy::{self, latin1};
use sycs_web::query::QueryParams;
use sycs_web::reply::Reply;
use sycs_web::routing::{self, Found, Route};
use tracing::{debug, error};

use crate::cache::Caches;
use crate::clock::Clock;
use crate::config::Config;
use crate::errors::{Crash, Failure, HttpError, validation_reply};
use crate::hosts::HostCheck;
use crate::push::Push;
use crate::ratelimit::{CALCULATE_PATH, RateLimiter, WINDOW_SECONDS};
use crate::security;
use crate::shared::SharedCache;
use crate::store::{PriceStore, Unconfigured};
use crate::turnstile::Turnstile;

/// 受け取る本文の上限（nginx の `client_max_body_size 100m` と同じ）。
pub const MAX_BODY_BYTES: usize = 100 * 1024 * 1024;

/// 係が返す future。
pub type HandlerFuture = Pin<Box<dyn Future<Output = Result<Reply, Failure>> + Send>>;
/// 経路の係。
pub type Handler = Arc<dyn Fn(Arc<WebApp>, Req) -> HandlerFuture + Send + Sync>;

/// async の関数（か closure）を係にする。
pub fn handler<F, Fut>(f: F) -> Handler
where
    F: Fn(Arc<WebApp>, Req) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Reply, Failure>> + Send + 'static,
{
    Arc::new(move |app: Arc<WebApp>, req: Req| -> HandlerFuture { Box::pin(f(app, req)) })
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
    /// 本文。
    pub body: Bytes,
    /// 接続元（uvicorn が転送の見出しで直したあと。Python の `request.client.host`。分からなければ `None`）。
    pub client: Option<String>,
    /// scheme（`http`。信頼するプロキシが `X-Forwarded-Proto` で伝えたら `https` など）。
    pub scheme: String,
}

/// 経路の係が受け取るもの（Python の `Request` にあたる）。
#[derive(Clone, Debug)]
pub struct Req {
    /// メソッド。
    pub method: Method,
    /// 戻したパス（`scope["path"]`）。
    pub path: String,
    /// `request.url.path`。
    pub url_path: String,
    /// 問い合わせ（戻す前）。
    pub query: Option<String>,
    /// 見出し。
    pub headers: HeaderMap,
    /// 本文。
    pub body: Bytes,
    /// 経路のパラメータ（名前と値。形の順）。
    pub params: Vec<(String, String)>,
    /// 接続元（Python の `request.client.host`）。
    pub client: Option<String>,
    /// scheme。
    pub scheme: String,
}

impl Req {
    /// 経路のパラメータ。
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// 問い合わせ（starlette の `request.query_params`）。
    pub fn query_params(&self) -> QueryParams {
        QueryParams::parse(self.query.as_deref())
    }

    /// その名前の最初の見出し（latin-1 として読む）。
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.get(name).map(|value| latin1(value.as_bytes()))
    }
}

/// 公開サイトの API のアプリ。
pub struct WebApp {
    config: Config,
    routes: Vec<Route<Handler>>,
    clock: Arc<dyn Clock>,
    shared: Arc<SharedCache>,
    caches: Caches,
    limiter: RateLimiter,
    prices: Arc<dyn PriceStore>,
    push: Arc<Push>,
    turnstile: Arc<Turnstile>,
}

impl std::fmt::Debug for WebApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebApp")
            .field("config", &self.config)
            .field("routes", &self.routes)
            .finish_non_exhaustive()
    }
}

impl WebApp {
    /// 作る（経路は [`crate::routes::default_routes`]、値段の置き場はまだつながっていないもの）。
    pub fn new(config: Config, clock: Arc<dyn Clock>, shared: Arc<SharedCache>) -> Self {
        let caches = Caches::new(
            config.api_response_cache_seconds,
            config.forecast_cache_seconds,
            &shared,
            &clock,
        );
        let limiter = RateLimiter::new(config.rate_limit.clone(), clock.monotonic());
        Self {
            config,
            routes: crate::routes::default_routes(),
            clock,
            shared,
            caches,
            limiter,
            prices: Arc::new(Unconfigured),
            push: Arc::new(Push::unconfigured()),
            turnstile: Arc::new(Turnstile::disabled()),
        }
    }

    /// 値段の置き場を差し込む（本番は W3-3 の Postgres。テストは偽物）。
    pub fn with_prices(mut self, prices: Arc<dyn PriceStore>) -> Self {
        self.prices = prices;
        self
    }

    /// プッシュ通知の一式を差し込む（本番は VAPID の鍵と Postgres の購読の表。W3-7。テストは偽物）。
    pub fn with_push(mut self, push: Arc<Push>) -> Self {
        self.push = push;
        self
    }

    /// Push 通知の登録の前のボット除け（Turnstile）を差し込む（本番は環境変数から。テストは確かめないもの）。
    pub fn with_turnstile(mut self, turnstile: Arc<Turnstile>) -> Self {
        self.turnstile = turnstile;
        self
    }

    /// Push 通知の登録の前のボット除け（Turnstile）。
    pub fn turnstile(&self) -> &Turnstile {
        self.turnstile.as_ref()
    }

    /// 設定。
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// 時計。
    pub fn clock(&self) -> &dyn Clock {
        self.clock.as_ref()
    }

    /// 応答のキャッシュ。
    pub fn caches(&self) -> &Caches {
        &self.caches
    }

    /// 値段の置き場。
    pub fn prices(&self) -> &dyn PriceStore {
        self.prices.as_ref()
    }

    /// プッシュ通知の一式（VAPID の鍵・購読の表など。W3-8 の配信も使う）。
    pub fn push(&self) -> &Push {
        self.push.as_ref()
    }

    /// Netdata へ出すゲージ（Python の `_web_gauges`）。
    pub fn gauges(&self) -> Vec<(&'static str, f64)> {
        self.caches.gauges()
    }

    /// 1 つのリクエストに答える（層の順はモジュールの説明）。
    pub async fn respond(self: &Arc<Self>, incoming: Incoming) -> Reply {
        let path = sycs_web::path::decoded(&incoming.path);
        let url_path = sycs_web::path::url_path(&path);
        // 1. ServerErrorMiddleware。
        match self.secured(&incoming, &path, &url_path).await {
            Ok(mut reply) => {
                // 2. GZipMiddleware（Vary だけ）。本文が空の答え（www への付け替えなど）には付かない。
                // Python では、内側の BaseHTTPMiddleware が本文を流れの形で渡すので、本文があれば大きさに
                // かかわらず圧縮の対象になって Vary が付く。本文が空だと「小さくて、続きも無い答え」として
                // そのまま通り、Vary は付かない（starlette の GZip の IdentityResponder・GZipResponder）。
                if !reply.body.is_empty() {
                    reply.add_vary("Accept-Encoding");
                }
                reply
            }
            Err(crash) => {
                error!(
                    "要求の処理で拾えなかった例外が起きました（素の 500 を返します）: method={} path={url_path} {}: {}",
                    incoming.method, crash.kind, crash.message
                );
                Reply::plain_server_error()
            }
        }
    }

    /// 3. SecurityHeadersMiddleware。
    async fn secured(
        self: &Arc<Self>,
        incoming: &Incoming,
        path: &str,
        url_path: &str,
    ) -> Result<Reply, Crash> {
        let mut reply = self.rate_limited(incoming, path, url_path).await?;
        security::add_headers(&mut reply);
        Ok(reply)
    }

    /// 4. RateLimitMiddleware。
    async fn rate_limited(
        self: &Arc<Self>,
        incoming: &Incoming,
        path: &str,
        url_path: &str,
    ) -> Result<Reply, Crash> {
        if url_path.starts_with("/api/") {
            let now = self.clock.monotonic();
            let (client_ip, used_cf) = self
                .limiter
                .client_ip(incoming.client.as_deref(), &incoming.headers);
            let config = self.limiter.config();
            if config.require_cf_connecting_ip && !used_cf {
                return Ok(Reply::json(403, &json!({"detail": "Forbidden"})));
            }
            let is_calculate = url_path == CALCULATE_PATH;
            let (bucket, limit) = if is_calculate {
                ("calculate", config.calculate_per_minute)
            } else {
                ("default", config.per_minute)
            };
            let bucket_key = format!("{bucket}:{client_ip}");
            if !self
                .limiter
                .allow(&self.shared, &bucket_key, now, limit)
                .await
            {
                let retry_after = WINDOW_SECONDS.to_string();
                return Ok(Reply::json_with_headers(
                    429,
                    &json!({"detail": "Too Many Requests"}),
                    &[("Retry-After", retry_after.as_str())],
                ));
            }
        }
        self.trusted_host(incoming, path, url_path).await
    }

    /// 5. TrustedHostMiddleware。
    async fn trusted_host(
        self: &Arc<Self>,
        incoming: &Incoming,
        path: &str,
        url_path: &str,
    ) -> Result<Reply, Crash> {
        let host = incoming
            .headers
            .get("host")
            .map(|value| latin1(value.as_bytes()));
        match self.config.allowed_hosts.check(host.as_deref()) {
            HostCheck::Valid => self.dispatch(incoming, path, url_path).await,
            HostCheck::Invalid => Ok(Reply::plain(400, "Invalid host header")),
            HostCheck::RedirectToWww => {
                // starlette は `URL(scope=scope)` の netloc の前に `www.` を付ける。netloc は読んだ Host の
                // `host[:port]`（大文字小文字は見出しのまま）。ポートが 65535 を超えるときは、Python は待ち受けの
                // 口から組み立てるが、Rust はそれを知らないので、ポートを落とした host にする。
                let authority = netloc(host.as_deref()).unwrap_or_else(|| {
                    sycs_web::host::parse(host.as_deref())
                        .map_or_else(String::new, |parsed| parsed.host)
                });
                let url = with_query(
                    format!("{}://www.{authority}{url_path}", incoming.scheme),
                    incoming.query.as_deref(),
                );
                Ok(Reply::redirect(307, &url))
            }
        }
    }

    /// 6. 経路を引いて係に渡し、断った係の失敗を答えにする（拾えなかった例外だけは `Err`）。
    async fn dispatch(
        self: &Arc<Self>,
        incoming: &Incoming,
        path: &str,
        url_path: &str,
    ) -> Result<Reply, Crash> {
        let found = routing::find(&self.routes, &incoming.method, path);
        match found {
            Found::Endpoint(route, params) => {
                let req = Req {
                    method: incoming.method.clone(),
                    path: path.to_string(),
                    url_path: url_path.to_string(),
                    query: incoming.query.clone(),
                    headers: incoming.headers.clone(),
                    body: incoming.body.clone(),
                    params,
                    client: incoming.client.clone(),
                    scheme: incoming.scheme.clone(),
                };
                match (route.handler())(Arc::clone(self), req).await {
                    Ok(reply) => Ok(reply),
                    Err(Failure::Http(error)) => Ok(error.reply()),
                    Err(Failure::Validation(errors)) => Ok(validation_reply(&errors)),
                    Err(Failure::Crash(crash)) => Err(crash),
                }
            }
            Found::MethodNotAllowed(route) => Ok(HttpError::new(405, "Method Not Allowed")
                .header("Allow", &route.allow())
                .reply()),
            Found::Redirect(candidate) => Ok(slash_redirect(incoming, &candidate)),
            Found::NotFound => Ok(HttpError::new(404, "Not Found").reply()),
        }
    }
}

/// `?` と問い合わせを付ける（問い合わせが空なら付けない。starlette の `URL(scope=…)`）。
fn with_query(mut url: String, query: Option<&str>) -> String {
    if let Some(query) = query.filter(|q| !q.is_empty()) {
        url.push('?');
        url.push_str(query);
    }
    url
}

/// `URL(scope=scope)` の netloc（starlette 1.10.0）。`Host` が読めて、ポートが 65535 までなら、読んだ
/// `host[:port]`。そうでなければ `None`（Python は待ち受けの口から組み立てる。Rust はそれを知らない）。
fn netloc(host_header: Option<&str>) -> Option<String> {
    sycs_web::host::parse(host_header)
        .filter(sycs_web::host::ParsedHost::is_valid_port)
        .map(|parsed| parsed.authority())
}

/// 末尾の `/` の付け替え（Starlette の `redirect_slashes`。Host と scheme から組み立て、問い合わせを付ける）。
///
/// Host が無い・読めないときは、Python は待ち受けの口から組み立てるが、Rust はパスだけにする（nginx の後ろでは
/// Host はいつもある。管理画面の写しと同じ）。
fn slash_redirect(incoming: &Incoming, candidate: &str) -> Reply {
    let escaped = sycs_web::path::url_path_escaped(candidate);
    let host = incoming
        .headers
        .get("host")
        .map(|value| latin1(value.as_bytes()));
    let url = match netloc(host.as_deref()) {
        Some(netloc) => format!("{}://{netloc}{escaped}", incoming.scheme),
        None => escaped,
    };
    Reply::redirect(307, &with_query(url, incoming.query.as_deref()))
}

/// axum の組み立て。全部の要求を [`WebApp::respond`] に渡す（`/health` も Python と同じく層を通す）。
pub fn router(app: Arc<WebApp>) -> Router {
    Router::new().fallback(serve_request).with_state(app)
}

async fn serve_request(State(app): State<Arc<WebApp>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let peer = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip().to_string());
    let forwarded = proxy::resolve(&app.config().trusted, peer.as_deref(), &parts.headers);
    let body = match axum::body::to_bytes(body, MAX_BODY_BYTES).await {
        Ok(body) => body,
        Err(e) => {
            debug!("本文を読めませんでした（大きすぎるか、途中で切れた。413 を返します）: {e}");
            return Reply::plain(413, "Payload Too Large").into_response();
        }
    };
    let incoming = Incoming {
        method: parts.method,
        path: parts.uri.path().to_string(),
        query: parts.uri.query().map(str::to_string),
        headers: parts.headers,
        body,
        client: forwarded.client,
        scheme: forwarded.scheme,
    };
    app.respond(incoming).await.into_response()
}
