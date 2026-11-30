//! Web Push の送り方（`sycs_webapp::webpush` の ece・jwt・send）が、本物の pywebpush 2.5.0・py_vapid 1.9.6・
//! http_ece 1.2.1 と同じものを送ること。
//!
//! 基準は `fixtures/webpush/expected.json`（generate.py が、乱数〔salt と使い捨ての鍵〕と時計を決めた値にして、本物の
//! Python を偽物の Push サービスに当てたもの）。鍵はどれもテスト用（RFC 8291・RFC 6979 の例の値）。3 つを比べる:
//!
//! - ece: 同じ salt・使い捨ての鍵・受け手の鍵・rs で、http_ece と**同じバイト**の暗号文になること（レコードの切れ目も）。
//!   Python の暗号文を、Rust が受け手の秘密鍵で平文に戻せること
//! - sends: 同じ例を、このテストの中に立てた偽物の Push サービスに送り、答え（成功・購読を消すか・例外の種類・状態）と、
//!   届いた要求（メソッド・場所・見出し〔送る HTTP の道具が自分で付けるもの＝`transport_headers` は除く〕・Authorization
//!   の形と JWT の頭と claims・公開鍵・署名の長さ・**本文のバイト**・平文）が同じこと。署名は Python が乱数の k を使う
//!   のでバイトは比べず、Rust の署名が公開鍵で検証できること（`verified`）を比べる
//! - audiences: 送り先の URL と subject ごとの claims（aud・exp・sub。ASCII 以外の逃がし方も）か、断られたときの例外の型

mod webpush_support;

use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use p256::SecretKey;
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::pkcs8::EncodePrivateKey;
use serde_json::{Value, json};
use sycs_webapp::clock::FixedClock;
use sycs_webapp::push::pybase64::{b64decode, b64encode, urlsafe_b64encode_unpadded};
use sycs_webapp::push::vapid::{VapidConfig, VapidKeys, private_key_pem, public_key_b64url};
use sycs_webapp::webpush::ece;
use sycs_webapp::webpush::jwt::{self, EXPIRY_SECONDS};
use sycs_webapp::webpush::send::{FixedRandomness, PushSender, Subscription};
use webpush_support::{
    FakePushService, Received, b64url, closed_base, expand, pywebpush_key_bytes, read,
    secret_from_b64url, secret_from_hex,
};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/webpush");

/// テスト用の鍵（基準の test_keys。本番では使わない）。
struct Keys {
    vapid: SecretKey,
    receiver: SecretKey,
    receiver_public: String,
    auth: String,
    sender: SecretKey,
    salt: [u8; 16],
}

fn keys(data: &Value) -> Keys {
    let test = &data["test_keys"];
    let text = |key: &str| test[key].as_str().unwrap().to_string();
    Keys {
        vapid: secret_from_hex(&text("vapid")),
        receiver: secret_from_b64url(&text("receiver_private")),
        receiver_public: text("receiver_public"),
        auth: text("auth"),
        sender: secret_from_b64url(&text("sender_private")),
        salt: b64url(&text("salt")).try_into().unwrap(),
    }
}

fn now(data: &Value) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(data["now"].as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc)
}

