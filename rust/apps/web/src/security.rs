//! セキュリティの見出しと、経路ごとの Cache-Control。Python の `webapp/security.py` の `SecurityHeadersMiddleware` と、
//! `webapp/app.py` の `_cache_headers`・`NO_STORE_CACHE_CONTROL`（計画の 1.4）。
//!
//! 見出しは、拾えなかった例外の素の 500 以外の全部の答えに付く（許さない Host の 400、レート制限の 429、405 も）。
//! CSP の `'unsafe-inline'` と cloudflareinsights.com は、Python のコメントのとおり外すと画面と解析が止まる。

use sycs_web::reply::Reply;

/// CSP（`SecurityHeadersMiddleware` と同じ文字。基準の答えにも全文が出る）。
pub const CONTENT_SECURITY_POLICY: &str = concat!(
    "default-src 'self'; ",
    "script-src 'self' 'unsafe-inline' https://static.cloudflareinsights.com https://challenges.cloudflare.com; ",
    "script-src-elem 'self' 'unsafe-inline' https://static.cloudflareinsights.com https://challenges.cloudflare.com; ",
    "style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; ",
    "font-src 'self' https://fonts.gstatic.com; ",
    "img-src 'self' data: https:; ",
    "connect-src 'self' https: https://cloudflareinsights.com https://static.cloudflareinsights.com; ",
    "manifest-src 'self'; ",
    "worker-src 'self' blob:; ",
    // Push 通知の登録の前のボット除け（Cloudflare Turnstile。crate::turnstile）のスクリプトと見えない枠。
    "frame-src https://challenges.cloudflare.com; ",
    "frame-ancestors 'none'; ",
    "base-uri 'self'; ",
    "form-action 'self'",
);

/// 予測など、ブラウザにも CDN にも覚えさせない答えの Cache-Control（`NO_STORE_CACHE_CONTROL`）。
pub const NO_STORE: &str = "no-store, no-cache, must-revalidate, max-age=0";

/// `SecurityHeadersMiddleware.dispatch`（Python と同じ順に `headers[name] = value` で置く）。
pub fn add_headers(reply: &mut Reply) {
    reply.set("x-frame-options", "DENY");
    reply.set("x-content-type-options", "nosniff");
    reply.set("referrer-policy", "no-referrer");
    reply.set(
        "permissions-policy",
        "geolocation=(), microphone=(), camera=()",
    );
    reply.set(
        "strict-transport-security",
        "max-age=31536000; includeSubDomains",
    );
    reply.set("cross-origin-opener-policy", "same-origin");
    reply.set("cross-origin-resource-policy", "same-origin");
    reply.set("content-security-policy", CONTENT_SECURITY_POLICY);
}

/// `_cache_headers(n)` の値（CDN とブラウザの両方に同じ秒数を伝える）。
pub fn cache_control(ttl_seconds: u64) -> String {
    format!(
        "public, max-age={ttl_seconds}, s-maxage={ttl_seconds}, stale-while-revalidate={ttl_seconds}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cache-Control は CDN とブラウザに同じ秒数を伝える形（Python の頃の `_cache_headers` と同じ）。CSP の全文は、
    /// 基準の答え（`tests/fixtures/` の見出し）が確かめる。
    #[test]
    fn the_cache_control_tells_the_same_seconds_to_everyone() {
        assert_eq!(
            cache_control(20),
            "public, max-age=20, s-maxage=20, stale-while-revalidate=20"
        );
    }

    /// 8 つの見出しを置き、前からあった同じ名前は置き換えること。
    #[test]
    fn eight_headers_are_set() {
        let mut reply = Reply::plain(400, "Invalid host header");
        reply.append("x-frame-options", "SAMEORIGIN");
        add_headers(&mut reply);
        assert_eq!(reply.headers.len(), 2 + 8);
        assert_eq!(reply.header("x-frame-options"), Some("DENY"));
        assert_eq!(reply.header("referrer-policy"), Some("no-referrer"));
    }
}
