//! 管理画面の結合テストで共通に使う道具: テストの中に立てる偽物の Discord、基準に書いた要求の作り直し、答えの比べ方。
//!
//! HTML の答えは、class 属性・スタイルシートの `<link>`・`data-ui-extra` の行を除いてから基準と比べる
//! （[`without_styling`]。画面を Tailwind CSS と daisyUI で作り直したため）。この比べ方そのもののテストは
//! `tests/support_compare.rs`。
//!
//! 偽物の Discord は、基準を作った Python の偽物（`fixtures/fake_discord.py`）と同じ決まりで答える: 例に書いた
//! 「メソッド パス 認証の種類」（無ければ「メソッド パス」）の答えを返し、届いた要求（メソッド・パス・
//! Authorization・Content-Type・本文）を控える。例に無い要求には 500 を返し、控えに `unexpected` を付ける。
//! 答え方に `headers`（名前 → 値）があればその見出しも付け（429 の `Retry-After`）、`delay`（秒）があればそれだけ
//! 待ってから答える（読み上げの声を見切る例。どちらも A5）。同じ偽物を、読み上げの API（Style-Bert-VITS2 の
//! `/models/info`）の偽物にも使う。
//!
//! 使わない道具があるテストもあるので、未使用の警告は止めてある。
#![allow(dead_code)]

use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::Response;
use serde_json::{Map, Value, json};
use sycs_admin::app::{Incoming, Reply};

/// Python の偽物と同じ、API の前置き（`/api/v10`）。控えるパスはこれを落としたもの。
pub const API_PREFIX: &str = "/api/v10";

#[derive(Default)]
struct Script {
    answers: Map<String, Value>,
    seen: Vec<Value>,
}

type Shared = Arc<Mutex<Script>>;

/// テストの中に立てる偽物の Discord。
pub struct FakeDiscord {
    api_base: String,
    script: Shared,
}

impl FakeDiscord {
    /// 127.0.0.1 の空いた口で待ち受ける。
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let script: Shared = Arc::default();
        let app = Router::new()
            .fallback(answer)
            .with_state(Arc::clone(&script));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            api_base: format!("http://{addr}{API_PREFIX}"),
            script,
        }
    }

    /// Discord の口に渡す API の場所（`http://127.0.0.1:口/api/v10`）。
    pub fn api_base(&self) -> &str {
        &self.api_base
    }

    /// 答え方を決める（`{"GET /users/@me Bearer": {...}}`）。控えは空にする。
    pub fn script(&self, answers: &Value) {
        let mut script = self.script.lock().unwrap_or_else(PoisonError::into_inner);
        script.answers = answers.as_object().cloned().unwrap_or_default();
        script.seen.clear();
    }

    /// 届いた要求（控えは空にする）。
    pub fn take(&self) -> Vec<Value> {
        let mut script = self.script.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut script.seen)
    }
}

/// 例の答え方を引く（認証の種類つき → 無し の順）。
fn lookup<'a>(
    answers: &'a Map<String, Value>,
    method: &str,
    path: &str,
    authorization: Option<&str>,
) -> Option<&'a Value> {
    if let Some(scheme) = authorization.and_then(|value| value.split(' ').next())
        && let Some(found) = answers.get(&format!("{method} {path} {scheme}"))
    {
        return Some(found);
    }
    answers.get(&format!("{method} {path}"))
}

