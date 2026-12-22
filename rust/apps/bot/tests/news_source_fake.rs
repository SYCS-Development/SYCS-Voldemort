//! ニュースの記事の材料（`news_source`）を、テストの中で立てた偽物の Google News と記事のサイトに当てて確かめる。
//!
//! 偽物の答え方は、2026-12-21 に本物で確かめた形と同じ（転送用ページの `data-n-a-sg`・`data-n-a-ts`、batchexecute の
//! `garturlres` の並び）。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use sycs_bot::news_source::{ArticleSource, Miss, SourceConfig, TrustedDomains};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Default)]
struct Seen {
    /// 届いた要求（方法と道）。
    requests: Vec<String>,
    /// batchexecute に届いた本文。
    forms: Vec<String>,
}

type Shared = Arc<Mutex<Seen>>;

fn http(status: u16, ctype: &str, headers: &[(&str, String)], body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

const ARTICLE: &str = r#"<html><head><meta charset="utf-8"><meta property="og:description" content="媒体が書いた説明です。金価格が大きく下がりました。"></head>
<body><article><p>国際金価格が年初来高値から34%超下落し、トロイオンス当たり3,680ドル台に沈んだ。利上げが重荷になった。</p></article></body></html>"#;

fn answer(base: &str, method: &str, path: &str, form: &str) -> Vec<u8> {
    let html = |body: &str| http(200, "text/html; charset=utf-8", &[], body.as_bytes());
    if method == "GET"
        && let Some(id) = path.strip_prefix("/rss/articles/")
    {
        if id == "THROTTLE" {
            return http(429, "text/plain", &[], b"slow down");
        }
        if id == "NOSIG" {
            return html("<html>no signature</html>");
        }
        // 署名はページの終わり近く（本物と同じく、前に大きな詰め物）。
        let pad = "x".repeat(50_000);
        return html(&format!(
            r#"<html>{pad}<c-wiz><div jscontroller="aLI87" data-n-a-id="{id}" data-n-a-ts="1797806510" data-n-a-sg="SIG-{id}"></div></c-wiz></html>"#
        ));
    }
    if method == "POST" && path == "/_/DotsSplashUi/data/batchexecute" {
        // 送られた順に、ID から記事の場所を決めて答える。
        let decoded =
            percent_encoding::percent_decode_str(form.strip_prefix("f.req=").unwrap_or(""))
                .decode_utf8_lossy()
                .into_owned();
        if decoded.contains("SIG-BUSY") {
            return http(429, "text/plain", &[], b"slow down");
        }
        let freq: Value = serde_json::from_str(&decoded).unwrap_or(Value::Null);
        let mut entries: Vec<Value> = Vec::new();
        for rpc in freq[0].as_array().into_iter().flatten() {
            let inner: Value = serde_json::from_str(rpc[1].as_str().unwrap_or("")).unwrap();
            let id = inner[2].as_str().unwrap_or("");
            assert_eq!(inner[4], format!("SIG-{id}"), "署名を取り違えた");
            assert_eq!(inner[3], 1_797_806_510);
            let target = match id {
                "GONE" => json!(null),
                other => json!(format!(r#"["garturlres","{base}/article/{other}",1]"#)),
            };
            entries.push(json!([
                "wrb.fr", "Fbv4je", target, null, null, null, "generic"
            ]));
        }
        entries.push(json!(["di", 16]));
        let text = format!(")]}}'\n\n{}\n", Value::Array(entries));
        return http(200, "application/json", &[], text.as_bytes());
    }
    match (method, path) {
        ("GET", "/article/OK") => html(ARTICLE),
        // 転送を 1 回追う。
        ("GET", "/article/MOVED") => http(
            302,
            "text/plain",
            &[("Location", "/article/OK".to_string())],
            b"",
        ),
        // 転送が続く（上限を超える）。
        ("GET", "/article/LOOP") => http(
            302,
            "text/plain",
            &[("Location", "/article/LOOP".to_string())],
            b"",
        ),
        ("GET", "/article/THIN") => html("<html><body><p>短い</p></body></html>"),
        // 古い文字コードのページ（官公庁などにまだ多い）。見出しで Shift_JIS と言うもの、<meta> で EUC-JP と言うもの。
        ("GET", "/article/SJIS") => {
            let page = ARTICLE.replace(r#"<meta charset="utf-8">"#, "");
            let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode(&page);
            http(200, "text/html; charset=Shift_JIS", &[], &bytes)
        }
        ("GET", "/article/EUCJP") => {
            let page = ARTICLE.replace(
                r#"<meta charset="utf-8">"#,
                r#"<meta http-equiv="Content-Type" content="text/html; charset=EUC-JP">"#,
            );
            let (bytes, _, _) = encoding_rs::EUC_JP.encode(&page);
            http(200, "text/html", &[], &bytes)
        }
        ("GET", "/article/NOSUCHCHARSET") => {
            http(200, "text/html; charset=x-no-such", &[], ARTICLE.as_bytes())
        }
        ("GET", "/article/PDF") => http(200, "application/pdf", &[], b"%PDF"),
        _ => http(404, "text/plain", &[], b"no"),
    }
}

async fn start_fake() -> (String, Shared) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen: Shared = Arc::default();
    let (shared, origin) = (Arc::clone(&seen), base.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let (seen, origin) = (Arc::clone(&shared), origin.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                let header_end = loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let length: usize = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())?
                    })
                    .unwrap_or(0);
                while buf.len() < header_end + length {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let mut first = head.lines().next().unwrap_or("").split(' ');
                let method = first.next().unwrap_or("").to_string();
                let path = first.next().unwrap_or("").to_string();
                let form = String::from_utf8_lossy(&buf[header_end..]).to_string();
                {
                    let mut s = seen.lock().unwrap();
                    s.requests.push(format!("{method} {path}"));
                    if path.contains("batchexecute") {
                        s.forms.push(form.clone());
                    }
                }
                let _ = sock
                    .write_all(&answer(&origin, &method, &path, &form))
                    .await;
            });
        }
    });
    (base, seen)
}

