//! 購読の送り先（endpoint）の確かめ。Python の `webapp/app.py` の `_validate_push_endpoint` と、そこから呼ぶ
//! `services/url_safety.py` の `validate_public_http_url_async(endpoint, allow_http=False)`。計画の 2. の push/subscribe。
//!
//! 1. Python の strip
//! 2. URL の形（sycs-core の `url_safety::parse_target`。https だけ・ユーザー情報なし・ホストあり・localhost でない）。
//!    アドレスがそのまま書いてあればそれを、ホストの名前なら ASCII にして（`url_safety::ascii_hostname`）名前を引き
//!    （[`Resolver`]。Python の `loop.getaddrinfo`）、**1 つ残らず**公開アドレスであること（`url_safety::reject_non_public`）。
//!    通らなければ 400 `無効なPush endpointです: <理由>`（理由は Python の `URLSafetyError` と同じ文）
//! 3. ホスト（`urlparse(endpoint).hostname` を小文字に）が空なら 400 `無効なPush endpointです: hostが不正です`
//!    （2. を通ったあとは空にならないが、Python のまま残す）
//! 4. `PUSH_ALLOWED_ENDPOINT_SUFFIXES` があれば、ホストがそのどれかと同じか `.<それ>` で終わること。違えば 400
//!    `Push endpoint のホストが許可リスト外です`
//!
//! 名前を引けなかったときの理由は、Python の `socket.gaierror` の文（`[Errno -2] Name or service not known` など）に
//! そろえる（[`SystemResolver`]。glibc の `gai_strerror` の文から番号を戻す。見立て）。`EAI_SYSTEM`（OS の誤り）は、
//! Python では `gaierror` でない `OSError` になり、拾われずに 500 になるので、Rust も拾えなかった例外にする。
//!
//! Python と違うところ: 名前を引いて返ったアドレスに公開でないものが 2 つ以上あるとき、理由の文に出るアドレスは、Python
//! では set の並び（実行のたびに変わりうる）、Rust は小さい順の最初のもの。

use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;

use sycs_core::python_chars;
use sycs_core::url_safety::{
    Target, UrlSafetyError, ascii_hostname, hostname_of, parse_target, reject_non_public,
};
use sycs_web::proxy::python_strip;

use super::settings::PushSettings;
use crate::errors::{Crash, Failure, HttpError};

/// 名前を引けなかった理由。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    /// Python の `socket.gaierror` の文（`dns_resolution_failed:` のあとに入る）。
    Gai(String),
    /// OS の誤り（`EAI_SYSTEM`。Python では拾われずに 500）。
    Os(String),
}

/// 名前を引いた答えの future。
pub type ResolveFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<IpAddr>, ResolveError>> + Send + 'a>>;

/// 名前の引き方（Python の `loop.getaddrinfo(host, None, proto=IPPROTO_TCP)`。テストは偽物を差す）。
pub trait Resolver: Send + Sync {
    /// ASCII にしたホストの名前のアドレス（IPv4 と IPv6 の両方）。
    fn getaddrinfo<'a>(&'a self, host: &'a str) -> ResolveFuture<'a>;
}

/// OS の名前の引き方（tokio の `lookup_host`）。
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemResolver;

impl Resolver for SystemResolver {
    fn getaddrinfo<'a>(&'a self, host: &'a str) -> ResolveFuture<'a> {
        Box::pin(async move {
            match tokio::net::lookup_host((host, 0)).await {
                Ok(addresses) => Ok(addresses.map(|address| address.ip()).collect()),
                Err(error) => Err(gai_error(&error)),
            }
        })
    }
}

/// glibc の `gai_strerror` の文と、その番号（Python の `socket.gaierror` は `[Errno <番号>] <文>` と書く）。
const GAI_MESSAGES: [(i32, &str); 11] = [
    (-1, "Bad value for ai_flags"),
    (-2, "Name or service not known"),
    (-3, "Temporary failure in name resolution"),
    (-4, "Non-recoverable failure in name resolution"),
    (-5, "No address associated with hostname"),
    (-6, "ai_family not supported"),
    (-7, "ai_socktype not supported"),
    (-8, "Servname not supported for ai_socktype"),
    (-9, "Address family for hostname not supported"),
    (-10, "Memory allocation failure"),
    (-12, "Argument buffer overflow"),
];