/// 答え方から答えを作る（Python の `fake_discord.response_of` と同じ）。
fn response_of(spec: Option<&Value>) -> Response {
    let Some(spec) = spec else {
        return reply(500, Some("text/plain"), b"unexpected".to_vec());
    };
    let status = spec["status"].as_u64().unwrap_or(200);
    let (mut content_type, body) = if let Some(value) = spec.get("json") {
        (
            Some("application/json".to_string()),
            serde_json::to_vec(value).unwrap(),
        )
    } else if let Some(text) = spec.get("body") {
        (None, text.as_str().unwrap_or_default().as_bytes().to_vec())
    } else {
        (None, Vec::new())
    };
    if let Some(value) = spec.get("content_type") {
        content_type = value.as_str().map(str::to_string);
    }
    let mut response = reply(
        u16::try_from(status).unwrap(),
        content_type.as_deref(),
        body,
    );
    // 答え方の headers（名前 → 値。429 の Retry-After）。
    for (name, value) in spec["headers"].as_object().into_iter().flatten() {
        response.headers_mut().append(
            HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(value.as_str().unwrap_or_default()).unwrap(),
        );
    }
    response
}

fn reply(status: u16, content_type: Option<&str>, body: Vec<u8>) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::from_u16(status).unwrap();
    if let Some(content_type) = content_type {
        response.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_str(content_type).unwrap(),
        );
    }
    response
}

fn header_text(headers: &HeaderMap, name: &str) -> Value {
    headers.get(name).map_or(Value::Null, |value| {
        Value::String(String::from_utf8_lossy(value.as_bytes()).into_owned())
    })
}

async fn answer(State(script): State<Shared>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, 1 << 20)
        .await
        .unwrap_or_default();
    let target = parts
        .uri
        .path_and_query()
        .map_or("/", |target| target.as_str());
    let path = target.strip_prefix(API_PREFIX).unwrap_or(target);
    let authorization = header_text(&parts.headers, "authorization");
    let mut record = json!({
        "method": parts.method.as_str(),
        "path": path,
        "authorization": authorization,
        "content_type": header_text(&parts.headers, "content-type"),
        "body": String::from_utf8_lossy(&body),
    });
    let spec = {
        let mut script = script.lock().unwrap_or_else(PoisonError::into_inner);
        let spec = lookup(
            &script.answers,
            parts.method.as_str(),
            path,
            authorization.as_str(),
        )
        .cloned();
        if spec.is_none() {
            record["unexpected"] = Value::Bool(true);
        }
        script.seen.push(record);
        spec
    };
    // 答え方の delay（秒）だけ待ってから答える（控えは届いたときに残す。Python の偽物と同じ）。
    if let Some(delay) = spec.as_ref().and_then(|spec| spec["delay"].as_f64()) {
        tokio::time::sleep(std::time::Duration::from_secs_f64(delay)).await;
    }
    response_of(spec.as_ref())
}

/// 届いた要求の並びを、順番に頼らずに比べられる形にする（Python は 2 つの一覧を並べて取るので、届く順は決まらない）。
pub fn sorted_requests(requests: &[Value]) -> Vec<String> {
    let mut texts: Vec<String> = requests.iter().map(Value::to_string).collect();
    texts.sort();
    texts
}

/// 文字を latin-1 のバイトにする（基準の見出しは latin-1 で読んだ文字で書いてある）。
pub fn latin1_bytes(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| u8::try_from(u32::from(c)).expect("latin-1 の外の文字"))
        .collect()
}

/// 16 進の文字をバイトにする。
pub fn hex_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

/// 基準に書いた、Python が実際に送った要求（パス・見出し・本文）を作り直す。接続元は TestClient の `testclient`。
pub fn incoming(request: &Value) -> Incoming {
    let target = request["target"].as_str().unwrap();
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_string(), Some(query.to_string())),
        None => (target.to_string(), None),
    };
    let mut headers = HeaderMap::new();
    for pair in request["headers"].as_array().unwrap() {
        let name = HeaderName::from_bytes(pair[0].as_str().unwrap().as_bytes()).unwrap();
        let value = HeaderValue::from_bytes(&latin1_bytes(pair[1].as_str().unwrap())).unwrap();
        headers.append(name, value);
    }
    let body = request["body_hex"]
        .as_str()
        .map(hex_bytes)
        .unwrap_or_default();
    Incoming {
        method: Method::from_bytes(request["method"].as_str().unwrap().as_bytes()).unwrap(),
        path,
        query,
        headers,
        body: Bytes::from(body),
        peer: Some("testclient".to_string()),
    }
}