fn source(base: &str) -> ArticleSource {
    ArticleSource::new(SourceConfig {
        google_base: base.into(),
        proxy: None,
        spacing: Duration::ZERO,
        // 偽物は 127.0.0.1 にいる（本番は内向きのアドレスを取らない）。
        allow_private: true,
        trusted: TrustedDomains::all(),
    })
}

fn gn(id: &str) -> String {
    format!("https://news.google.com/rss/articles/{id}?oc=5")
}

/// 転送用の URL を元の記事に直し（まとめて 1 回で尋ねる）、記事のページから説明と本文を取ること。取れない記事は None。
#[tokio::test(flavor = "multi_thread")]
async fn links_become_materials() {
    let (base, seen) = start_fake().await;
    let s = source(&base);
    let links = [
        gn("OK"),
        gn("MOVED"),
        gn("GONE"),
        gn("NOSIG"),
        gn("THIN"),
        gn("SJIS"),
        gn("PDF"),
        gn("LOOP"),
        format!("{base}/article/OK"),
        "ftp://example.com/x".to_string(),
    ];
    let refs: Vec<&str> = links.iter().map(String::as_str).collect();
    let got = s.materials(&refs).await;
    let ok = got[0].as_ref().expect("記事の材料を取れなかった");
    assert_eq!(ok.url, format!("{base}/article/OK"));
    assert_eq!(
        ok.description,
        "媒体が書いた説明です。金価格が大きく下がりました。"
    );
    assert!(ok.body.starts_with("国際金価格が年初来高値から34%超下落し"));
    // 転送を追った先の URL になる。
    assert_eq!(
        got[1].as_ref().map(|m| m.url.as_str()),
        Some(format!("{base}/article/OK").as_str())
    );
    // Shift_JIS のページも、見出しの文字コードで読む。
    assert_eq!(
        got[5].as_ref().map(|m| m.description.as_str()),
        Some("媒体が書いた説明です。金価格が大きく下がりました。")
    );
    // 直せない・署名が無い・HTML でない・転送が続く は None。
    for i in [2, 3, 6, 7] {
        assert!(
            got[i].is_none(),
            "{} の材料を作った: {:?}",
            links[i],
            got[i]
        );
    }
    // 中身の薄いページも取れる（足りるかは使い手が決める）。
    let thin = got[4].as_ref().expect("薄いページを取れなかった");
    assert!(thin.description.is_empty() && !thin.is_enough());
    // Google News の転送用でない http(s) のリンクは、そのまま記事として取る。
    assert!(got[8].is_some());
    assert!(got[9].is_none());
    let requests = seen.lock().unwrap().requests.clone();
    // batchexecute は 1 回だけ（署名の読めた 7 件をまとめて）。
    let asks = requests
        .iter()
        .filter(|r| r.contains("batchexecute"))
        .count();
    assert_eq!(asks, 1, "{requests:?}");
    assert_eq!(seen.lock().unwrap().forms.len(), 1);
    // 転送は上限（3 回）を超えたら止める: LOOP は 1 + 3 回。
    let loops = requests
        .iter()
        .filter(|r| r.ends_with("/article/LOOP"))
        .count();
    assert_eq!(loops, 4, "{requests:?}");
}