/// 部分の例の名前が、例の文書（cases.json）と同じ並びであること。
fn same_names(cases: &Value, data: &Value, part: &str) {
    let names = |document: &Value| -> Vec<String> {
        document[part]
            .as_array()
            .unwrap()
            .iter()
            .map(|case| case["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        names(data),
        names(cases),
        "基準の {part} が例の文書と違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
    );
}

/// `vapid t=<JWT>,k=<公開鍵>` を、道具の `split_authorization` と同じ形にする（署名は長さと、公開鍵で検証できたか）。
fn split_authorization(value: &str, service: Option<&FakePushService>) -> Value {
    let Some((token, key)) = value
        .strip_prefix("vapid t=")
        .and_then(|rest| rest.split_once(",k="))
    else {
        return json!({"raw": value});
    };
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return json!({"raw": value});
    }
    let claims = String::from_utf8(b64url(parts[1])).unwrap();
    let signature = b64url(parts[2]);
    let input = format!("{}.{}", parts[0], parts[1]);
    let verified = VerifyingKey::from_sec1_bytes(&b64url(key))
        .ok()
        .zip(Signature::from_slice(&signature).ok())
        .is_some_and(|(verifying, signature)| {
            verifying.verify(input.as_bytes(), &signature).is_ok()
        });
    json!({
        "layout": "vapid t=$token,k=$key",
        "header": String::from_utf8(b64url(parts[0])).unwrap(),
        "claims": service.map_or_else(|| claims.clone(), |service| service.mark(&claims)),
        "signature_bytes": signature.len(),
        "key": key,
        "verified": verified,
    })
}

/// 暗号文が http_ece と同じバイトになり、Python の暗号文を Rust が平文に戻せること。
#[test]
fn records_match_http_ece() {
    let cases = read(DIR, "cases.json");
    let data = read(DIR, "expected.json");
    same_names(&cases, &data, "ece");
    let keys = keys(&data);
    let receiver_public = b64url(&keys.receiver_public);
    let auth = b64url(&keys.auth);
    let mut wrong = Vec::new();
    for case in data["ece"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let plain = expand(&case["text"]);
        let rs = u32::try_from(case["rs"].as_u64().unwrap()).unwrap();
        let got = ece::encrypt(
            plain.as_bytes(),
            &keys.salt,
            &keys.sender,
            &receiver_public,
            &auth,
            rs,
        );
        match (&got, case["body"].as_str()) {
            (Ok(body), Some(want)) => {
                if b64encode(body) != want {
                    wrong.push(format!(
                        "{name}: 暗号文が http_ece と違う\n  py {want}\n  rs {}",
                        b64encode(body)
                    ));
                }
                let python = b64decode(want.as_bytes()).unwrap();
                match ece::decrypt(&python, &keys.receiver, &auth) {
                    Ok(back) if back == plain.as_bytes() => {}
                    other => wrong.push(format!("{name}: Python の暗号文を戻せない（{other:?}）")),
                }
            }
            (Err(error), None) => {
                let want = case["error"]["message"].as_str().unwrap_or_default();
                if error.0 != want {
                    wrong.push(format!(
                        "{name}: 誤りの文が違う（py {want:?}・rs {:?}）",
                        error.0
                    ));
                }
            }
            (got, want) => wrong.push(format!("{name}: py {want:?}・rs {got:?}")),
        }
    }
    assert!(
        wrong.is_empty(),
        "http_ece と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// 例の private_key（raw・der・pem_file・broken_file・{"literal": …}・null）の VapidConfig（Rust の書き方の鍵で。
/// DER と PEM のバイトは Python と違うが、同じ鍵として読まれる）。
fn vapid_config(case: &Value, data: &Value, keys: &Keys, dir: &Path) -> VapidConfig {
    let name = case["name"].as_str().unwrap();
    let private = match case.get("private_key") {
        None => Some(urlsafe_b64encode_unpadded(&keys.vapid.to_bytes())),
        Some(Value::Null) => None,
        Some(Value::Object(spec)) => Some(spec["literal"].as_str().unwrap().to_string()),
        Some(Value::String(kind)) => Some(match kind.as_str() {
            "raw" => urlsafe_b64encode_unpadded(&keys.vapid.to_bytes()),
            "der" => urlsafe_b64encode_unpadded(keys.vapid.to_pkcs8_der().unwrap().as_bytes()),
            "pem_file" | "broken_file" => {
                let path = dir.join(format!("{name}.pem"));
                let text = if kind == "pem_file" {
                    private_key_pem(&keys.vapid).unwrap()
                } else {
                    "not a key\n".to_string()
                };
                std::fs::write(&path, text).unwrap();
                path.to_string_lossy().into_owned()
            }
            other => panic!("{name}: 知らない private_key（{other}）"),
        }),
        Some(other) => panic!("{name}: 知らない private_key（{other}）"),
    };
    let subject = case["subject"]
        .as_str()
        .or_else(|| data["subject"].as_str())
        .unwrap();
    VapidConfig {
        public_key: Some(public_key_b64url(&keys.vapid)),
        private_key: private,
        subject: subject.to_string(),
    }
}

/// 送り先の印（$server・$authority・$closed）を、いまの口に置き換える。
fn resolve(endpoint: &str, service: &FakePushService, closed: &str) -> String {
    endpoint
        .replace("$server", &service.base)
        .replace("$authority", &service.authority)
        .replace("$closed", closed)
}

/// Rust の偽物に届いた要求を、道具の `record_request` と同じ形にする（送る道具の見出しは除く）。
fn request_json(
    received: &Received,
    service: &FakePushService,
    transport: &[String],
    keys: &Keys,
    auth: &str,
) -> Value {
    let headers: Vec<Value> = received
        .headers
        .iter()
        .filter(|(name, _)| name != "authorization" && !transport.contains(name))
        .map(|(name, value)| json!([name, service.mark(value)]))
        .collect();
    let authorization = received
        .header("authorization")
        .map_or(Value::Null, |value| {
            split_authorization(value, Some(service))
        });
    let plaintext = if received.body.is_empty() {
        String::new()
    } else {
        let opened =
            ece::decrypt(&received.body, &keys.receiver, &pywebpush_key_bytes(auth)).unwrap();
        String::from_utf8(opened).unwrap()
    };
    json!({
        "method": received.method,
        "target": received.target,
        "headers": headers,
        "authorization": authorization,
        "body": b64encode(&received.body),
        "plaintext": plaintext,
    })
}

/// Python の要求から、送る道具の見出しを除く。
fn python_request(want: &Value, transport: &[String]) -> Value {
    let mut want = want.clone();
    let headers: Vec<Value> = want["headers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|pair| !transport.iter().any(|name| pair[0] == name.as_str()))
        .cloned()
        .collect();
    want["headers"] = Value::Array(headers);
    want
}

/// send_push と同じ答えと、同じ要求（本文のバイトまで）になること。
#[tokio::test]
async fn sends_match_pywebpush() {
    let cases = read(DIR, "cases.json");
    let data = read(DIR, "expected.json");
    same_names(&cases, &data, "sends");
    let keys = keys(&data);
    let transport: Vec<String> = data["transport_headers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap().to_string())
        .collect();
    let service = FakePushService::start().await;
    let closed = closed_base().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FixedClock {
        now: now(&data),
        monotonic: 0.0,
    };
    let randomness = FixedRandomness {
        ephemeral: keys.sender.clone(),
        salt: keys.salt,
    };
    let sender = PushSender::new(Arc::new(clock), Arc::new(randomness)).unwrap();
    let mut wrong = Vec::new();
    for case in data["sends"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let spec = case["endpoint"]
            .as_str()
            .map_or_else(|| format!("$server/push/{name}"), str::to_string);
        let endpoint = resolve(&spec, &service, &closed);
        let p256dh = case
            .get("p256dh")
            .map_or_else(|| keys.receiver_public.clone(), expand);
        let auth = case.get("auth").map_or_else(|| keys.auth.clone(), expand);
        let payload = case
            .get("payload")
            .map_or_else(|| expand(&data["default_payload"]), expand);
        let reply = case.get("reply").cloned().unwrap_or_else(|| json!(201));
        service.set_replies(&json!({"*": reply}));
        let vapid = vapid_config(case, &data, &keys, dir.path());
        let subscription = Subscription {
            endpoint: &endpoint,
            p256dh: &p256dh,
            auth: &auth,
        };
        let outcome = sender.send(&vapid, subscription, &payload).await;
        let got = json!({
            "ok": outcome.ok(),
            "remove": outcome.remove(),
            "kind": outcome.kind(),
            "status": outcome.rejected_status(),
        });
        let result = &case["result"];
        let want = json!({
            "ok": result["ok"],
            "remove": result["remove"],
            "kind": result["kind"],
            "status": result["status"],
        });
        if got != want {
            wrong.push(format!(
                "{name} の答え:\n  py {want}\n  rs {got}（{outcome:?}）"
            ));
        }
        let received = service.take();
        let python = case["requests"].as_array().unwrap();
        if received.len() != python.len() {
            wrong.push(format!(
                "{name}: 要求の数が違う（py {}・rs {}）",
                python.len(),
                received.len()
            ));
            continue;
        }
        for (got, want) in received.iter().zip(python) {
            let got = request_json(got, &service, &transport, &keys, &auth);
            let want = python_request(want, &transport);
            if got != want {
                wrong.push(format!("{name} の要求:\n  py {want}\n  rs {got}"));
            }
            let body = b64decode(want["body"].as_str().unwrap().as_bytes()).unwrap();
            if !body.is_empty() {
                let opened = ece::decrypt(&body, &keys.receiver, &pywebpush_key_bytes(&auth));
                if opened.as_deref() != Ok(want["plaintext"].as_str().unwrap().as_bytes()) {
                    wrong.push(format!(
                        "{name}: Python の本文を Rust が戻せない（{opened:?}）"
                    ));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "pywebpush と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// 送り先の URL と subject ごとの claims（か、断られたときの例外の型）が pywebpush と同じこと。
#[test]
fn audiences_match_pywebpush() {
    let cases = read(DIR, "cases.json");
    let data = read(DIR, "expected.json");
    same_names(&cases, &data, "audiences");
    let keys = keys(&data);
    let exp = now(&data).timestamp() + EXPIRY_SECONDS;
    let mut wrong = Vec::new();
    for case in data["audiences"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let subject = case["subject"]
            .as_str()
            .or_else(|| data["subject"].as_str())
            .unwrap();
        let vapid = VapidKeys {
            public_b64url: public_key_b64url(&keys.vapid),
            signing: SigningKey::from(&keys.vapid),
            subject: subject.to_string(),
        };
        let endpoint = case["endpoint"].as_str().unwrap();
        let got = match jwt::audience(endpoint).and_then(|aud| jwt::token(&vapid, &aud, exp)) {
            Err(error) => json!({"error": error.python_kind()}),
            Ok(token) => {
                let parsed =
                    split_authorization(&jwt::authorization(&token, &vapid.public_b64url), None);
                json!({"claims": parsed["claims"], "verified": parsed["verified"]})
            }
        };
        let want = match case.get("error") {
            Some(error) => json!({"error": error}),
            None => json!({"claims": case["claims"], "verified": case["verified"]}),
        };
        if got != want {
            wrong.push(format!("{name}（{endpoint:?}）:\n  py {want}\n  rs {got}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "pywebpush と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
