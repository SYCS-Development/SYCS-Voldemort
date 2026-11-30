//! 経路の引き方。Starlette の `Router.__call__`（と FastAPI の `APIRoute`）の写し。係の型は使う側が決める（`H`）。
//!
//! - 経路は、uvicorn が `%XX` を戻したあとのパスで引く（[`crate::path::decoded`]。`%2F` は区切りになる）
//! - 経路の形は Starlette と同じ正規表現（`{名前}` は `[^/]+`、`{名前:path}` は `.*`、`{名前:int}` は `[0-9]+`）。
//!   Python の `$` は末尾の改行 1 つの前でも当たるので、`\n?\z` で終える（`/api/purity/options%0A` も当たる）。
//!   `.` は改行に当たらないので、途中に改行のあるパスは `{名前:path}` にも当たらない
//! - 登録した順に見て、パスとメソッドの両方が合う最初の経路で答える。パスだけ合うものがあれば、最初のその経路の
//!   メソッドで 405（`Allow`）。FastAPI の経路は GET に HEAD を足さないので、HEAD も 405
//! - どれでもなければ、`/` 以外は末尾の `/` を付けた・全部落としたパスで引き直し、何か当たれば（メソッドは見ない）
//!   307 で付け替え先へ。それも無ければ 404
//!
//! 管理画面（`apps/admin` の `routing`）にも同じ写しがある（係の型が管理画面のもので、既定の回数の制限の印を持つ）。
//! そちらをここへ寄せるのは、管理画面の塊と並んで動いている間は避けた（W3-1 の HANDBACK）。

use axum::http::Method;
use regex::Regex;

/// 1 つの経路（形・メソッド・係）。
pub struct Route<H> {
    template: String,
    pattern: Regex,
    names: Vec<String>,
    methods: Option<Vec<Method>>,
    handler: H,
}

impl<H> std::fmt::Debug for Route<H> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Route")
            .field("template", &self.template)
            .field("methods", &self.methods)
            .finish_non_exhaustive()
    }
}

/// 経路の形を Starlette の `compile_path` と同じ正規表現にする（名前の並びも返す）。
fn compile(template: &str) -> (Regex, Vec<String>) {
    let mut pattern = String::from("^");
    let mut names = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}').map(|i| open + i) else {
            break;
        };
        pattern.push_str(&regex::escape(&rest[..open]));
        let inner = &rest[open + 1..close];
        let (name, convertor) = inner.split_once(':').unwrap_or((inner, "str"));
        let body = match convertor {
            "path" => ".*",
            "int" => "[0-9]+",
            _ => "[^/]+",
        };
        pattern.push_str(&format!("(?P<{name}>{body})"));
        names.push(name.to_string());
        rest = &rest[close + 1..];
    }
    pattern.push_str(&regex::escape(rest));
    pattern.push_str("\n?\\z");
    let regex = Regex::new(&pattern).unwrap_or_else(|e| {
        panic!("経路の形 {template} を正規表現にできない（コードの書き間違い）: {e}")
    });
    (regex, names)
}

impl<H> Route<H> {
    /// 経路（`@app.get(…)`・`@app.post(…)` など。受けるメソッドを並べる）。
    pub fn new(template: &str, methods: &[Method], handler: H) -> Self {
        let (pattern, names) = compile(template);
        Self {
            template: template.to_string(),
            pattern,
            names,
            methods: Some(methods.to_vec()),
            handler,
        }
    }

    /// `app.mount(prefix, …)`（`{prefix}/{path:path}`。メソッドは見ない）。
    pub fn mount(prefix: &str, handler: H) -> Self {
        let (pattern, names) = compile(&format!("{prefix}/{{path:path}}"));
        Self {
            template: prefix.to_string(),
            pattern,
            names,
            methods: None,
            handler,
        }
    }

    /// 経路の形（登録した文字）。
    pub fn template(&self) -> &str {
        &self.template
    }

    /// 係。
    pub fn handler(&self) -> &H {
        &self.handler
    }

    /// 405 の `Allow`（登録したメソッドを `, ` でつなぐ。Python は set の並び）。
    pub fn allow(&self) -> String {
        self.methods
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(Method::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// パスが形に合えば、パラメータ（名前と値）を返す。
    fn capture(&self, path: &str) -> Option<Vec<(String, String)>> {
        let captures = self.pattern.captures(path)?;
        Some(
            self.names
                .iter()
                .map(|name| {
                    let value = captures.name(name).map_or("", |m| m.as_str());
                    (name.clone(), value.to_string())
                })
                .collect(),
        )
    }

    fn accepts(&self, method: &Method) -> bool {
        self.methods
            .as_ref()
            .is_none_or(|methods| methods.contains(method))
    }
}

/// 引いた結果。
pub enum Found<'a, H> {
    /// パスとメソッドが合った経路と、パラメータ。
    Endpoint(&'a Route<H>, Vec<(String, String)>),
    /// パスだけ合った（最初のその経路）。405。
    MethodNotAllowed(&'a Route<H>),
    /// 末尾の `/` を付け替えたパス（307）。
    Redirect(String),
    /// どれにも当たらない（404）。
    NotFound,
}

impl<H> std::fmt::Debug for Found<'_, H> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Endpoint(route, params) => f
                .debug_tuple("Endpoint")
                .field(route)
                .field(params)
                .finish(),
            Self::MethodNotAllowed(route) => f.debug_tuple("MethodNotAllowed").field(route).finish(),
            Self::Redirect(to) => f.debug_tuple("Redirect").field(to).finish(),
            Self::NotFound => f.write_str("NotFound"),
        }
    }
}