/// 取れた材料はリンクごとに覚え、2 回目は取りに行かないこと。
#[tokio::test(flavor = "multi_thread")]
async fn materials_are_remembered() {
    let (base, seen) = start_fake().await;
    let s = source(&base);
    let link = gn("OK");
    assert!(s.materials(&[link.as_str()]).await[0].is_some());
    let before = seen.lock().unwrap().requests.len();
    assert!(s.materials(&[link.as_str()]).await[0].is_some());
    assert_eq!(
        seen.lock().unwrap().requests.len(),
        before,
        "覚えた材料を取り直した"
    );
}

/// 転送用ページが 429 なら、その回の残りの記事は Google に尋ねない（続けると制限が延びる）。
#[tokio::test(flavor = "multi_thread")]
async fn a_throttled_google_stops_the_round() {
    let (base, seen) = start_fake().await;
    let s = source(&base);
    let links = [gn("OK"), gn("THROTTLE"), gn("MOVED")];
    let refs: Vec<&str> = links.iter().map(String::as_str).collect();
    let got = s.resolve(&refs).await;
    assert_eq!(got[0], Ok(format!("{base}/article/OK")));
    assert_eq!(got[1], Err(Miss::Throttled));
    assert_eq!(got[2], Err(Miss::Throttled), "429 のあとも尋ねた");
    let requests = seen.lock().unwrap().requests.clone();
    assert!(
        !requests.iter().any(|r| r.ends_with("/rss/articles/MOVED")),
        "{requests:?}"
    );
}

/// 取れなかったわけを、あとで取り直せば取れるもの（429）と、そうでないものに分けて返すこと。429 のあとでも、Google に
/// 尋ねなくてよいリンクは取ること。
#[tokio::test(flavor = "multi_thread")]
async fn misses_say_whether_to_try_again() {
    let (base, _seen) = start_fake().await;
    let s = source(&base);
    let links = [
        gn("GONE"),
        gn("PDF"),
        gn("OK"),
        gn("THROTTLE"),
        gn("MOVED"),
        format!("{base}/article/OK"),
    ];
    let refs: Vec<&str> = links.iter().map(String::as_str).collect();
    let got: Vec<Result<(), Miss>> = s
        .lookup(&refs)
        .await
        .into_iter()
        .map(|r| r.map(|_| ()))
        .collect();
    assert_eq!(
        got,
        [
            Err(Miss::Unavailable),
            Err(Miss::Unavailable),
            Ok(()),
            Err(Miss::Throttled),
            Err(Miss::Throttled),
            Ok(()),
        ]
    );
    // 元の URL をまとめて尋ねるところで断られたら、尋ねた分は全部あとで取り直せる。
    let got = s.resolve(&[&gn("BUSY"), &gn("MOVED")]).await;
    assert_eq!(got, vec![Err(Miss::Throttled); 2]);
}

