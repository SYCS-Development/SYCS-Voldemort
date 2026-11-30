//! VAPID の鍵の読み方・作り方・subject（`sycs_webapp::push::vapid`）が、本物の Python（`webapp/vapid_service.py`・
//! pywebpush 2.5.0・py_vapid 1.9.6）と同じ答えを返すこと。
//!
//! 基準は `fixtures/vapid_keys/expected.json`（generate.py が本物の Python で作った。例は cases.json。**鍵はどれも
//! テスト用の決め打ちの鍵**）:
//!
//! - keys: Rust が作る公開鍵が Python の `_public_key_to_vapid` と同じこと。Rust の書く PEM が、Python が読めると
//!   generate.py が確かめた形（`rustcrypto_pem`）とバイトまで同じこと（＝ Rust が作った鍵を Python へ戻しても読める）。
//!   Python が書いた PKCS#8・SEC1 の PEM を Rust が同じ鍵として読めること（＝ Python が作った鍵を Rust が読める）
//! - subjects: `_normalize_vapid_subject` と同じ subject と、警告するか
//! - configs: `load_vapid_config` と同じ設定か、Python が例外なら Rust も誤り。終わりの置き場のファイル（中身と権限）
//! - private_keys: 送るときの秘密鍵の読み方（pywebpush の `webpush`）が、同じ鍵か、どちらも読めないか
//!
//! `$tmp` は、例ごとの一時ディレクトリ（Python の道具も同じ印で書いた）。

use std::collections::BTreeMap;
use std::path::Path;

use p256::SecretKey;
use serde_json::{Map, Value, json};
use sycs_webapp::push::pybase64;
use sycs_webapp::push::vapid::{self, VapidError};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/vapid_keys");
/// 例の中の一時ディレクトリの印。
const TMP: &str = "$tmp";

fn read(name: &str) -> Value {
    let path = format!("{DIR}/{name}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{path} が読めません: {e}。基準はリポジトリに固定してある（作り直す道具は無い。docs/CI.ja.md の 3.）"
        )
    });
    serde_json::from_str(&text).unwrap()
}

/// 基準の節と、例の文書の同じ節の数が同じこと（どちらも固定なので、片方だけを手で直していないこと）。
fn same_count(data: &Value, document: &Value, section: &str) -> usize {
    let got = data[section].as_array().map_or(0, Vec::len);
    let want = document[section].as_array().map_or(0, Vec::len);
    assert_eq!(
        got, want,
        "基準の {section} が例の文書（cases.json）と違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
    );
    assert!(got > 0, "基準の {section} に例が無い");
    got
}