/// 戻したパスとメソッドで経路を引く（モジュールの説明の順）。
pub fn find<'a, H>(routes: &'a [Route<H>], method: &Method, path: &str) -> Found<'a, H> {
    let mut partial: Option<&Route<H>> = None;
    for route in routes {
        let Some(params) = route.capture(path) else {
            continue;
        };
        if route.accepts(method) {
            return Found::Endpoint(route, params);
        }
        partial = partial.or(Some(route));
    }
    if let Some(route) = partial {
        return Found::MethodNotAllowed(route);
    }
    if path != "/" {
        let candidate = if path.ends_with('/') {
            path.trim_end_matches('/').to_string()
        } else {
            format!("{path}/")
        };
        if routes
            .iter()
            .any(|route| route.capture(&candidate).is_some())
        {
            return Found::Redirect(candidate);
        }
    }
    Found::NotFound
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Vec<Route<&'static str>> {
        vec![
            Route::mount("/static", "static"),
            Route::new("/health", &[Method::GET], "health"),
            Route::new("/api/apps/{app_id}", &[Method::GET], "get"),
            Route::new("/api/apps/{app_id}", &[Method::PUT], "put"),
            Route::new("/api/push/subscribe", &[Method::POST], "subscribe"),
            Route::new("/{page_path:path}", &[Method::GET], "fallback"),
        ]
    }

    fn kind(found: &Found<'_, &'static str>) -> String {
        match found {
            Found::Endpoint(route, params) => format!("ok {} {params:?}", route.handler()),
            Found::MethodNotAllowed(route) => format!("405 {}", route.allow()),
            Found::Redirect(to) => format!("307 {to}"),
            Found::NotFound => "404".to_string(),
        }
    }

    /// 末尾の改行・パラメータ・最初のパスだけ合う経路の Allow・mount・受け皿を Starlette と同じに引くこと。
    #[test]
    fn routes_are_found_like_starlette() {
        let routes = table();
        let get = Method::GET;
        assert_eq!(kind(&find(&routes, &get, "/health\n")), "ok health []");
        assert_eq!(
            kind(&find(&routes, &get, "/api/apps/a\n")),
            "ok get [(\"app_id\", \"a\\n\")]"
        );
        assert_eq!(
            kind(&find(&routes, &Method::POST, "/api/apps/a")),
            "405 GET"
        );
        assert_eq!(kind(&find(&routes, &Method::HEAD, "/health")), "405 GET");
        // POST だけの経路を GET で引くと、受け皿（GET の {page_path:path}）に当たる（405 にならない）。
        assert_eq!(
            kind(&find(&routes, &get, "/api/push/subscribe")),
            "ok fallback [(\"page_path\", \"api/push/subscribe\")]"
        );
        assert_eq!(
            kind(&find(&routes, &Method::POST, "/api/nope")),
            "405 GET"
        );
        assert_eq!(
            kind(&find(&routes, &Method::DELETE, "/static/a.css")),
            "ok static [(\"path\", \"a.css\")]"
        );
        assert_eq!(
            kind(&find(&routes, &get, "/")),
            "ok fallback [(\"page_path\", \"\")]"
        );
    }

    /// 途中に改行のあるパスは受け皿にも当たらず、末尾の `/` を付け替えて当たれば 307、当たらなければ 404 になること。
    #[test]
    fn newlines_inside_the_path_skip_the_fallback() {
        let routes = table();
        let get = Method::GET;
        assert_eq!(kind(&find(&routes, &get, "/a\nb")), "404");
        assert_eq!(kind(&find(&routes, &Method::POST, "/a\nb")), "404");
        assert_eq!(kind(&find(&routes, &get, "/health\n/")), "307 /health\n");
        assert_eq!(kind(&find(&routes, &get, "/health\n\n")), "404");
        let only_health = vec![Route::new("/health", &[Method::GET], "health")];
        assert_eq!(kind(&find(&only_health, &get, "/health///")), "307 /health");
        assert_eq!(kind(&find(&only_health, &get, "/")), "404");
        assert_eq!(only_health[0].template(), "/health");
    }
}
