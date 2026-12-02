//! DJAudio のキャッシュの置き場（開発者パネルが一覧・削除・掃除するところ）。Python の `webapp_admin/api/dev.py` の
//! `_cache_entries` と、`services/djaudio_cache.py` の `_delete_entry`・`_cleanup_expired`（Bot を渡さない呼び方）・
//! `_scan_expired`・`_cleanup_orphaned_tmp_files`。
//!
//! 置き場は 2 つある。新しいリンクは受け渡しの DB（`sycs_runtime`）の表（`sycs_core::db::djaudio`。Bot が入れる）、
//! DB へ移す前に作ったリンクは古い置き場（ボリュームのファイル）。開発者パネルは両方を扱う（[`DjaudioCache::listing`]・
//! [`DjaudioCache::delete_everywhere`]・[`DjaudioCache::purge`]）:
//!
//! - 一覧: DB の札（作った時刻の新しい順）のあとに、古い置き場のもの（下の Python の写し）。形は同じ（`token`・
//!   `title`〔空なら印〕・`guild_id`・`size_mb`〔大きさを MiB にして小数 2 桁〕・`expires_at`・`expired`）。DB に
//!   届かなければ警告を残して、古い置き場の分だけ
//! - 1 件削除: DB の札（塊も一緒に消える）と、古い置き場のファイルの両方。DB に届かなければ 503
//! - 期限切れの掃除: 古い置き場はいままでどおりここで消す。**DB の期限切れは消さず、Bot に依頼（`djaudio_cache`）を
//!   置く**（DB の札を消すのは Bot だけ。リンクを載せた Discord のメッセージも Bot が消す）
//!
//! 古い置き場は Bot と同じボリューム（`DJAUDIO_CACHE_DIR`）。ファイルは `<印>.mp3`（ほかの拡張子もある）と情報の
//! `<印>.json`。どれも Python の答えを写した:
//!
//! - 一覧（[`DjaudioCache::entries`]）: `*.json` を更新時刻の新しい順。読めない・JSON でない・期限を小数にできない
//!   （`float("abc")`）ものは飛ばす。情報が辞書でないとき（`meta.get` の `AttributeError`）と、期限が並びや辞書のとき
//!   （`float([…])` の `TypeError`）は、Python と同じく拾わない例外（500）
//! - 削除（[`DjaudioCache::delete_entry`]）: 配信できる拡張子の全部と `.json` を消す（無ければ黙って飛ばす）
//! - 掃除（[`DjaudioCache::cleanup_expired`]）: 期限を過ぎた（`いま > expires_at`。無ければ 0）情報を全部集めてから
//!   消す。読めない・JSON でない・`token` が無いものは警告して飛ばす。UTF-8 でない・辞書でない・期限が数でない
//!   （`None`・文字）ものは Python と同じく拾わない例外（集める途中で止まるので、何も消さない）。最後に、書きかけの
//!   まま 5 分を超えて残った `*.json.tmp` を消す
//!
//! Python と違うところ:
//!
//! - 更新時刻が同じファイルの並び: Python はディレクトリを読んだ順（ファイルシステムしだい）、Rust は名前の順
//! - 情報の JSON は serde_json で読む（`NaN`・`Infinity`・単独のサロゲートは読めない扱い。Bot が書かない値）
//! - 名前が UTF-8 でないファイルは見ない（Python はサロゲートに逃がして読む。Bot が作らない名前）

use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Map, Value};
use sycs_core::db::djaudio::{Entry, Store};
use tracing::{info, warn};

use crate::auth;
use crate::errors::{Crash, Failure, HttpError};
use crate::monitor::pyfloat;
use crate::python;