fn sorted_allow(value: &str) -> String {
    let mut words: Vec<&str> = value.split(',').map(str::trim).collect();
    words.sort_unstable();
    words.join(", ")
}

/// HTML の答えの `content-type` の頭。これで始まる答えは、本文を [`without_styling`] に通してから比べる。
pub const HTML_TYPE: &str = "text/html";

/// 見た目やブラウザの確かめのためだけに足した行に付ける印。この印を含む行は、[`without_styling`] が行ごと除く。
pub const UI_EXTRA: &str = "data-ui-extra";

/// HTML から、画面の作り直しで変わってよいものを除く。基準の本文と実際の本文の両方に掛けてから比べる。
///
/// 除くのは 3 つ（ほかは 1 文字も触らない）:
///
/// - 開きタグの中の ` class="…"`。前の空白 1 つごと、値は次の `"` まで。テンプレートに書いたものも、Rust が
///   組み立てる要素（`icon` の `<svg class="…">`）も同じ。名前がちょうど `class` で、`=` と `"` が間を空けずに
///   続くものだけを除く（単引用符や引用符なしの class は、テンプレートにも基準にも無い。書けば、違いとして出る）
/// - `rel` の語に `stylesheet` がある `<link>`。その行にほかに何も無ければ、行頭の空白と行末の改行ごと除く
///   （Python のころは 4〜5 本、いまは `css/app.css` の 1 本なので、行の数ごと違う）
/// - [`UI_EXTRA`]（`data-ui-extra`）を含む行。行頭の空白と行末の改行ごと除く。見た目やブラウザの確かめのため
///   だけに足した行に付ける印で、足してよいのは 1 行で完結する要素だけ（いまは、全部のページの `<head>` の
///   `<script src="…/browser-check.js" data-ui-extra></script>`）。基準には無い行なので、要素を足さない決まりの
///   ただ 1 つの例外になる（docs/DESIGN_SYSTEM.ja.md の 7.）
///
/// なぜこう比べるか: 基準（`fixtures/*/expected.json`）は Python のころの答えで、作り直す道具はもう無い
/// （docs/CI.ja.md の 3.）。画面は Tailwind CSS と daisyUI で作り直し、見た目は class だけで付けている（読み込む
/// CSS も `css/app.css` の 1 本にした）。それを除けば、要素の並び・文・ほかの属性・空白と改行は Python のころと
/// 変わらないので、そこはこれまでどおり基準と 1 文字ずつ比べる。見た目そのものは、手元の PC のブラウザで撮る
/// スクリーンショットで見る（CI では撮らない。docs/DESIGN_SYSTEM.ja.md の 6.）。
///
/// タグの読み方: `<` の次が ASCII の英字なら開きタグとして読み、属性の値は引用符の中を飛ばす（値の中の `>` で
/// タグを閉じない。値の中に ` class="…"` という文字があっても除かない）。タグの外の文は触らない（本文の中に
/// `class="…"` と書いてあっても残る）。閉じタグと `<!` で始まるもの（注釈・`<!DOCTYPE …>`）は、`<` だけを写して
/// 先へ進む（注釈やスクリプトの中に開きタグの形があれば、それも同じに読む。基準と答えの両方に同じに効くので、
/// 比べた結果は変わらない）。
pub fn without_styling(html: &str) -> String {
    let text: String = html
        .split_inclusive('\n')
        .filter(|line| !line.contains(UI_EXTRA))
        .collect();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = text[at..].find('<') {
        let open = at + found;
        out.push_str(&text[at..open]);
        if !text[open + 1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
            out.push('<');
            at = open + 1;
            continue;
        }
        let tag = start_tag(&text[open..]);
        at = open + tag.len;
        if !tag.stylesheet {
            out.push_str(&tag.kept);
            continue;
        }
        // スタイルシートの <link>。その行にほかに何も無ければ、行頭の空白と行末の改行ごと除く。
        let line_start = out.rfind('\n').map_or(0, |index| index + 1);
        let alone = out[line_start..]
            .bytes()
            .all(|byte| byte == b' ' || byte == b'\t');
        if alone && text[at..].starts_with('\n') {
            out.truncate(line_start);
            at += 1;
        }
    }
    out.push_str(&text[at..]);
    out
}

