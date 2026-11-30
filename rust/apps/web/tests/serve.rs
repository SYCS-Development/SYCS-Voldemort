//! 公開サイトの API を本当に TCP で待ち受けて、axum の組み立て（全部の要求を層に通す・接続元を uvicorn と同じに直す・
//! 見出しの書き出し・HEAD の本文）が効いていること。あわせて、Python と変えると決めたところ（`/docs` などを出さない・
//! nginx が返す経路は Rust では 404）と、基準に例の無い層（`REQUIRE_CF_CONNECTING_IP` の 403）を確かめる。
//!
//! 基準との突き合わせ（`*_golden.rs`）は [`WebApp::respond`] を直に呼ぶ。ここでは、その前の axum の層を通す。

mod support;

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::json;
use sycs_web::probe::{self, Answer};
use sycs_web::serve;
use sycs_webapp::app::{self, WebApp};
use sycs_webapp::clock;
use sycs_webapp::config::Config;
use sycs_webapp::shared::SharedCache;

/// 見出し（名前と値）の並び。
type Headers<'a> = &'a [(&'a str, &'a str)];
/// 尋ねる 1 回（メソッド・パス・見出し）。
type Question<'a> = (&'a str, &'a str, Headers<'a>);

const NO_HEADERS: Headers<'static> = &[];

fn config(pairs: &[(&'static str, &'static str)]) -> Config {
    let env: HashMap<&str, &str> = pairs.iter().copied().collect();
    Config::from_lookup(move |key| env.get(key).map(|value| (*value).to_string())).unwrap()
}

/// 待ち受けて、順に尋ね、止める（値段の置き場は、例の service の無い偽物）。
async fn ask(config: Config, requests: &[Question<'_>]) -> Vec<Answer> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let prices = Arc::new(support::FakePrices::from_service(&json!({})));
    let state = WebApp::new(config, clock::system(), Arc::new(SharedCache::disabled()));
    let state = Arc::new(state.with_prices(prices));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = serve::serve(listener, app::router(state), async move {
        let _ = stopped.await;
    });
    let client = async move {
        let mut answers = Vec::new();
        for (method, target, headers) in requests {
            answers.push(probe::request(addr, method, target, headers).await.unwrap());
        }
        let _ = stop.send(());
        answers
    };
    let (served, answers) = tokio::join!(server, client);
    served.unwrap();
    answers
}

/// `/health` も層を通り（見出し 8 つと Vary）、HEAD は 405 で本文を送らない（大きさの見出しは GET と同じ）。
#[tokio::test]
async fn health_goes_through_the_layers_over_http() {
    let answers = ask(
        config(&[]),
        &[
            ("GET", "/health", NO_HEADERS),
            ("HEAD", "/api/purity/options", NO_HEADERS),
            ("GET", "/api/purity/options", NO_HEADERS),
        ],
    )
    .await;
    let health = &answers[0];
    assert_eq!(health.status, 200);
    assert_eq!(health.body, br#"{"status":"ok"}"#);
    assert_eq!(health.header("content-type"), Some("application/json"));
    assert_eq!(health.header("x-frame-options"), Some("DENY"));
    assert_eq!(health.header("vary"), Some("Accept-Encoding"));
    let head = &answers[1];
    assert_eq!(head.status, 405);
    assert_eq!(head.header("allow"), Some("GET"));
    assert_eq!(head.header("content-length"), Some("31"));
    assert!(head.body.is_empty());
    let options = &answers[2];
    assert_eq!(options.status, 200);
    assert_eq!(
        options.header("cache-control"),
        Some("public, max-age=3600, s-maxage=3600, stale-while-revalidate=3600")
    );
    assert!(
        String::from_utf8_lossy(&options.body).starts_with(r#"{"metals":{"gold":"#),
        "{}",
        String::from_utf8_lossy(&options.body)
    );
}

/// 信頼するプロキシ（127.0.0.1）から来た X-Forwarded-For で接続元を直し、レート制限はその相手で数えること
/// （同じ相手の 9 回目は 429、別の相手は 200）。
#[tokio::test]
async fn the_forwarded_client_is_counted_over_http() {
    let first: Headers<'_> = &[("x-forwarded-for", "203.0.113.5")];
    let other: Headers<'_> = &[("x-forwarded-for", "203.0.113.6")];
    let mut questions: Vec<Question<'_>> = vec![("GET", "/api/purity/options", first); 8];
    questions.push(("GET", "/api/purity/options", first));
    questions.push(("GET", "/api/purity/options", other));
    let answers = ask(config(&[("API_RATE_LIMIT_PER_MINUTE", "8")]), &questions).await;
    let statuses: Vec<u16> = answers.iter().map(|answer| answer.status).collect();
    assert_eq!(statuses, [200, 200, 200, 200, 200, 200, 200, 200, 429, 200]);
    assert_eq!(answers[8].header("retry-after"), Some("60"));
}

/// Python と変えると決めたところ: FastAPI の自動の文書は出さない（計画 11. の 1）。nginx が返す経路（`/`・`/index.html`・
/// `/sw.js`・`/static/…`）は、Rust に来ても 404（Python は 200。W3-2 で nginx が返す）。
#[tokio::test]
async fn docs_and_nginx_paths_are_not_served_here() {
    let targets = [
        "/docs",
        "/docs/oauth2-redirect",
        "/redoc",
        "/openapi.json",
        "/",
        "/index.html",
        "/sw.js",
        "/manifest.webmanifest",
        "/static/app.js",
        "/settings",
    ];
    let questions: Vec<Question<'_>> = targets
        .iter()
        .map(|target| ("GET", *target, NO_HEADERS))
        .collect();
    let answers = ask(config(&[]), &questions).await;
    for (target, answer) in targets.iter().zip(&answers) {
        assert_eq!(answer.status, 404, "{target}");
        assert_eq!(answer.body, br#"{"detail":"Not Found"}"#, "{target}");
    }
}

/// `REQUIRE_CF_CONNECTING_IP` が真なら、CF-Connecting-IP を使えなかった `/api/` の要求は 403（見出しは付く）。
/// `/health` には効かない。
#[tokio::test]
async fn cf_connecting_ip_can_be_required() {
    let with_cf: Headers<'_> = &[("cf-connecting-ip", "203.0.113.9")];
    let answers = ask(
        config(&[
            ("REQUIRE_CF_CONNECTING_IP", "true"),
            ("TRUST_CF_HEADERS", "true"),
        ]),
        &[
            ("GET", "/api/purity/options", NO_HEADERS),
            ("GET", "/api/purity/options", with_cf),
            ("GET", "/health", NO_HEADERS),
        ],
    )
    .await;
    assert_eq!(answers[0].status, 403);
    assert_eq!(answers[0].body, br#"{"detail":"Forbidden"}"#);
    assert_eq!(answers[0].header("x-content-type-options"), Some("nosniff"));
    assert_eq!(answers[1].status, 200);
    assert_eq!(answers[2].status, 200);
}