/// 配信できる拡張子（Python の `_CONTENT_TYPES` の鍵。消すときもこの順に試す）。
pub const EXTENSIONS: [&str; 4] = [".mp3", ".zip", ".ogg", ".wav"];
/// 置き場の既定（Python の `config.py` の `_default_djaudio_cache`。本番のイメージでは `/app/data/djaudio_cache`）。
pub const DEFAULT_DIR: &str = "/app/data/djaudio_cache";
/// 書きかけの一時ファイルを「落ちて残った」とみなすまでの秒数（`_TMP_ORPHAN_MAX_AGE_SEC`）。
pub const TMP_ORPHAN_MAX_AGE_SECONDS: f64 = 300.0;
/// DB の置き場を待つ上限（過ぎたら届かないとみなす）。
pub const STORE_TIMEOUT: Duration = Duration::from_secs(5);
/// DB の置き場に届かず、1 件削除できなかったとき（503）。
pub const STORE_UNAVAILABLE: &str =
    "DJAudio の置き場（受け渡しの DB）に届きませんでした。しばらくしてからやり直してください。";

/// 置き場（古い置き場のディレクトリと、DB の置き場）。
#[derive(Clone, Debug)]
pub struct DjaudioCache {
    dir: PathBuf,
    store: Option<Store>,
}

/// 期限切れの掃除で、DB の期限切れを消すよう Bot に依頼したときに、文の後ろに足すもの。
pub fn store_purge_asked(count: usize) -> String {
    format!(
        "（受け渡しの DB の期限切れ {count} 件は、Bot に削除を依頼しました。数十秒以内に消えます）"
    )
}
/// 期限切れの掃除で、Bot への依頼を置けなかったときに、文の後ろに足すもの。
pub const STORE_PURGE_UNSAVED: &str = "（受け渡しの DB の期限切れは、Bot への依頼を置けなかったので残っています。Bot が 60 秒ごとに消します）";
/// 期限切れの掃除で、DB に届かなかったときに、文の後ろに足すもの。
pub const STORE_PURGE_UNREACHABLE: &str =
    "（受け渡しの DB に届かなかったので、DB の期限切れは確かめていません）";

/// 期限切れの掃除（[`DjaudioCache::purge`]）で、DB の分をどうしたか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorePurge {
    /// DB の置き場を持たない・期限切れが無い。
    Nothing,
    /// DB の期限切れ（この数）を消すよう、Bot に依頼する（依頼を置くのは呼ぶ側）。
    AskBot(usize),
    /// DB に届かなかった（警告を残した）。
    Unreachable,
}

/// DB の札を、一覧の 1 件にする（古い置き場の 1 件と同じ形）。
pub fn store_entry(entry: &Entry, now: f64) -> Value {
    let title = if entry.title.is_empty() {
        entry.token.clone()
    } else {
        entry.title.clone()
    };
    let size_mb = pyfloat::round(entry.size_bytes.max(0) as f64 / 1024.0 / 1024.0, 2);
    let mut out = Map::new();
    out.insert("token".to_string(), Value::String(entry.token.clone()));
    out.insert("title".to_string(), Value::String(title));
    out.insert(
        "guild_id".to_string(),
        Value::String(entry.guild_id.clone()),
    );
    out.insert("size_mb".to_string(), Value::from(size_mb));
    out.insert("expires_at".to_string(), Value::from(entry.expires_at));
    out.insert("expired".to_string(), Value::Bool(entry.is_expired(now)));
    Value::Object(out)
}

/// 裏で回す（ファイルを読むので）。止まったら Python の `RuntimeError` の形の例外。
async fn blocking<T, F>(f: F) -> Result<T, Crash>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let joined = tokio::task::spawn_blocking(f).await;
    joined.map_err(|e| Crash::new("RuntimeError", format!("裏の処理が止まりました: {e}")))
}

/// pathlib の `stem`（最後の `.` より前。先頭の `.` だけのとき・末尾が `.` のときは名前のまま）。
fn stem(name: &str) -> &str {
    match name.rfind('.') {
        Some(at) if at > 0 && at < name.len() - 1 => &name[..at],
        _ => name,
    }
}

/// 更新時刻（UNIX 時間の秒）。
fn mtime(path: &Path) -> Option<f64> {
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
    let since = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(since.as_secs_f64())
}

