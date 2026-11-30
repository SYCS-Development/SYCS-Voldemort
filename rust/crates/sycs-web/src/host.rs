//! `Host` の見出しの読み方。starlette 1.10.0 の `starlette/_utils.py` の `parse_host_header` の写し。
//!
//! starlette は、`Host` をそのまま `:` で割るのをやめ、形を確かめてから使うようになった（URL のパスや宛先を変えうる
//! 文字を入れさせないため）。許すホストの確かめ（`TrustedHostMiddleware`）と、付け替え先を組み立てる
//! `URL(scope=…)`（`request.url`）の両方が、これを通して `Host` を読む。本番の Python に入っていたのは 1.10.0
//! （以前の requirements.txt は fastapi だけを固定していて、starlette はそのときの版が入っていた。手元に入っている
//! 古い版を読んで写すと、ここが食い違う。W3-1 で実際に食い違い、基準で分かった。その後は requirements.txt が
//! starlette を、constraints.txt がほかの間接の依存を固定した〔どちらも 2026-11-30 に Python と一緒に消した〕。
//! 写したのは、そこに書いてあった版のソース）。
//!
//! - 形は `host[:port]`。host は「英数字と `._~%!$&'()*+,;=-`」か、`[…]` で囲んだ IP の書き方（IPv6 か、
//!   `v<16 進>.…`）。port は数字だけ。全体がこの形でなければ読めない（`None`）
//! - `[…]` の中が IPv6 の形なら、本当に IPv6 として読めること（Python は `ipaddress.IPv6Address`、ここは
//!   `std::net::Ipv6Addr`。どちらも RFC 4291 の書き方を読む）
//! - host は囲みの `[` `]` を残し、大文字小文字は見出しのまま（比べる側が小文字にする）

use std::net::Ipv6Addr;
use std::sync::LazyLock;

use regex::Regex;

/// `_HOST_RE`（`re.IGNORECASE`）。Python は `fullmatch` で当てるので、前後に余計な文字があれば当たらない
/// （ここは `^`・`$` で同じにする。Rust の `$` は末尾の改行の前では当たらない）。
static HOST_RE: LazyLock<Regex> = LazyLock::new(|| {
    let pattern = concat!(
        r"(?i)^(?P<host>[a-z0-9._~%!$&'()*+,;=-]+|\[(?:(?P<ipv6>[a-f0-9]*:[a-f0-9.:]+)|",
        r"(?-i:v)[a-f0-9]+\.[a-z0-9._~!$&'()*+,;=:-]+)\])(?::(?P<port>[0-9]+))?$",
    );
    Regex::new(pattern).unwrap_or_else(|e| panic!("Host の正規表現を読めない: {e}"))
});

/// 読んだ `Host`（starlette の `ParsedHost`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedHost {
    /// ホスト（IP の書き方なら `[` `]` つき。大文字小文字は見出しのまま）。
    pub host: String,
    /// ポート（数字の文字のまま。無ければ `None`）。
    pub port: Option<String>,
}

impl ParsedHost {
    /// `authority`（`host` か `host:port`）。
    pub fn authority(&self) -> String {
        match &self.port {
            Some(port) => format!("{}:{port}", self.host),
            None => self.host.clone(),
        }
    }

    /// `is_valid_port`（先頭の 0 を落として 5 桁まで、65535 まで。ポートが無ければ真）。
    pub fn is_valid_port(&self) -> bool {
        let Some(port) = &self.port else {
            return true;
        };
        let digits = port.trim_start_matches('0');
        if digits.is_empty() {
            return true;
        }
        digits.len() <= 5 && digits.parse::<u32>().is_ok_and(|number| number <= 65_535)
    }
}

/// `parse_host_header(host_header)`。見出しが無い・形が違う・`[…]` の中が IPv6 として読めないなら `None`。
pub fn parse(header: Option<&str>) -> Option<ParsedHost> {
    let captures = HOST_RE.captures(header?)?;
    if let Some(ipv6) = captures.name("ipv6")
        && ipv6.as_str().parse::<Ipv6Addr>().is_err()
    {
        return None;
    }
    Some(ParsedHost {
        host: captures.name("host")?.as_str().to_string(),
        port: captures.name("port").map(|port| port.as_str().to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(header: &str) -> Option<(String, Option<String>)> {
        parse(Some(header)).map(|host| (host.host, host.port))
    }

    fn pair(host: &str, port: Option<&str>) -> Option<(String, Option<String>)> {
        Some((host.to_string(), port.map(str::to_string)))
    }

    /// 読める形（名前・ポート・IP の書き方）。大文字小文字と `[` `]` は残す。
    #[test]
    fn hosts_are_parsed_like_starlette() {
        assert_eq!(parsed("example.com"), pair("example.com", None));
        assert_eq!(
            parsed("Example.COM:8000"),
            pair("Example.COM", Some("8000"))
        );
        assert_eq!(parsed("127.0.0.1"), pair("127.0.0.1", None));
        assert_eq!(parsed("[::1]:8000"), pair("[::1]", Some("8000")));
        assert_eq!(parsed("[::FFFF:1.2.3.4]"), pair("[::FFFF:1.2.3.4]", None));
        assert_eq!(parsed("[v1.a:b]"), pair("[v1.a:b]", None));
        assert_eq!(
            parsed("a_b~c%20!$&'()*+,;="),
            pair("a_b~c%20!$&'()*+,;=", None)
        );
        assert_eq!(parse(None), None);
    }

    /// 読めない形（空・空白・パスや宛先を変えうる文字・数字でないポート・読めない IPv6・大文字の `V`）。
    #[test]
    fn malformed_hosts_are_refused() {
        for bad in [
            "",
            " example.com",
            "example.com ",
            "exa mple.com",
            "example.com/path",
            "user@example.com",
            "example.com#x",
            "example.com?x",
            "example.com\\x",
            "example.com:",
            "example.com:80a",
            "example.com:80:80",
            "example.com\n",
            "::1",
            "[::1",
            "[::g]",
            "[1:2]",
            "[1:2:3:4:5:6:7:8:9]",
            "[V1.a]",
            "[]",
            "日本.example",
        ] {
            assert_eq!(parse(Some(bad)), None, "{bad:?}");
        }
    }

    /// ポートの確かめ（65535 まで。先頭の 0 は数えない）と、`authority` の組み立て。
    #[test]
    fn ports_are_checked_like_starlette() {
        let port_is_valid = |header: &str| parse(Some(header)).unwrap().is_valid_port();
        for good in [
            "h",
            "h:0",
            "h:80",
            "h:65535",
            "h:000080",
            "h:0000065535",
            "h:00000",
        ] {
            assert!(port_is_valid(good), "{good}");
        }
        for bad in ["h:65536", "h:99999", "h:100000", "h:0000065536"] {
            assert!(!port_is_valid(bad), "{bad}");
        }
        assert_eq!(parse(Some("h:080")).unwrap().authority(), "h:080");
        assert_eq!(parse(Some("[::1]")).unwrap().authority(), "[::1]");
    }
}
