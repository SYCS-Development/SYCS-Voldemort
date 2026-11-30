//! 許すホスト。Python の `webapp/security.py` の `load_allowed_hosts` と、starlette 1.10.0 の `TrustedHostMiddleware`
//! （`www_redirect=True`）の写し。
//!
//! - `ALLOWED_HOSTS` を `,` で割って前後の空白を落とし、空なら `localhost`・`127.0.0.1`・`::1`
//! - `*` だけなら誰でも通す。`*.example.com` は `.example.com` で終わる Host を通す（`example.com` そのものは通さない）。
//!   `*` をほかの位置に書いたもの・`*.` で始まらない `*` は、Python では起動の時点で `AssertionError`（Rust は起動しない）
//! - `Host` は形を確かめてから読む（`sycs_web::host`。starlette の `parse_host_header`）。読めなければ 400。
//!   読めたら、ポートを除いた host を**小文字にして**、小文字にした一覧と比べる（`Host: EXAMPLE.COM` も通る）
//! - IPv6 の Host（`[::1]:8000`）は `[::1]` と読むので、一覧に `[::1]` と書かないと通らない。既定の `::1` は
//!   効いていない（計画の 12.）
//! - 合わなければ 400 `Invalid host header`（text/plain）。ただし `www.<host>` が一覧にあれば、`www.` を付けた URL へ
//!   307 で付け替える
//!
//! starlette の 1.6 までは、`Host` を `:` で割っただけで、大文字小文字もそのまま比べていた。本番に入るのは 1.10.0 で、
//! 基準（`purity_options`）も 1.10.0 の答え。

/// 既定（`load_allowed_hosts` の、未設定・空のとき）。
pub const DEFAULT_ALLOWED_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

/// starlette の `ENFORCE_DOMAIN_WILDCARD`（`*` の書き方を間違えたときの文）。
pub const ENFORCE_DOMAIN_WILDCARD: &str = "Domain wildcard patterns must be like '*.example.com'.";

/// 許すホストの一覧。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowedHosts {
    patterns: Vec<String>,
    allow_any: bool,
}

/// Host を確かめた結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostCheck {
    /// 通す。
    Valid,
    /// `www.` を付けた URL へ付け替える（307）。
    RedirectToWww,
    /// 400 `Invalid host header`。
    Invalid,
}

impl AllowedHosts {
    /// `ALLOWED_HOSTS` の値（未設定は `None`）から作る。`*` の書き方が違えば `Err`（starlette の `AssertionError`）。
    pub fn from_setting(raw: Option<&str>) -> Result<Self, String> {
        let raw = sycs_web::proxy::python_strip(raw.unwrap_or_default());
        let mut patterns: Vec<String> = raw
            .split(',')
            .map(sycs_web::proxy::python_strip)
            .filter(|host| !host.is_empty())
            .map(str::to_string)
            .collect();
        if patterns.is_empty() {
            patterns = DEFAULT_ALLOWED_HOSTS
                .iter()
                .map(|h| h.to_string())
                .collect();
        }
        Self::new(patterns)
    }

    /// 一覧から作る（starlette の `TrustedHostMiddleware.__init__` の確かめつき）。
    pub fn new(patterns: Vec<String>) -> Result<Self, String> {
        for pattern in &patterns {
            let wildcard_inside = pattern.chars().skip(1).any(|c| c == '*');
            let bad_prefix =
                pattern.starts_with('*') && pattern != "*" && !pattern.starts_with("*.");
            if wildcard_inside || bad_prefix {
                return Err(format!("{ENFORCE_DOMAIN_WILDCARD}（{pattern}）"));
            }
        }
        let allow_any = patterns.iter().any(|pattern| pattern == "*");
        // starlette は一覧を小文字にして持つ（`[pattern.lower() for pattern in allowed_hosts]`）。
        let patterns = patterns
            .iter()
            .map(|pattern| pattern.to_lowercase())
            .collect();
        Ok(Self {
            patterns,
            allow_any,
        })
    }

    /// 一覧（小文字にしたもの。ログに出す用）。
    pub fn patterns(&self) -> &[String] {
        &self.patterns
    }