/// Python の `bytes.decode("utf-8")` の誤り（`UnicodeDecodeError` の文）。
fn decode_error(bytes: &[u8], error: &std::str::Utf8Error) -> Crash {
    let start = error.valid_up_to();
    let (end, reason) = match error.error_len() {
        None => (bytes.len(), "unexpected end of data"),
        Some(len) => {
            let lead = bytes[start];
            let invalid_start = (0x80..=0xC1).contains(&lead) || lead >= 0xF5;
            let reason = if invalid_start {
                "invalid start byte"
            } else {
                "invalid continuation byte"
            };
            (start + len, reason)
        }
    };
    let message = if end - start == 1 {
        format!(
            "'utf-8' codec can't decode byte 0x{:02x} in position {start}: {reason}",
            bytes[start]
        )
    } else {
        let last = end - 1;
        format!("'utf-8' codec can't decode bytes in position {start}-{last}: {reason}")
    };
    Crash::new("UnicodeDecodeError", message)
}

/// `float(value)` の型の誤り（並び・辞書）。
fn float_type_error(value: &Value) -> Crash {
    let kind = python::type_name(value);
    let message = format!("float() argument must be a string or a real number, not '{kind}'");
    Crash::new("TypeError", message)
}

/// `float(meta.get("expires_at") or 0)`。読めない文字は `Ok(None)`（`ValueError`。その 1 件を飛ばす）。
fn expiry_of(value: Option<&Value>) -> Result<Option<f64>, Crash> {
    let Some(value) = value.filter(|v| python::truthy(v)) else {
        return Ok(Some(0.0));
    };
    match value {
        Value::Number(number) => Ok(Some(number.as_f64().unwrap_or(f64::INFINITY))),
        Value::Bool(_) => Ok(Some(1.0)),
        Value::String(text) => Ok(pyfloat::py_float(text)),
        other => Err(float_type_error(other)),
    }
}

/// `now > value`（`meta.get("expires_at", 0)`）。数・真偽でなければ Python と同じ `TypeError`。
fn is_past(now: f64, value: Option<&Value>) -> Result<bool, Crash> {
    match value {
        None => Ok(now > 0.0),
        Some(Value::Number(number)) => Ok(now > number.as_f64().unwrap_or(f64::INFINITY)),
        Some(Value::Bool(flag)) => Ok(now > f64::from(u8::from(*flag))),
        Some(other) => {
            let kind = python::type_name(other);
            let message = format!("'>' not supported between instances of 'float' and '{kind}'");
            Err(Crash::new("TypeError", message))
        }
    }
}