fn hex_bytes(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

/// 基準の `test_keys` のテスト用の鍵。
fn test_key(data: &Value, name: &str) -> SecretKey {
    let hex = data["test_keys"][name].as_str().unwrap();
    SecretKey::from_slice(&hex_bytes(hex)).unwrap()
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

#[cfg(unix)]
fn mode_text(path: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    format!("0o{mode:o}")
}

#[cfg(not(unix))]
fn mode_text(_path: &Path) -> String {
    String::new()
}

/// 基準の `files`（相対パス → `{"text"}`・`{"base64"}`・`{"dir": true}`）を、一時ディレクトリに同じく置く（0644）。
fn place_files(root: &Path, files: &Value) {
    for (name, entry) in files.as_object().into_iter().flatten() {
        let path = root.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        if entry["dir"].as_bool() == Some(true) {
            std::fs::create_dir(&path).unwrap();
            continue;
        }
        let bytes = match entry["text"].as_str() {
            Some(text) => text.as_bytes().to_vec(),
            None => pybase64::b64decode(entry["base64"].as_str().unwrap().as_bytes()).unwrap(),
        };
        std::fs::write(&path, bytes).unwrap();
        set_mode(&path, 0o644);
    }
}

/// ファイルの中身を基準の形に（UTF-8 なら text、そうでなければ base64）。
fn encoded(bytes: Vec<u8>) -> Map<String, Value> {
    let mut map = Map::new();
    match String::from_utf8(bytes) {
        Ok(text) => map.insert("text".to_string(), Value::String(text)),
        Err(error) => map.insert(
            "base64".to_string(),
            Value::String(pybase64::b64encode(error.as_bytes())),
        ),
    };
    map
}

fn walk(root: &Path, dir: &Path, tree: &mut BTreeMap<String, Value>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path
            .strip_prefix(root)
            .unwrap()
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        if path.is_dir() {
            tree.insert(name, json!({"dir": true}));
            walk(root, &path, tree);
        } else {
            let mut map = encoded(std::fs::read(&path).unwrap());
            map.insert("mode".to_string(), Value::String(mode_text(&path)));
            tree.insert(name, Value::Object(map));
        }
    }
}

/// 一時ディレクトリの中身（generate.py の `read_tree` と同じ形。相対パスの順）。
fn read_tree(root: &Path) -> Value {
    let mut tree = BTreeMap::new();
    walk(root, root, &mut tree);
    Value::Object(tree.into_iter().collect())
}

/// Rust が書く公開鍵と PEM が Python と同じで、Python の書いた PEM を Rust が同じ鍵として読めること。
#[test]
fn test_keys_are_written_and_read_like_python() {
    let data = read("expected.json");
    let document = read("cases.json");
    let keys = data["keys"].as_object().unwrap();
    assert_eq!(
        keys.len(),
        document["test_keys"].as_object().unwrap().len(),
        "基準の keys が例の文書と違う"
    );
    for (name, entry) in keys {
        let secret = test_key(&data, name);
        assert_eq!(
            vapid::public_key_b64url(&secret),
            entry["public_key"].as_str().unwrap(),
            "{name}: 配る公開鍵"
        );
        assert_eq!(
            vapid::private_key_pem(&secret).unwrap(),
            entry["rustcrypto_pem"].as_str().unwrap(),
            "{name}: Rust の書く PEM が、Python が読めると確かめた形と違う"
        );
        for field in ["python_pem", "python_sec1_pem", "rustcrypto_pem"] {
            let pem = entry[field].as_str().unwrap();
            let loaded = vapid::parse_private_key_pem(pem)
                .unwrap_or_else(|e| panic!("{name}: {field} を Rust が読めない: {e}"));
            assert!(
                loaded == secret,
                "{name}: {field} を Rust が別の鍵として読んだ"
            );
        }
    }
}

/// subject の決め方が `_normalize_vapid_subject` と同じこと（使う subject と、警告するか）。
#[test]
fn subjects_are_normalized_like_python() {
    let data = read("expected.json");
    same_count(&data, &read("cases.json"), "subjects");
    let mut wrong = Vec::new();
    for item in data["subjects"].as_array().unwrap() {
        let input = item["input"].as_str();
        let (subject, rejected) = vapid::normalize_vapid_subject(input);
        let want = item["subject"].as_str().unwrap();
        let warned = item["warned"].as_bool().unwrap();
        if subject != want || rejected.is_some() != warned {
            wrong.push(format!(
                "{input:?}: Python ({want:?}, 警告 {warned}) / Rust ({subject:?}, 警告 {})",
                rejected.is_some()
            ));
        }
    }
    assert!(wrong.is_empty(), "Python と違う:\n{}", wrong.join("\n"));
}

/// `load_vapid_config` と同じ設定（か、どちらも誤り）と、同じ置き場のファイルになること。
#[test]
fn configs_are_loaded_like_python() {
    let data = read("expected.json");
    same_count(&data, &read("cases.json"), "configs");
    let mut wrong = Vec::new();
    for case in data["configs"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        place_files(dir.path(), &case["files"]);
        let env: BTreeMap<String, String> = case["env"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, value)| (key.clone(), value.as_str().unwrap().replace(TMP, &root)))
            .collect();
        let lookup = move |key: &str| env.get(key).cloned();
        let generate_with = case["generate_with"].as_str().map(str::to_string);
        let generate = || -> Result<SecretKey, VapidError> {
            let key =
                generate_with.unwrap_or_else(|| panic!("「{name}」: 例に書いていない鍵の生成"));
            Ok(test_key(&data, &key))
        };
        let got = match vapid::load_vapid_config(&lookup, generate) {
            Ok(config) => {
                let private_key = config.private_key.map(|path| path.replace(&root, TMP));
                json!({
                    "public_key": config.public_key,
                    "private_key": private_key,
                    "subject": config.subject,
                })
            }
            Err(error) => json!({"error": error.to_string()}),
        };
        let want = &case["result"];
        let same = match (want.get("error"), got.get("error")) {
            (Some(_), Some(_)) => true,
            (None, None) => got == *want,
            _ => false,
        };
        if !same {
            wrong.push(format!(
                "「{name}」の設定:\n    Python {want}\n    Rust   {got}"
            ));
        }
        let files = read_tree(dir.path());
        if files != case["files_after"] {
            wrong.push(format!(
                "「{name}」の終わりのファイル:\n    Python {}\n    Rust   {files}",
                case["files_after"]
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "Python と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// 送るときの秘密鍵の読み方が pywebpush と同じ鍵になる（か、どちらも読めない）こと。
#[test]
fn private_keys_are_read_like_pywebpush() {
    let data = read("expected.json");
    same_count(&data, &read("cases.json"), "private_keys");
    let mut wrong = Vec::new();
    for case in data["private_keys"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        place_files(dir.path(), &case["files"]);
        let value = case["value"].as_str().unwrap().replace(TMP, &root);
        let got =
            vapid::pywebpush_private_key(&value).map(|secret| vapid::public_key_b64url(&secret));
        let want = case["result"]["public_key"].as_str();
        let same = match (&got, want) {
            (Ok(public), Some(want)) => public == want,
            (Err(_), None) => true,
            _ => false,
        };
        if !same {
            wrong.push(format!(
                "「{name}」: Python {} / Rust {got:?}",
                case["result"]
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "Python と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
