//! 経路の表。Python の `webapp/app.py` の登録の順（FastAPI は登録した順に引くので、順に意味がある）。
//!
//! Python の経路のうち、Rust が受けるのは `/health` と `/api/*`。`/`・`/index.html`・`/sw.js`・`/manifest.webmanifest`・
//! `/static`（mount）は nginx が返す（計画 7. と 11. の 2。W3-2）。FastAPI が自動で出していた `/docs`・`/docs/oauth2-redirect`・
//! `/redoc`・`/openapi.json` は出さない（11. の 1。本人が決めた）。どれも、ここでは受け皿に当たって 404 になる。
//!
//! **最後の受け皿（`/{page_path:path}`。GET だけ）が、ほかの経路に当たらなかった GET を全部受ける。** なので、POST だけの
//! 経路を GET で引くと（`GET /api/push/subscribe`）405 ではなく受け皿の 404 になり、知らないパスを POST・HEAD で引くと
//! 受け皿の 405 になる（どちらも Python と同じ）。
//!
//! あとの塊は、Python の順のとおりの位置に 1 行ずつ足す（下の表のコメントの位置）。

use axum::http::Method;
use sycs_web::reply::Reply;
use sycs_web::routing::Route;
use tracing::debug;

use crate::app::{Handler, Req, WebApp, handler};
use crate::errors::{Failure, HttpError};
use crate::forecast;
use crate::history;
use crate::prices;
use crate::push::api as push;

/// SPA の受け皿が index.html にしない、予約の先頭（Python の `RESERVED_TOP_LEVEL_PATHS`）。
pub const RESERVED_TOP_LEVEL_PATHS: [&str; 8] = [
    "api",
    "static",
    "health",
    "docs",
    "redoc",
    "openapi.json",
    "sw.js",
    "manifest.webmanifest",
];

/// 経路の表（Python の登録の順）。
pub fn default_routes() -> Vec<Route<Handler>> {
    let get = [Method::GET];
    let post = [Method::POST];
    vec![
        // `/`・`/index.html`・`/sw.js`・`/manifest.webmanifest` は nginx（W3-2）。
        Route::new("/health", &get, handler(health)),
        Route::new("/api/prices/history", &get, handler(history::price_history)),
        Route::new(
            "/api/prices/forecast-weekly",
            &get,
            handler(forecast::api::weekly_forecast),
        ),
        Route::new("/api/purity/options", &get, handler(prices::purity_options)),
        Route::new("/api/push/public-key", &get, handler(push::public_key)),
        Route::new("/api/push/subscribe", &post, handler(push::subscribe)),
        Route::new("/api/push/unsubscribe", &post, handler(push::unsubscribe)),
        Route::new("/api/prices/calculate", &get, handler(prices::calculate)),
        Route::new("/{page_path:path}", &get, handler(fallback_page)),
    ]
}

/// `/health`（Python の `health`。DB にもキャッシュにも触らない）。
async fn health(_app: std::sync::Arc<WebApp>, _req: Req) -> Result<Reply, Failure> {
    Ok(Reply::new(
        200,
        Some("application/json"),
        sycs_web::health::BODY.as_bytes().to_vec(),
    ))
}

/// SPA の受け皿（Python の `fallback_page`）。予約の先頭なら 404。ほかは Python なら index.html だが、Rust の Web には
/// 来ない（nginx が返す。W3-2）ので、同じ 404 にする。
async fn fallback_page(_app: std::sync::Arc<WebApp>, req: Req) -> Result<Reply, Failure> {
    let page_path = req.param("page_path").unwrap_or_default();
    let first = page_path.split('/').next().unwrap_or_default();
    if !RESERVED_TOP_LEVEL_PATHS.contains(&first) {
        debug!("SPA の受け皿の要求が Rust の Web に来ました（nginx が返すはず）: /{page_path}");
    }
    Err(HttpError::new(404, "Not Found").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 予約の先頭が Python と同じこと。
    #[test]
    fn reserved_paths_match_webapp() {
        let python = include_str!("../../../../webapp/app.py");
        for name in RESERVED_TOP_LEVEL_PATHS {
            assert!(python.contains(&format!("    \"{name}\",\n")), "{name}");
        }
        let start = python.find("RESERVED_TOP_LEVEL_PATHS = {").unwrap();
        let end = start + python[start..].find('}').unwrap();
        let count = python[start..end].matches("\",\n").count();
        assert_eq!(count, RESERVED_TOP_LEVEL_PATHS.len());
    }

    /// 表の最後が受け皿で、Python の登録の順（health → history → purity → push の 3 本 → calculate）であること。
    /// メソッドも Python の `@app.get`・`@app.post` と同じこと。
    #[test]
    fn the_table_keeps_the_python_order() {
        let routes = default_routes();
        let templates: Vec<String> = routes
            .iter()
            .map(|route| route.template().to_string())
            .collect();
        assert_eq!(
            templates,
            [
                "/health",
                "/api/prices/history",
                "/api/prices/forecast-weekly",
                "/api/purity/options",
                "/api/push/public-key",
                "/api/push/subscribe",
                "/api/push/unsubscribe",
                "/api/prices/calculate",
                "/{page_path:path}",
            ]
        );
        let python = include_str!("../../../../webapp/app.py");
        let mut last = 0;
        for route in &routes {
            let template = route.template();
            let decorator = format!("@app.{}(\"{template}\"", route.allow().to_lowercase());
            let at = python
                .find(&decorator)
                .unwrap_or_else(|| panic!("{decorator} が無い"));
            assert!(at > last, "{template} の順が Python と違う");
            last = at;
        }
    }
}