/// [`start_tag`] が読んだ開きタグ。
struct StartTag {
    /// タグの長さ（`<` から、それを閉じる `>` まで。閉じていなければ、残りの全部）。
    len: usize,
    /// class 属性を除いたタグ。
    kept: String,
    /// `rel` の語に `stylesheet` がある `<link>` か。
    stylesheet: bool,
}

/// HTML の空白（属性の区切り）。
fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

/// `from` から、`keep` に合うバイトを飛ばした先の位置（最後まで合えば長さ）。
fn skip_while(bytes: &[u8], from: usize, keep: impl Fn(u8) -> bool) -> usize {
    bytes[from..]
        .iter()
        .position(|&byte| !keep(byte))
        .map_or(bytes.len(), |index| from + index)
}

/// 属性の名前（とタグの名前）に入るバイトか。
fn is_name_byte(byte: u8) -> bool {
    !is_space(byte) && byte != b'>' && byte != b'/' && byte != b'='
}

/// `text` の頭（`<` と ASCII の英字）にある開きタグを 1 つ読む（[`without_styling`] の説明のタグの読み方）。
///
/// 区切りはどれも ASCII なので、切る位置は必ず文字の境目にある。
fn start_tag(text: &str) -> StartTag {
    let bytes = text.as_bytes();
    let tag_name_end = skip_while(bytes, 1, is_name_byte);
    let is_link = text[1..tag_name_end].eq_ignore_ascii_case("link");
    let mut kept = String::with_capacity(text.len().min(512));
    let mut copied = 0;
    let mut stylesheet = false;
    let mut pos = tag_name_end;
    loop {
        pos = skip_while(bytes, pos, is_space);
        match bytes.get(pos) {
            None => break,
            Some(&b'>') => {
                pos += 1;
                break;
            }
            Some(&b'/') => {
                pos += 1;
                continue;
            }
            Some(_) => {}
        }
        // 属性の名前（`=` から始まる崩れた名前は、その 1 文字を名前にして進む）。
        let name_start = pos;
        let name_end = skip_while(bytes, pos, is_name_byte).max(name_start + 1);
        let name = &text[name_start..name_end];
        pos = name_end;
        // 値（`=` の前後の空白も許す）。引用符で囲んだ値は、閉じる引用符まで（中の `>` や空白も値のうち）。
        let mut value = None;
        let mut closed = false;
        let equals = skip_while(bytes, name_end, is_space);
        if bytes.get(equals) == Some(&b'=') {
            let value_start = skip_while(bytes, equals + 1, is_space);
            match bytes.get(value_start) {
                Some(&quote @ (b'"' | b'\'')) => {
                    let inside = value_start + 1;
                    match text[inside..].find(char::from(quote)) {
                        Some(length) => {
                            value = Some(&text[inside..inside + length]);
                            closed = true;
                            pos = inside + length + 1;
                        }
                        None => {
                            value = Some(&text[inside..]);
                            pos = bytes.len();
                        }
                    }
                }
                _ => {
                    pos = skip_while(bytes, value_start, |byte| !is_space(byte) && byte != b'>');
                    value = Some(&text[value_start..pos]);
                }
            }
        }
        // ` class="…"`（前の空白 1 つと、閉じた二重引用符の値まで）を写さない。
        let class_attribute = name == "class" && text[name_end..].starts_with("=\"") && closed;
        if class_attribute && is_space(bytes[name_start - 1]) {
            kept.push_str(&text[copied..name_start - 1]);
            copied = pos;
        }
        if is_link
            && name.eq_ignore_ascii_case("rel")
            && value.is_some_and(|words| {
                words
                    .split_ascii_whitespace()
                    .any(|word| word.eq_ignore_ascii_case("stylesheet"))
            })
        {
            stylesheet = true;
        }
    }
    kept.push_str(&text[copied..pos]);
    StartTag {
        len: pos,
        kept,
        stylesheet,
    }
}