    /// `Host` の見出し（最初のもの。無ければ `None`）を確かめる。
    pub fn check(&self, host_header: Option<&str>) -> HostCheck {
        if self.allow_any {
            return HostCheck::Valid;
        }
        // 形が違う Host（空・空白・`/`・`@`・数字でないポートなど）は、一覧と比べる前に断る。
        let Some(parsed) = sycs_web::host::parse(host_header) else {
            return HostCheck::Invalid;
        };
        let lowered = parsed.host.to_lowercase();
        let host = lowered.as_str();
        let mut www = false;
        for pattern in &self.patterns {
            let wildcard = pattern.strip_prefix('*');
            if host == pattern || wildcard.is_some_and(|suffix| host.ends_with(suffix)) {
                return HostCheck::Valid;
            }
            if format!("www.{host}") == *pattern {
                www = true;
            }
        }
        if www {
            HostCheck::RedirectToWww
        } else {
            HostCheck::Invalid
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts(raw: &str) -> AllowedHosts {
        AllowedHosts::from_setting(Some(raw)).unwrap()
    }

    /// 一覧の読み方（空白・空の項目・未設定）と、`*` の書き方の確かめ。
    #[test]
    fn settings_are_read_like_load_allowed_hosts() {
        assert_eq!(
            hosts(" a.example , ,b.example ").patterns(),
            ["a.example", "b.example"]
        );
        assert_eq!(hosts(" , ").patterns(), DEFAULT_ALLOWED_HOSTS);
        assert_eq!(
            AllowedHosts::from_setting(None).unwrap().patterns(),
            DEFAULT_ALLOWED_HOSTS
        );
        for bad in ["a.*.example", "*example.com", "**"] {
            assert!(AllowedHosts::from_setting(Some(bad)).is_err(), "{bad}");
        }
        assert!(AllowedHosts::from_setting(Some("*,a.example")).is_ok());
    }

    /// Host の確かめ方（ポートを落とす・大文字小文字は問わない・`*.`・www への付け替え・IPv6・形の違う Host・
    /// Host が無い）。starlette 1.10.0 と同じ。
    #[test]
    fn hosts_are_checked_like_starlette() {
        let allowed = hosts("testserver,::1,WWW.Example.com,*.wild.example,[2001:db8::1]");
        assert_eq!(
            allowed.patterns(),
            [
                "testserver",
                "::1",
                "www.example.com",
                "*.wild.example",
                "[2001:db8::1]"
            ]
        );
        for (header, want) in [
            (Some("testserver"), HostCheck::Valid),
            (Some("testserver:8000"), HostCheck::Valid),
            (Some("TESTSERVER"), HostCheck::Valid),
            (Some("TestServer:8000"), HostCheck::Valid),
            (Some("A.Wild.Example"), HostCheck::Valid),
            (Some("EXAMPLE.com"), HostCheck::RedirectToWww),
            (Some("[2001:DB8::1]:8000"), HostCheck::Valid),
            (Some("testserver:99999"), HostCheck::Valid),
            (Some("testserver:"), HostCheck::Invalid),
            (Some("testserver:80a"), HostCheck::Invalid),
            (Some("test server"), HostCheck::Invalid),
            (Some("testserver/x"), HostCheck::Invalid),
            (Some("user@testserver"), HostCheck::Invalid),
            (Some(""), HostCheck::Invalid),
            (Some("::1"), HostCheck::Invalid),
            (Some("a.wild.example"), HostCheck::Valid),
            (Some("wild.example"), HostCheck::Invalid),
            (Some("xwild.example"), HostCheck::Invalid),
            (Some("example.com"), HostCheck::RedirectToWww),
            (Some("example.com:8000"), HostCheck::RedirectToWww),
            (Some("www.example.com"), HostCheck::Valid),
            (Some("[::1]:8000"), HostCheck::Invalid),
            (Some("evil.example"), HostCheck::Invalid),
            (None, HostCheck::Invalid),
        ] {
            assert_eq!(allowed.check(header), want, "{header:?}");
        }
        assert_eq!(hosts("*").check(None), HostCheck::Valid);
    }
}