/// Rust の名前の引き方の誤りを、Python の `socket.gaierror` の文に直す（直せない文はそのまま）。
pub fn gai_error(error: &std::io::Error) -> ResolveError {
    if error.raw_os_error().is_some() {
        return ResolveError::Os(error.to_string());
    }
    let text = error.to_string();
    let detail = text
        .strip_prefix("failed to lookup address information: ")
        .unwrap_or(&text);
    match GAI_MESSAGES.iter().find(|(_, message)| *message == detail) {
        Some((code, message)) => ResolveError::Gai(format!("[Errno {code}] {message}")),
        None => ResolveError::Gai(detail.to_string()),
    }
}

/// 公開の https の送り先か（Python の `validate_public_http_url_async(url, allow_http=False)`）。外の `Result` は
/// 拾えなかった例外、内の `Result` は `URLSafetyError`。
async fn check_public_https(
    url: &str,
    resolver: &dyn Resolver,
) -> Result<Result<(), UrlSafetyError>, Crash> {
    let mut addresses = match parse_target(url, false) {
        Err(error) => return Ok(Err(error)),
        Ok(Target::Address(address)) => vec![address],
        Ok(Target::Host(host)) => {
            let ascii = match ascii_hostname(&host) {
                Ok(ascii) => ascii,
                Err(error) => return Ok(Err(error)),
            };
            match resolver.getaddrinfo(&ascii).await {
                Ok(addresses) => addresses,
                Err(ResolveError::Gai(message)) => {
                    return Ok(Err(UrlSafetyError(format!(
                        "dns_resolution_failed:{message}"
                    ))));
                }
                Err(ResolveError::Os(message)) => return Err(Crash::new("OSError", message)),
            }
        }
    };
    addresses.sort();
    addresses.dedup();
    if addresses.is_empty() {
        return Ok(Err(UrlSafetyError("dns_resolution_empty".to_string())));
    }
    Ok(reject_non_public(&addresses))
}