/// HTML の答えか（`content-type` が [`HTML_TYPE`] で始まる）。
pub fn is_html(headers: &[(String, String)]) -> bool {
    headers
        .iter()
        .any(|(name, value)| name == "content-type" && value.starts_with(HTML_TYPE))
}

/// 比べる見出しか。HTML の答えの `content-length` は比べない（class が変われば、本文の長さも変わる）。
fn compared_header(name: &str, html: bool) -> bool {
    !(html && name == "content-length")
}

/// 1 つの答えを Python の答えと比べ、違うところを並べる（状態・見出し〔名前の順。同じ名前の中は足した順〕・本文を
/// バイトまで。HEAD は本文を比べない。`allow` は語の並びを決めてから）。
///
/// HTML の答え（基準の `content-type` が `text/html` で始まるもの）だけは、本文を両方とも [`without_styling`] に
/// 通してから比べ、`content-length` を比べない。ほかの見出しと、HTML でない答え（JSON など）は、これまでどおり
/// 全部をバイトまで比べる。
pub fn compare_reply(want: &Value, got: &Reply, head: bool) -> Vec<String> {
    let mut wrong = Vec::new();
    let status = want["status"].as_u64().unwrap();
    if u64::from(got.status) != status {
        wrong.push(format!("状態: Python {status} / Rust {}", got.status));
    }
    let mut python: Vec<(String, String)> = want["headers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pair| {
            (
                pair[0].as_str().unwrap().to_string(),
                pair[1].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let html = is_html(&python);
    python.retain(|(name, _)| compared_header(name, html));
    let mut rust = got.headers.clone();
    rust.retain(|(name, _)| compared_header(name, html));
    rust.sort_by(|a, b| a.0.cmp(&b.0));
    let rust: Vec<(String, String)> = rust
        .into_iter()
        .map(|(name, value)| {
            let value = if name == "allow" {
                sorted_allow(&value)
            } else {
                value
            };
            (name, value)
        })
        .collect();
    if python != rust {
        wrong.push(format!(
            "見出し:\n    Python {python:?}\n    Rust   {rust:?}"
        ));
    }
    let body = want["body"].as_str().unwrap();
    if !head {
        if html {
            let want_text = without_styling(body);
            let got_text = without_styling(&String::from_utf8_lossy(&got.body));
            if got_text != want_text {
                wrong.push(format!(
                    "本文（class とスタイルシートを除いて。{}）:\n    Python {want_text:?}\n    Rust   {got_text:?}",
                    first_difference(&want_text, &got_text)
                ));
            }
        } else if got.body != body.as_bytes() {
            let got_text = String::from_utf8_lossy(&got.body);
            wrong.push(format!(
                "本文（{}）:\n    Python {body:?}\n    Rust   {got_text:?}",
                first_difference(body, &got_text)
            ));
        }
    }
    wrong
}

/// 最初に違う文字のあたり（長い HTML のどこが違うかを読むため）。
pub fn first_difference(want: &str, got: &str) -> String {
    let at = want
        .chars()
        .zip(got.chars())
        .take_while(|(a, b)| a == b)
        .count();
    let around =
        |text: &str| -> String { text.chars().skip(at.saturating_sub(40)).take(80).collect() };
    format!(
        "{at} 文字目から。Python …{:?}… / Rust …{:?}…",
        around(want),
        around(got)
    )
}

/// 違うところが無ければ通す。
pub fn finish(wrong: &[String]) {
    assert!(
        wrong.is_empty(),
        "Python と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