impl DjaudioCache {
    /// 置き場を決める（作らない。Python の管理画面も、無い置き場は空として読む）。DB の置き場は持たない。
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            store: None,
        }
    }

    /// DB の置き場（受け渡しの DB の表）も扱う。
    pub fn with_store(mut self, store: Store) -> Self {
        self.store = Some(store);
        self
    }

    /// 一覧（DB の札〔作った時刻の新しい順〕のあとに、古い置き場のもの〔[`DjaudioCache::entries`]〕）。DB に届かなければ
    /// 警告を残して、古い置き場の分だけ。
    pub async fn listing(&self, now: f64) -> Result<Vec<Value>, Crash> {
        let mut out = Vec::new();
        if let Some(store) = &self.store {
            match tokio::time::timeout(STORE_TIMEOUT, store.list()).await {
                Ok(Ok(entries)) => out.extend(entries.iter().map(|e| store_entry(e, now))),
                Ok(Err(e)) => warn!(
                    "DJAudio の置き場（DB）を読めませんでした（古い置き場の分だけ出します）: {e}"
                ),
                Err(_) => warn!(
                    "DJAudio の置き場（DB）が {} 秒で答えませんでした（古い置き場の分だけ出します）",
                    STORE_TIMEOUT.as_secs()
                ),
            }
        }
        let files = self.clone();
        out.extend(blocking(move || files.entries(now)).await??);
        Ok(out)
    }

    /// 1 件を消す（DB の札と塊、古い置き場のファイルの両方）。DB に届かなければ 503（古い置き場には触らない）。
    pub async fn delete_everywhere(&self, token: &str) -> Result<(), Failure> {
        if let Some(store) = &self.store {
            let tokens = [token.to_string()];
            match tokio::time::timeout(STORE_TIMEOUT, store.delete(&tokens)).await {
                Ok(Ok(0)) => {}
                Ok(Ok(_)) => info!(
                    "DJAudio のキャッシュを消しました（DB） token={}",
                    sycs_core::log::short_secret(&token)
                ),
                Ok(Err(e)) => {
                    warn!(
                        "DJAudio の札を置き場（DB）から消せませんでした（503 を返します） token={token}: {e}"
                    );
                    return Err(HttpError::with_detail(503, STORE_UNAVAILABLE).into());
                }
                Err(_) => {
                    warn!(
                        "DJAudio の置き場（DB）が答えず、札を消せませんでした（503 を返します） token={token}"
                    );
                    return Err(HttpError::with_detail(503, STORE_UNAVAILABLE).into());
                }
            }
        }
        let files = self.clone();
        let token = token.to_string();
        blocking(move || files.delete_entry(&token)).await?;
        Ok(())
    }

    /// 期限切れの掃除。古い置き場はここで消し（[`DjaudioCache::cleanup_expired`]）、DB の期限切れは数えるだけ（消すのは
    /// Bot。依頼を置くのは呼ぶ側）。
    pub async fn purge(&self, now: f64) -> Result<StorePurge, Crash> {
        let files = self.clone();
        blocking(move || files.cleanup_expired(now)).await??;
        let Some(store) = &self.store else {
            return Ok(StorePurge::Nothing);
        };
        match tokio::time::timeout(STORE_TIMEOUT, store.expired(now)).await {
            Ok(Ok(expired)) if expired.is_empty() => Ok(StorePurge::Nothing),
            Ok(Ok(expired)) => Ok(StorePurge::AskBot(expired.len())),
            Ok(Err(e)) => {
                warn!(
                    "DJAudio の期限切れを置き場（DB）から読めませんでした（DB の分は数えずに返します）: {e}"
                );
                Ok(StorePurge::Unreachable)
            }
            Err(_) => {
                warn!(
                    "DJAudio の置き場（DB）が {} 秒で答えませんでした（DB の分は数えずに返します）",
                    STORE_TIMEOUT.as_secs()
                );
                Ok(StorePurge::Unreachable)
            }
        }
    }

    /// 置き場の場所。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 名前が `suffix` で終わるもの（`glob("*.json")` など。ディレクトリも入る。並びは名前の順）。
    fn names_ending(&self, suffix: &str) -> Vec<String> {
        let Ok(dir) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut names: Vec<String> = dir
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.ends_with(suffix))
            .collect();
        names.sort();
        names
    }

    /// 一覧（`_cache_entries`。新しい順。1 件ずつ壊れていてもほかは返す）。`now` はいまの時刻（UNIX 時間の秒）。
    pub fn entries(&self, now: f64) -> Result<Vec<Value>, Crash> {
        let mut dated: Vec<(f64, String)> = Vec::new();
        for name in self.names_ending(".json") {
            // 並べる前に 1 つでも時刻を読めなければ、Python は一覧を空にする（`except OSError: return []`）。
            let Some(at) = mtime(&self.dir.join(&name)) else {
                return Ok(Vec::new());
            };
            dated.push((at, name));
        }
        dated.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut entries = Vec::new();
        for (_, name) in dated {
            if let Some(entry) = self.entry(&name, now)? {
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    /// 1 件（読めない・JSON でない・期限を小数にできないものは `None`）。
    fn entry(&self, name: &str, now: f64) -> Result<Option<Value>, Crash> {
        let Ok(bytes) = std::fs::read(self.dir.join(name)) else {
            return Ok(None);
        };
        let Ok(text) = String::from_utf8(bytes) else {
            return Ok(None);
        };
        let Ok(meta) = serde_json::from_str::<Value>(&text) else {
            return Ok(None);
        };
        let fields = auth::py_dict(&meta)?;
        let token = stem(name);
        let truthy = |key: &str| fields.get(key).filter(|v| python::truthy(v));
        let title = truthy("title")
            .or_else(|| truthy("url"))
            .cloned()
            .unwrap_or_else(|| Value::String(token.to_string()));
        let guild_id = truthy("guild_id").map(python::str_of).unwrap_or_default();
        let size_mb = match std::fs::metadata(self.dir.join(format!("{token}.mp3"))) {
            Ok(meta) => Value::from(pyfloat::round(meta.len() as f64 / 1024.0 / 1024.0, 2)),
            Err(_) => Value::from(0),
        };
        let expires_at = fields.get("expires_at").cloned().unwrap_or(Value::Null);
        let Some(expiry) = expiry_of(fields.get("expires_at"))? else {
            return Ok(None);
        };
        let mut entry = Map::new();
        entry.insert("token".to_string(), Value::String(token.to_string()));
        entry.insert("title".to_string(), title);
        entry.insert("guild_id".to_string(), Value::String(guild_id));
        entry.insert("size_mb".to_string(), size_mb);
        entry.insert("expires_at".to_string(), expires_at);
        entry.insert("expired".to_string(), Value::Bool(now > expiry));
        Ok(Some(Value::Object(entry)))
    }

    /// 1 件を消す（`_delete_entry`。配信できる拡張子の全部と情報の JSON。無いものは黙って飛ばす）。
    ///
    /// 印の形（英数字と `_`・`-`）は呼ぶ側が確かめる（ここには検証が無い。Python も同じ）。
    pub fn delete_entry(&self, token: &str) {
        for suffix in EXTENSIONS.iter().copied().chain([".json"]) {
            let path = self.dir.join(format!("{token}{suffix}"));
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => warn!(
                    "DJAudio のキャッシュのファイルを消せませんでした（残して続けます） {}: {e}",
                    path.display()
                ),
            }
        }
        info!(
            "DJAudio のキャッシュを消しました token={}",
            sycs_core::log::short_secret(&token)
        );
    }

    /// 期限を過ぎた情報の印を集める（`_scan_expired`。拾わない例外は、何も消す前に返す）。
    fn scan_expired(&self, now: f64) -> Result<Vec<String>, Crash> {
        let mut tokens = Vec::new();
        for name in self.names_ending(".json") {
            let path = self.dir.join(&name);
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(e) => {
                    warn!(
                        "DJAudio の情報のファイルを読めませんでした（このファイルは飛ばします） {}: {e}",
                        path.display()
                    );
                    continue;
                }
            };
            let text = match std::str::from_utf8(&bytes) {
                Ok(text) => text,
                Err(e) => return Err(decode_error(&bytes, &e)),
            };
            let meta: Value = match serde_json::from_str(text) {
                Ok(meta) => meta,
                Err(e) => {
                    warn!(
                        "DJAudio の情報のファイルを読めませんでした（このファイルは飛ばします） {}: {e}",
                        path.display()
                    );
                    continue;
                }
            };
            let fields = auth::py_dict(&meta)?;
            if !is_past(now, fields.get("expires_at"))? {
                continue;
            }
            match fields.get("token") {
                Some(token) => tokens.push(python::str_of(token)),
                None => warn!(
                    "DJAudio の情報のファイルに token がありません（このファイルは飛ばします） {}",
                    path.display()
                ),
            }
        }
        Ok(tokens)
    }

    /// 期限を過ぎた登録を全部消す（`_cleanup_expired`。管理画面は Bot を渡さないので、Discord のメッセージは消さない）。
    pub fn cleanup_expired(&self, now: f64) -> Result<(), Crash> {
        let tokens = self.scan_expired(now)?;
        if !tokens.is_empty() {
            for token in &tokens {
                self.delete_entry(token);
            }
            info!(
                "DJAudio の期限切れのキャッシュを {} 件消しました",
                tokens.len()
            );
        }
        self.cleanup_orphaned_tmp(now);
        Ok(())
    }

    /// 書きかけのまま残った `*.json.tmp`（5 分より古いもの）を消す（`_cleanup_orphaned_tmp_files`）。
    fn cleanup_orphaned_tmp(&self, now: f64) {
        let mut removed = 0;
        for name in self.names_ending(".json.tmp") {
            let path = self.dir.join(&name);
            let Some(at) = mtime(&path) else {
                continue;
            };
            if now - at <= TMP_ORPHAN_MAX_AGE_SECONDS {
                continue;
            }
            match std::fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => removed += 1,
                Err(e) => warn!(
                    "DJAudio の書きかけの一時ファイルを消せませんでした（次の掃除でまた試します） {}: {e}",
                    path.display()
                ),
            }
        }
        if removed > 0 {
            info!("DJAudio の書きかけのまま残った一時ファイルを {removed} 件消しました");
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// DB の札は、古い置き場と同じ形の 1 件になること（題が空なら印、大きさは MiB の小数 2 桁）。
    #[test]
    fn store_entries_look_like_file_entries() {
        let entry = Entry {
            token: "t".repeat(32),
            guild_id: "999".into(),
            title: String::new(),
            source_url: "https://youtu.be/x".into(),
            filename: "a.mp3".into(),
            extension: ".mp3".into(),
            kind: "djaudio".into(),
            size_bytes: 3_145_728 + 5_243,
            chunk_size: 1_048_576,
            created_at: 1.0,
            expires_at: 100.5,
            discord_channel_id: None,
            discord_message_id: None,
        };
        let value = store_entry(&entry, 100.5);
        assert_eq!(
            value,
            json!({
                "token": "t".repeat(32),
                "title": "t".repeat(32),
                "guild_id": "999",
                "size_mb": 3.01,
                "expires_at": 100.5,
                "expired": false,
            })
        );
        let keys: Vec<&String> = value.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "token",
                "title",
                "guild_id",
                "size_mb",
                "expires_at",
                "expired"
            ]
        );
        assert_eq!(store_entry(&entry, 100.6)["expired"], true);
    }

    /// pathlib の stem と同じく、先頭の `.` だけの名前と末尾が `.` の名前はそのまま、ほかは最後の `.` の前。
    #[test]
    fn stems_follow_pathlib() {
        assert_eq!(stem("abc.json"), "abc");
        assert_eq!(stem("a.b.json"), "a.b");
        assert_eq!(stem(".json"), ".json");
        assert_eq!(stem("abc."), "abc.");
        assert_eq!(stem("abc"), "abc");
    }

    /// 期限の読み方が `float(x or 0)` と同じこと（偽は 0、真偽は 1、読めない文字は飛ばす、並びは TypeError）。
    #[test]
    fn expiries_are_read_like_float() {
        assert_eq!(expiry_of(None), Ok(Some(0.0)));
        assert_eq!(expiry_of(Some(&json!(""))), Ok(Some(0.0)));
        assert_eq!(expiry_of(Some(&json!(true))), Ok(Some(1.0)));
        assert_eq!(expiry_of(Some(&json!(" 12.5 "))), Ok(Some(12.5)));
        assert_eq!(expiry_of(Some(&json!("abc"))), Ok(None));
        let crash = expiry_of(Some(&json!([1]))).unwrap_err();
        assert_eq!(
            crash.message,
            "float() argument must be a string or a real number, not 'list'"
        );
        assert!(is_past(1.0, None).unwrap());
        assert!(!is_past(5.0, Some(&json!(5.0))).unwrap());
        let crash = is_past(1.0, Some(&Value::Null)).unwrap_err();
        assert_eq!(
            crash.message,
            "'>' not supported between instances of 'float' and 'NoneType'"
        );
    }

    /// UTF-8 の誤りの文が Python の `UnicodeDecodeError` と同じ形であること（1 バイトと、続きのバイトの範囲）。
    #[test]
    fn decode_errors_read_like_python() {
        let message = |bytes: &[u8]| {
            let error = std::str::from_utf8(bytes).unwrap_err();
            decode_error(bytes, &error).message
        };
        assert_eq!(
            message(b"\xff{}"),
            "'utf-8' codec can't decode byte 0xff in position 0: invalid start byte"
        );
        assert_eq!(
            message(b"ab\xe3\x41"),
            "'utf-8' codec can't decode byte 0xe3 in position 2: invalid continuation byte"
        );
        assert_eq!(
            message(b"\xe3\x81"),
            "'utf-8' codec can't decode bytes in position 0-1: unexpected end of data"
        );
    }
}