/// 何を頼まれても 429 で断る偽物のプロキシ（WARP の出口が Google に絞られているときのまね）。届いた要求の
/// 1 行目を覚える。
async fn start_throttling_proxy() -> (String, Arc<Mutex<Vec<String>>>) {
    start_refusing_proxy(429).await
}

/// 何を頼まれても `status` で断る偽物のプロキシ（WARP の出口を断るサイトのまね）。届いた要求の 1 行目を覚える。
async fn start_refusing_proxy(status: u16) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let shared = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let seen = Arc::clone(&shared);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let head = String::from_utf8_lossy(&buf);
                let first = head.lines().next().unwrap_or("").to_string();
                seen.lock().unwrap().push(first);
                let _ = sock
                    .write_all(&http(status, "text/plain", &[], b"unusual traffic"))
                    .await;
            });
        }
    });
    (url, seen)
}

fn source_behind(base: &str, proxy: &str) -> ArticleSource {
    ArticleSource::new(SourceConfig {
        google_base: base.into(),
        proxy: Some(proxy.into()),
        spacing: Duration::ZERO,
        allow_private: true,
        trusted: TrustedDomains::all(),
    })
}

/// WARP（プロキシ）で 429 なら、家の回線（プロキシなし）から取り直し、その回の残りも家の回線で尋ねること
/// （2026-12-21 の本番で、RSS を取った 2 秒後に転送用ページが 429 になった）。
#[tokio::test(flavor = "multi_thread")]
async fn a_throttled_warp_falls_back_to_the_home_line() {
    let (base, seen) = start_fake().await;
    let (proxy, through_proxy) = start_throttling_proxy().await;
    let s = source_behind(&base, &proxy);
    let links = [gn("OK"), gn("MOVED")];
    let refs: Vec<&str> = links.iter().map(String::as_str).collect();
    let got = s.resolve(&refs).await;
    assert_eq!(
        got,
        vec![
            Ok(format!("{base}/article/OK")),
            Ok(format!("{base}/article/MOVED")),
        ]
    );
    // WARP には 1 回だけ（1 件目の転送用ページ）。そのあとは家の回線だけ。
    let proxied = through_proxy.lock().unwrap().clone();
    assert_eq!(proxied.len(), 1, "{proxied:?}");
    assert!(proxied[0].contains("/rss/articles/OK"), "{proxied:?}");
    let requests = seen.lock().unwrap().requests.clone();
    assert_eq!(
        requests,
        vec![
            "GET /rss/articles/OK".to_string(),
            "GET /rss/articles/MOVED".to_string(),
            "POST /_/DotsSplashUi/data/batchexecute".to_string(),
        ]
    );
}

/// 家の回線でも 429 なら、その回の残りは尋ねないこと（WARP と家の回線を行き来して何度も尋ねない）。
#[tokio::test(flavor = "multi_thread")]
async fn a_throttled_home_line_still_stops_the_round() {
    let (base, seen) = start_fake().await;
    let (proxy, through_proxy) = start_throttling_proxy().await;
    let s = source_behind(&base, &proxy);
    let links = [gn("THROTTLE"), gn("OK"), gn("MOVED")];
    let refs: Vec<&str> = links.iter().map(String::as_str).collect();
    let got = s.resolve(&refs).await;
    assert_eq!(got, vec![Err(Miss::Throttled); 3]);
    assert_eq!(through_proxy.lock().unwrap().len(), 1);
    let requests = seen.lock().unwrap().requests.clone();
    assert_eq!(requests, vec!["GET /rss/articles/THROTTLE".to_string()]);
}