/// 送り先を確かめ、strip したものを返す（モジュールの説明の 1.〜4.）。
pub async fn validate_push_endpoint(
    endpoint: &str,
    settings: &PushSettings,
    resolver: &dyn Resolver,
) -> Result<String, Failure> {
    let endpoint = python_strip(endpoint);
    if let Err(error) = check_public_https(endpoint, resolver).await? {
        let detail = format!("無効なPush endpointです: {error}");
        return Err(HttpError::new(400, &detail).into());
    }
    let host = hostname_of(endpoint)
        .ok()
        .flatten()
        .map(|host| python_chars::lower(&host))
        .unwrap_or_default();
    if host.is_empty() {
        return Err(HttpError::new(400, "無効なPush endpointです: hostが不正です").into());
    }
    let suffixes = &settings.allowed_endpoint_suffixes;
    if !suffixes.is_empty()
        && !suffixes
            .iter()
            .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
    {
        return Err(HttpError::new(400, "Push endpoint のホストが許可リスト外です").into());
    }
    Ok(endpoint.to_string())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;

    /// 決めた答えを返す名前の引き方（引いた名前を控える）。
    struct Table {
        answers: HashMap<&'static str, Result<Vec<IpAddr>, ResolveError>>,
        asked: Mutex<Vec<String>>,
    }

    impl Resolver for Table {
        fn getaddrinfo<'a>(&'a self, host: &'a str) -> ResolveFuture<'a> {
            self.asked.lock().unwrap().push(host.to_string());
            let answer = self.answers.get(host).cloned().unwrap_or_else(|| {
                Err(ResolveError::Gai(
                    "[Errno -2] Name or service not known".to_string(),
                ))
            });
            Box::pin(async move { answer })
        }
    }

    fn table() -> Table {
        let public: IpAddr = "142.250.196.106".parse().unwrap();
        let private: IpAddr = "10.0.0.5".parse().unwrap();
        let mut answers = HashMap::new();
        answers.insert("fcm.googleapis.com", Ok(vec![public]));
        answers.insert("internal.example", Ok(vec![public, private]));
        answers.insert("empty.example", Ok(Vec::new()));
        answers.insert("broken.example", Err(ResolveError::Os("boom".to_string())));
        Table {
            answers,
            asked: Mutex::new(Vec::new()),
        }
    }

    async fn detail(endpoint: &str, settings: &PushSettings, resolver: &Table) -> String {
        match validate_push_endpoint(endpoint, settings, resolver).await {
            Ok(endpoint) => format!("ok:{endpoint}"),
            Err(Failure::Http(error)) => error.detail,
            Err(other) => format!("{other:?}"),
        }
    }

    /// 形・名前・公開アドレス・許すホストの確かめが、Python と同じ順と同じ文で断ること。
    #[tokio::test]
    async fn endpoints_are_checked_like_python() {
        let settings = PushSettings::default();
        let resolver = table();
        let cases = [
            (
                " https://fcm.googleapis.com/fcm/send/x \n",
                "ok:https://fcm.googleapis.com/fcm/send/x",
            ),
            (
                "http://fcm.googleapis.com/x",
                "無効なPush endpointです: http_not_allowed",
            ),
            (
                "https://internal.example/x",
                "無効なPush endpointです: non_public_ip:10.0.0.5",
            ),
            (
                "https://empty.example/x",
                "無効なPush endpointです: dns_resolution_empty",
            ),
            (
                "https://nowhere.example/x",
                "無効なPush endpointです: dns_resolution_failed:[Errno -2] Name or service not known",
            ),
            (
                "https://a..b/x",
                "無効なPush endpointです: invalid_hostname:label empty or too long",
            ),
            ("https://8.8.8.8/x", "ok:https://8.8.8.8/x"),
        ];
        for (endpoint, want) in cases {
            assert_eq!(
                detail(endpoint, &settings, &resolver).await,
                want,
                "{endpoint:?}"
            );
        }
        let asked = resolver.asked.lock().unwrap().clone();
        assert_eq!(
            asked,
            [
                "fcm.googleapis.com",
                "internal.example",
                "empty.example",
                "nowhere.example"
            ]
        );
        let broken = validate_push_endpoint("https://broken.example/", &settings, &resolver).await;
        assert!(matches!(broken, Err(Failure::Crash(_))));
    }

    /// 許すホストの末尾: 同じか `.<末尾>` で終わるものだけ（ホストは小文字にして比べる。返す endpoint はそのまま）。
    #[tokio::test]
    async fn allowed_suffixes_limit_the_hosts() {
        let settings = PushSettings {
            allowed_endpoint_suffixes: vec!["googleapis.com".to_string()],
            ..PushSettings::default()
        };
        let resolver = table();
        assert_eq!(
            detail("https://FCM.GoogleAPIs.com/x", &settings, &resolver).await,
            "ok:https://FCM.GoogleAPIs.com/x"
        );
        assert_eq!(
            detail("https://8.8.8.8/x", &settings, &resolver).await,
            "Push endpoint のホストが許可リスト外です"
        );
    }

    /// Rust の名前の引き方の誤りの文を、Python の gaierror の文に直すこと。
    #[test]
    fn resolver_errors_read_like_python() {
        let error = std::io::Error::other(
            "failed to lookup address information: Name or service not known",
        );
        assert_eq!(
            gai_error(&error),
            ResolveError::Gai("[Errno -2] Name or service not known".to_string())
        );
        let unknown = std::io::Error::other("something else");
        assert_eq!(
            gai_error(&unknown),
            ResolveError::Gai("something else".to_string())
        );
        let os = std::io::Error::from_raw_os_error(5);
        assert!(matches!(gai_error(&os), ResolveError::Os(_)));
    }
}