/// 記事のページを WARP（プロキシ）で断られたら（403・429）、家の回線（プロキシなし）で 1 回取り直すこと
/// （2026-12-21 の本番で、毎日新聞が WARP からの取得を 403 で断った）。
#[tokio::test(flavor = "multi_thread")]
async fn an_article_refused_on_warp_is_fetched_on_the_home_line() {
    for status in [403, 429] {
        let (base, seen) = start_fake().await;
        let (proxy, through_proxy) = start_refusing_proxy(status).await;
        let s = source_behind(&base, &proxy);
        let material = s
            .fetch_material(&format!("{base}/article/OK"))
            .await
            .unwrap_or_else(|e| panic!("status={status}: 家の回線で取れなかった: {e}"));
        assert_eq!(
            material.description,
            "媒体が書いた説明です。金価格が大きく下がりました。"
        );
        let proxied = through_proxy.lock().unwrap().clone();
        assert_eq!(proxied.len(), 1, "status={status}: {proxied:?}");
        assert!(proxied[0].contains("/article/OK"), "{proxied:?}");
        assert_eq!(
            seen.lock().unwrap().requests,
            vec!["GET /article/OK".to_string()],
            "status={status}"
        );
    }
}

/// 断られた（403・429）のでない失敗は、家の回線で取り直さないこと（無いページを 2 回取りに行かない）。
#[tokio::test(flavor = "multi_thread")]
async fn other_article_failures_are_not_retried_on_the_home_line() {
    let (base, seen) = start_fake().await;
    let (proxy, through_proxy) = start_refusing_proxy(404).await;
    let s = source_behind(&base, &proxy);
    let error = s
        .fetch_material(&format!("{base}/article/OK"))
        .await
        .expect_err("404 なのに取れた");
    assert_eq!(error, "status=404");
    assert_eq!(through_proxy.lock().unwrap().len(), 1);
    assert!(
        seen.lock().unwrap().requests.is_empty(),
        "家の回線で取り直した"
    );
}

/// 記事のページは書かれた文字コードで読む（<meta> の EUC-JP も）。知らない名前の文字コードのページは読まない
/// （2026-12-21 の本番で、JRA のページが Shift_JIS で、概要なしになっていた）。
#[tokio::test(flavor = "multi_thread")]
async fn pages_are_read_in_their_declared_charset() {
    let (base, _seen) = start_fake().await;
    let s = source(&base);
    for path in ["SJIS", "EUCJP"] {
        let material = s
            .fetch_material(&format!("{base}/article/{path}"))
            .await
            .unwrap_or_else(|e| panic!("{path}: 読めなかった: {e}"));
        assert_eq!(
            material.description, "媒体が書いた説明です。金価格が大きく下がりました。",
            "{path}"
        );
        assert!(
            material
                .body
                .starts_with("国際金価格が年初来高値から34%超下落し"),
            "{path}: {}",
            material.body
        );
    }
    let error = s
        .fetch_material(&format!("{base}/article/NOSUCHCHARSET"))
        .await
        .expect_err("知らない文字コードなのに読んだ");
    assert_eq!(error, "読めない文字コードのページ");
}

/// 元の記事が信用できる媒体の一覧に無ければ、ページを取りに行かないこと（URL は直す）。
#[tokio::test(flavor = "multi_thread")]
async fn untrusted_articles_are_not_fetched() {
    let (base, seen) = start_fake().await;
    let s = ArticleSource::new(SourceConfig {
        google_base: base.clone(),
        proxy: None,
        spacing: Duration::ZERO,
        // 内向きでも取る設定にして、信用の一覧だけで止まることを見る。
        allow_private: true,
        trusted: TrustedDomains::only(&["example.com"]),
    });
    let link = gn("OK");
    assert!(s.materials(&[link.as_str()]).await[0].is_none());
    let requests = seen.lock().unwrap().requests.clone();
    assert!(
        !requests.iter().any(|r| r.contains("/article/")),
        "信用できない記事を取りに行った: {requests:?}"
    );
}

/// 本番の設定では、内向きのアドレスの記事は取らないこと（安全確認）。
#[tokio::test(flavor = "multi_thread")]
async fn private_addresses_are_refused_in_production() {
    let (base, seen) = start_fake().await;
    let s = ArticleSource::new(SourceConfig {
        google_base: base.clone(),
        ..SourceConfig::production(None, TrustedDomains::all())
    });
    let result = s.fetch_material(&format!("{base}/article/OK")).await;
    assert!(result.is_err(), "{result:?}");
    assert!(
        seen.lock().unwrap().requests.is_empty(),
        "内向きの記事を取りに行った"
    );
}
