//! 読み上げ（TTS）の設定の読み方と、読み上げる文の作り方。Python の `services/tts_store.py` と
//! `services/tts_service.py` の `_clean_text`・`_apply_dictionary`・`enqueue_message`・`enqueue_vc_event` の文の部分。
//! あわせて、合成の API（Style-Bert-VITS2。[`TtsApi`]）の呼び方。
//!
//! 音声の接続と再生（B9b）はここに無い。ここは「何を・どの声で・どの速さで読むか」までを決める（Discord には
//! 触らない）。
//!
//! 文の整え方は Python の `re.sub` と同じ結果にする。Rust の正規表現の `\w`・`\d`・`\s` は、Python と含む文字が
//! 少し違うので、正規表現は使わず、Python の判定の表（[`crate::python_chars`]）で文字を見ながら左から読む。
//!
//! 合成の相手は、2026-12-21 に Mac 専用の「OSX TTS API」から Style-Bert-VITS2（litagin02/Style-Bert-VITS2 の
//! `server_fastapi.py`。置き場は CT tts-01）に替えた。声の名前は「モデル名」か「モデル名/スタイル名」
//! （[`sycs_core::tts_voices`]）。前の Mac の声の名前（`Kyoko` など）が設定に残っていても、知らない声として既定の声で
//! 読む（設定は書き換えない）。速さ（設定の `rate`。Mac の 1 分あたりの語数）は、意味を変えずに `/voice` の
//! `length` に直す（[`length_for`]）。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use sycs_core::tts_voices::{self, Model, NEUTRAL, allows, split_voice};

use crate::commands::CommandError;
use crate::commands::server::python::{dict_setting, int_text, strip};
use crate::commands::settings::python_truthy;
use crate::python_chars::{Class, is};
use crate::python_repr::python_str;

/// 声の既定。空は「既定の声」（`TTS_DEFAULT_VOICE`、無ければ `TTS_VOICES` の最初、それも無ければ番号 0 のモデル。
/// 決めるのは合成のとき。[`resolve_voice`]）。
///
/// Python のころは Mac の声 `Kyoko` だった。Style-Bert-VITS2 に移したので、声の名前を決め打ちしない
/// （モデルは tts-01 に入れたものしだい）。
pub const DEFAULT_VOICE: &str = "";
/// 声の既定を画面（/tts status・/voice info）に出すときの文（空の欄は Discord が受け付けない）。
pub const DEFAULT_VOICE_LABEL: &str = "既定の声";
/// 速度の既定（Python の `_DEFAULT_RATE`）。
pub const DEFAULT_RATE: i64 = 200;
/// 整える前の本文を何文字で切るかの既定（Python の `_MAX_TEXT_LEN`）。
pub const DEFAULT_MAX_LENGTH: i64 = 100;
/// 名前を付けた文を何文字で切るかの既定（Python の `speak_max_length` の既定）。
pub const DEFAULT_SPEAK_MAX_LENGTH: i64 = 200;
/// 設定の鍵（サーバーの設定の中のまとまり）。
pub const TTS_KEY: &str = "tts";
/// 長すぎた本文の末尾に付ける文。
pub const OMITTED: &str = "、以下省略";

/// 文字の並びの `at` から `prefix` が始まるか。
fn starts_with(chars: &[char], at: usize, prefix: &str) -> bool {
    prefix
        .chars()
        .enumerate()
        .all(|(n, p)| chars.get(at + n) == Some(&p))
}

/// `at` から、その種類の文字が 1 つ以上続くところの終わり（続かなければ `None`）。
fn run_of(chars: &[char], at: usize, keep: impl Fn(char) -> bool) -> Option<usize> {
    let end = chars[at..]
        .iter()
        .position(|c| !keep(*c))
        .map_or(chars.len(), |n| at + n);
    (end > at).then_some(end)
}

/// `at` から `\d+>` が続けば、`>` の次の位置。
fn digits_then_close(chars: &[char], at: usize) -> Option<usize> {
    let end = run_of(chars, at, |c| is(Class::Digit, c))?;
    (chars.get(end) == Some(&'>')).then_some(end + 1)
}

/// Python の `re.sub(パターン, 置き換え, 文)`。`matcher` は、その位置で当たれば（終わり, 置き換える文）を返す。
/// 左から、重ならないように置き換える（当たらなければ 1 文字進む）。
fn substitute(text: &str, matcher: impl Fn(&[char], usize) -> Option<(usize, String)>) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        match matcher(&chars, i) {
            Some((end, replacement)) => {
                out.push_str(&replacement);
                i = end;
            }
            None => {
                out.push(chars[i]);
                i += 1;
            }
        }
    }
    out
}

/// `https?://\S+` → `URL`。
fn url_at(chars: &[char], at: usize) -> Option<(usize, String)> {
    let scheme = if starts_with(chars, at, "https://") {
        8
    } else if starts_with(chars, at, "http://") {
        7
    } else {
        return None;
    };
    let end = run_of(chars, at + scheme, |c| !is(Class::Space, c))?;
    Some((end, "URL".into()))
}

/// `<@!?\d+>` → `メンション`。
fn mention_at(chars: &[char], at: usize) -> Option<(usize, String)> {
    if !starts_with(chars, at, "<@") {
        return None;
    }
    let after = at + 2;
    let end = match chars.get(after) {
        Some('!') => {
            digits_then_close(chars, after + 1).or_else(|| digits_then_close(chars, after))
        }
        _ => digits_then_close(chars, after),
    }?;
    Some((end, "メンション".into()))
}

/// `<#\d+>` → `チャンネル`、`<@&\d+>` → `ロール`。
fn tagged_at(
    prefix: &'static str,
    name: &'static str,
) -> impl Fn(&[char], usize) -> Option<(usize, String)> {
    move |chars, at| {
        if !starts_with(chars, at, prefix) {
            return None;
        }
        let end = digits_then_close(chars, at + prefix.chars().count())?;
        Some((end, name.into()))
    }
}

/// `<a?:(\w+):\d+>` → 名前の部分。
fn emoji_at(chars: &[char], at: usize) -> Option<(usize, String)> {
    if chars.get(at) != Some(&'<') {
        return None;
    }
    // `a?` は、まず `a` を取ってみて、だめなら取らずに試す。
    let starts = [at + 2, at + 1]
        .into_iter()
        .filter(|&colon| colon == at + 1 || chars.get(at + 1) == Some(&'a'));
    for colon in starts {
        if chars.get(colon) != Some(&':') {
            continue;
        }
        let Some(name_end) = run_of(chars, colon + 1, |c| is(Class::Word, c)) else {
            continue;
        };
        if chars.get(name_end) != Some(&':') {
            continue;
        }
        if let Some(end) = digits_then_close(chars, name_end + 1) {
            return Some((end, chars[colon + 1..name_end].iter().collect()));
        }
    }
    None
}

/// 読み上げに向かない要素を置き換え、長すぎれば切る。Python の `_clean_text`。
///
/// URL・メンション・チャンネル・ロールは種類の名前に、カスタム絵文字は名前だけにする。前後の空白を落とし、
/// `max_len` 文字を超えたら、そこで切って「、以下省略」を付ける（数えるのは文字。負の数は Python の `[:n]` と
/// 同じく末尾から数える）。
pub fn clean_text(text: &str, max_len: i64) -> String {
    let text = substitute(text, url_at);
    let text = substitute(&text, mention_at);
    let text = substitute(&text, tagged_at("<#", "チャンネル"));
    let text = substitute(&text, tagged_at("<@&", "ロール"));
    let text = substitute(&text, emoji_at);
    let text = strip(&text);
    if text.chars().count() as i64 > max_len {
        return format!("{}{OMITTED}", python_head(text, max_len));
    }
    text.to_string()
}

/// 辞書の読みを当てる。Python の `_apply_dictionary`。
///
/// 1 回の走査で置き換えて、置き換えた結果にはもう当てない（「鈴木→すずき」「すずき→スズキ」で「鈴木」が
/// 「スズキ」にならない）。同じ位置に複数の語が当たるときは長い方（同じ長さなら辞書の登録順で先の方）。
/// 空の見出し語は使わない。
pub fn apply_dictionary(text: &str, dictionary: &[(String, String)]) -> String {
    let mut words: Vec<(Vec<char>, &str)> = dictionary
        .iter()
        .filter(|(word, _)| !word.is_empty())
        .map(|(word, reading)| (word.chars().collect(), reading.as_str()))
        .collect();
    if words.is_empty() {
        return text.to_string();
    }
    // 長い順（同じ長さは登録順のまま）。
    words.sort_by_key(|(word, _)| std::cmp::Reverse(word.len()));
    substitute(text, |chars, at| {
        words.iter().find_map(|(word, reading)| {
            let fits = chars.len() - at >= word.len() && chars[at..at + word.len()] == word[..];
            fits.then(|| (at + word.len(), (*reading).to_string()))
        })
    })
}

/// サーバーの読み上げの設定（`tts` のまとまり）。Python の `get_tts_settings`。
pub fn settings(guild: Option<&Value>) -> Result<&Map<String, Value>, CommandError> {
    dict_setting(guild, TTS_KEY)
}

/// Python の `int(値)`（設定に入りうる値）。読めなければ `Err`（Python では例外）。
pub(crate) fn python_int(value: &Value, what: &'static str) -> Result<i64, CommandError> {
    let broken = || CommandError::BrokenSetting(what);
    match value {
        Value::Bool(flag) => Ok(i64::from(*flag)),
        Value::Number(number) => number
            .as_i64()
            .or_else(|| {
                number
                    .as_f64()
                    .filter(|f| f.is_finite())
                    .map(|f| f.trunc() as i64)
            })
            .ok_or_else(broken),
        Value::String(text) => int_text(text)
            .and_then(|t| t.parse().ok())
            .ok_or_else(broken),
        _ => Err(broken()),
    }
}

/// 辞書（見出し語と読み。登録順）。Python の `get_tts_dictionary`（辞書でなければ空。鍵も値も `str()`）。
pub fn dictionary(tts: &Map<String, Value>) -> Vec<(String, String)> {
    match tts.get("dictionary") {
        Some(Value::Object(entries)) => entries
            .iter()
            .map(|(word, reading)| (word.clone(), python_str(reading)))
            .collect(),
        _ => Vec::new(),
    }
}

/// その人の声・速度の上書き。Python の `get_user_tts_settings`（`user_settings` が辞書でなければ空）。
pub fn user_settings(
    tts: &Map<String, Value>,
    user_id: u64,
) -> Result<Option<&Map<String, Value>>, CommandError> {
    let Some(Value::Object(users)) = tts.get("user_settings") else {
        return Ok(None);
    };
    match users.get(&user_id.to_string()) {
        None => Ok(None),
        Some(Value::Object(entry)) => Ok(Some(entry)),
        // `dict(...)` にできる空の並び・空の文字は、空の上書き。
        Some(Value::Array(items)) if items.is_empty() => Ok(None),
        Some(Value::String(text)) if text.is_empty() => Ok(None),
        Some(_) => Err(CommandError::BrokenSetting("user_settings")),
    }
}

/// 読み上げるテキストチャンネル。Python の `get_effective_vc_watch` の 2 つ目（`[int(cid) for cid in …]`）。
///
/// Python は並びでなくても回す（文字列なら 1 文字ずつ、辞書なら鍵）。読めない要素があれば `Err`（例外）。
pub fn watch_channel_ids(tts: &Map<String, Value>) -> Result<Vec<i64>, CommandError> {
    let what = "watch_channel_ids";
    match tts.get(what) {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => items.iter().map(|v| python_int(v, what)).collect(),
        Some(Value::String(text)) => text
            .chars()
            .map(|c| python_int(&Value::String(c.to_string()), what))
            .collect(),
        Some(Value::Object(map)) => map
            .keys()
            .map(|k| python_int(&Value::String(k.clone()), what))
            .collect(),
        Some(_) => Err(CommandError::BrokenSetting(what)),
    }
}

/// 読み上げる VC と、読み上げるテキストチャンネル。Python の `get_effective_vc_watch`。
///
/// 一時参加（/tts join）中なら、その VC だけ（テキストチャンネルの並びは読まない）。そうでなければ設定の VC と並び
/// （読めなければ `Err`）。
pub fn effective_vc_watch(
    tts: &Map<String, Value>,
    temp_override: Option<u64>,
) -> Result<(Option<i64>, Vec<i64>), CommandError> {
    if let Some(vc) = temp_override {
        return Ok((i64::try_from(vc).ok(), Vec::new()));
    }
    let vc = vc_channel_id(tts)?;
    Ok((vc, watch_channel_ids(tts)?))
}

/// 設定の VC。Python の `get_effective_vc_watch` の 1 つ目（一時参加の上書きの無いとき）。
pub fn vc_channel_id(tts: &Map<String, Value>) -> Result<Option<i64>, CommandError> {
    match tts.get("vc_channel_id") {
        Some(value) if python_truthy(Some(value)) => Ok(Some(python_int(value, "vc_channel_id")?)),
        _ => Ok(None),
    }
}

/// 読み上げる VC が決まっているか（Python の `if not vc_channel_id: return`。0 は「未設定」）。
///
/// [`vc_channel_id`] は、設定が文字の `"0"` のとき（Python では空でない文字なので真）や、0 に切り捨てられる小数の
/// ときに `Some(0)` を返す。Python はそのあと `if not vc_channel_id` で読まない。Rust が 0 のまま進むと、serenity の
/// チャンネルの ID は 0 を受け付けないので、VC を引くところでパニックし、そのメッセージの残りの処理ごと落ちる。
fn configured_vc(vc: Option<i64>) -> Option<i64> {
    vc.filter(|vc| *vc != 0)
}

/// 値があって真ならそれ（Python の `a or b`）。
fn first_truthy<'a>(values: &[Option<&'a Value>]) -> Option<&'a Value> {
    values
        .iter()
        .flatten()
        .copied()
        .find(|value| python_truthy(Some(value)))
}

/// 何を・どの声で・どの速さで読むか。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Utterance {
    /// 読む文。
    pub text: String,
    /// 声の名前（「モデル名」か「モデル名/スタイル名」。空は既定の声）。
    pub voice: String,
    /// 速度（Mac の 1 分あたりの語数。合成のときに [`length_for`] で直す）。
    pub rate: i64,
    /// 読み上げる VC。
    pub vc_channel_id: i64,
}

/// メッセージを読み上げるときの文。Python の `enqueue_message` の、合成を頼む前まで。
///
/// 読み上げが無効・VC が未設定・整えた本文が空なら `Ok(None)`（読まない）。設定が読めない形なら `Err`
/// （Python では例外で、そのメッセージは読まれない）。
pub fn message_utterance(
    guild: Option<&Value>,
    temp_override: Option<u64>,
    user_id: u64,
    display_name: &str,
    text: &str,
) -> Result<Option<Utterance>, CommandError> {
    let tts = settings(guild)?;
    if !python_truthy(tts.get("enabled")) {
        return Ok(None);
    }
    // Python は VC と一緒に読み上げるチャンネルの並びも読む（読めなければ、ここで例外）。
    let (vc, _) = effective_vc_watch(tts, temp_override)?;
    let Some(vc) = configured_vc(vc) else {
        return Ok(None);
    };
    let max_len = match tts.get("max_length") {
        Some(value) => python_int(value, "max_length")?,
        None => DEFAULT_MAX_LENGTH,
    };
    let cleaned = clean_text(text, max_len);
    if cleaned.is_empty() {
        return Ok(None);
    }
    let dictionary = dictionary(tts);
    let cleaned = apply_dictionary(&cleaned, &dictionary);
    let user = user_settings(tts, user_id)?;
    let voice = first_truthy(&[user.and_then(|u| u.get("voice")), tts.get("default_voice")])
        .map_or_else(|| DEFAULT_VOICE.to_string(), python_str);
    let rate = match first_truthy(&[user.and_then(|u| u.get("rate")), tts.get("default_rate")]) {
        Some(value) => python_int(value, "rate")?,
        None => DEFAULT_RATE,
    };
    let speak_max = match tts.get("speak_max_length") {
        Some(value) => python_int(value, "speak_max_length")?,
        None => DEFAULT_SPEAK_MAX_LENGTH,
    };
    let read_name = tts.get("read_name").is_none_or(|v| python_truthy(Some(v)));
    // 名前にも辞書を当てる（名前の読みを登録する人が多い）。
    let speak = if read_name {
        format!("{}。{cleaned}", apply_dictionary(display_name, &dictionary))
    } else {
        cleaned
    };
    let speak = if speak.chars().count() as i64 > speak_max {
        python_head(&speak, speak_max)
    } else {
        speak
    };
    Ok(Some(Utterance {
        text: speak,
        voice,
        rate,
        vc_channel_id: vc,
    }))
}

/// Python の `text[:n]`（負の数は、末尾から数えて落とす）。
fn python_head(text: &str, n: i64) -> String {
    let count = text.chars().count() as i64;
    let keep = if n < 0 {
        (count + n).max(0)
    } else {
        n.min(count)
    };
    text.chars()
        .take(usize::try_from(keep).unwrap_or(0))
        .collect()
}

/// VC の入退室を読み上げるときの文。Python の `enqueue_vc_event` の、合成を頼む前まで。
///
/// `display_name` が空なら `name`（Python の `str(member)`）を使う。読み上げが無効・入退室の読み上げが無効・
/// VC が未設定なら `Ok(None)`。
pub fn vc_event_utterance(
    guild: Option<&Value>,
    temp_override: Option<u64>,
    display_name: &str,
    name: &str,
    joined: bool,
) -> Result<Option<Utterance>, CommandError> {
    let tts = settings(guild)?;
    if !python_truthy(tts.get("enabled")) || !python_truthy(tts.get("vc_notify")) {
        return Ok(None);
    }
    let (vc, _) = effective_vc_watch(tts, temp_override)?;
    let Some(vc) = configured_vc(vc) else {
        return Ok(None);
    };
    let who = if display_name.is_empty() {
        name
    } else {
        display_name
    };
    let text = if joined {
        format!("{who}が参加しました")
    } else {
        format!("{who}が退出しました")
    };
    let text = apply_dictionary(&text, &dictionary(tts));
    let voice = first_truthy(&[tts.get("default_voice")])
        .map_or_else(|| DEFAULT_VOICE.to_string(), python_str);
    let rate = match first_truthy(&[tts.get("default_rate")]) {
        Some(value) => python_int(value, "default_rate")?,
        None => DEFAULT_RATE,
    };
    Ok(Some(Utterance {
        text,
        voice,
        rate,
        vc_channel_id: vc,
    }))
}

/// 合成の API の場所の既定（`TTS_BASE_URL`）。本番の値（tts-01）は ConfigMap で入れる。
pub const DEFAULT_BASE_URL: &str = tts_voices::DEFAULT_BASE_URL;
/// 1 回に送る文字数の上限の既定（`TTS_MAX_CHARS`）。tts-01 の config.yml の `server.limit`（100）と同じ。
///
/// 200 文字を超えると tts-01 の GPU のメモリが足りず 500 になる（150 文字は通るが余裕が無い。2026-12-21 に
/// メンテナンスが実測）。だから上限は上げず、長い文は分けて送る（[`split_text`]）。
pub const DEFAULT_MAX_CHARS: usize = 100;
/// `TTS_MAX_CHARS` の上限（文は URL の問い合わせに載せて送るので、長くしすぎない）。
pub const MAX_CHARS_LIMIT: i64 = 1000;
/// 合成を待つ時間（Python の `_synthesize` の 30 秒）。モデルを初めて使うときの読み込み（1.4〜3 秒）も入る。
pub const SYNTH_TIMEOUT: Duration = Duration::from_secs(30);
/// モデルの一覧を覚えておく時間（`/models/refresh` で増えたモデルも、これだけ経てば補完に出る）。
pub const MODELS_TTL: Duration = Duration::from_secs(300);
/// モデルの一覧を取れなかったとき、次に取りに行くまでの時間（tts-01 が落ちている間、発言のたびに取りに行かない）。
pub const MODELS_RETRY: Duration = Duration::from_secs(30);
/// 速さの基準（設定の `rate` がこの値のとき `length` が 1.0）。
pub const BASE_RATE: i64 = DEFAULT_RATE;
/// `length` の下限（設定の `rate` の上限 400 のとき）。
pub const MIN_LENGTH: f64 = 0.5;
/// `length` の上限（設定の `rate` の下限 100 のとき）。
pub const MAX_LENGTH: f64 = 2.0;
/// 読む言葉（`/voice` の `language`）。
pub const LANGUAGE: &str = "JP";

/// 合成の API の使い方（環境変数から決める。[`crate::config::BotConfig`]）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TtsOptions {
    /// 既定の声（`TTS_DEFAULT_VOICE`。「モデル名」か「モデル名/スタイル」）。無ければ `TTS_VOICES` の最初、それも
    /// 無ければ番号 0 のモデル（[`resolve_voice`]）。
    pub default_voice: Option<String>,
    /// 使わせる声（`TTS_VOICES`。空なら絞らない）。外の声は既定の声で読み、補完にも出さない。
    pub voices: Vec<String>,
    /// 1 回に送る文字数の上限（`TTS_MAX_CHARS`。tts-01 の `server.limit` に合わせる）。長い文は分けて送る。
    pub max_chars: usize,
}

impl Default for TtsOptions {
    fn default() -> Self {
        Self {
            default_voice: None,
            voices: Vec::new(),
            max_chars: DEFAULT_MAX_CHARS,
        }
    }
}

impl TtsOptions {
    /// 環境変数から読む（`TTS_DEFAULT_VOICE`・`TTS_VOICES`・`TTS_MAX_CHARS`。既定 100・下限 1・上限 1000）。
    pub fn from_env(env: &sycs_core::env::Env) -> Self {
        let max_chars = env.int(
            "TTS_MAX_CHARS",
            DEFAULT_MAX_CHARS as i64,
            Some(1),
            Some(MAX_CHARS_LIMIT),
        );
        Self {
            default_voice: env
                .raw("TTS_DEFAULT_VOICE")
                .filter(|voice| split_voice(voice).is_some()),
            voices: tts_voices::parse_voice_list(env.raw("TTS_VOICES").as_deref()),
            max_chars: usize::try_from(max_chars).unwrap_or(DEFAULT_MAX_CHARS),
        }
    }
}

/// `/voice` に渡すモデルの指し方。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelRef {
    /// `model_name`（model_assets の下のディレクトリの名前）。
    Name(String),
    /// `model_id`（モデルの一覧が取れていないときの既定。番号 0）。
    Id(u64),
}

/// 合成に渡す声（モデルとスタイル）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceChoice {
    /// モデル。
    pub model: ModelRef,
    /// スタイル（`/voice` の `style`）。
    pub style: String,
}

/// ログに出す形（「モデル名/スタイル」。番号なら `#0/スタイル`）。
impl std::fmt::Display for VoiceChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.model {
            ModelRef::Name(name) => write!(f, "{name}/{}", self.style),
            ModelRef::Id(id) => write!(f, "#{id}/{}", self.style),
        }
    }
}

/// 声の名前を、モデルの一覧と `TTS_VOICES`（`allowed`）に当てる。当たらなければ `None`。
///
/// モデルはあってスタイルが無い（消えた）ときは、そのモデルの既定のスタイルで読む（同じ声のほうが近い）。一覧が
/// 空（tts-01 から取れていない）なら、名前をそのまま送る（合わなければ 422 で、その発言を読まない）。
fn pick(voice: &str, models: &[Model], allowed: &[String]) -> Option<VoiceChoice> {
    let (name, style) = split_voice(voice)?;
    if models.is_empty() {
        let style = style.unwrap_or(NEUTRAL);
        let listed = allowed.is_empty()
            || allowed
                .iter()
                .filter_map(|item| split_voice(item))
                .any(|(m, s)| m == name && s.unwrap_or(NEUTRAL) == style);
        return listed.then(|| VoiceChoice {
            model: ModelRef::Name(name.to_string()),
            style: style.to_string(),
        });
    }
    let model = models.iter().find(|model| model.name == name)?;
    let style = style
        .filter(|style| model.has_style(style))
        .or_else(|| model.default_style())?;
    allows(allowed, model, style).then(|| VoiceChoice {
        model: ModelRef::Name(model.name.clone()),
        style: style.to_string(),
    })
}

/// 設定の声の名前から、合成に渡す声を決める。
///
/// 1. 一覧にあり、`TTS_VOICES` が使わせる声なら、その声（スタイルを省けば Neutral。無ければ番号がいちばん小さい
///    スタイル）
/// 2. 空・知らない名前（前の Mac の声 `Kyoko` など）・`TTS_VOICES` の外は、既定の声: `TTS_DEFAULT_VOICE` →
///    `TTS_VOICES` の最初 → 番号がいちばん小さいモデル（ふつうは 0）の既定のスタイル。一覧が取れていなければ
///    `model_id=0` の `Neutral`
///
/// エラーにはしない（読み上げを止めない）。
pub fn resolve_voice(voice: &str, models: &[Model], options: &TtsOptions) -> VoiceChoice {
    if let Some(found) = pick(voice, models, &options.voices) {
        return found;
    }
    if !voice.trim().is_empty() {
        tracing::debug!("知らない声（{voice}）なので、既定の声で読みます");
    }
    // 既定の声は TTS_VOICES の外でも使う（`allowed` を空にして当てる）。
    let fallback = options
        .default_voice
        .iter()
        .chain(options.voices.first())
        .find_map(|voice| pick(voice, models, &[]));
    if let Some(found) = fallback {
        return found;
    }
    match models.first() {
        Some(model) => VoiceChoice {
            model: ModelRef::Name(model.name.clone()),
            style: model.default_style().unwrap_or(NEUTRAL).to_string(),
        },
        None => VoiceChoice {
            model: ModelRef::Id(0),
            style: NEUTRAL.to_string(),
        },
    }
}

/// 設定の速さ（Mac の 1 分あたりの語数。既定 200）を、`/voice` の `length`（大きいほど遅い。基準 1.0）に直す。
///
/// `length = 200 / rate`（200 → 1.0、100 → 2.0、400 → 0.5）。0.5〜2.0 に収める。0 以下（壊れた設定）は 1.0。
pub fn length_for(rate: i64) -> f64 {
    if rate <= 0 {
        return 1.0;
    }
    (BASE_RATE as f64 / rate as f64).clamp(MIN_LENGTH, MAX_LENGTH)
}

/// 文の切れ目（ここで切ると自然）。
fn strong_break(c: char) -> bool {
    matches!(c, '。' | '！' | '？' | '!' | '?' | '\n')
}

/// 弱い切れ目（文の切れ目が無いときだけ使う）。
fn weak_break(c: char) -> bool {
    matches!(c, '、' | '，' | ',') || c.is_whitespace()
}

/// 長い文を、`max_chars` 文字以下のかたまりに分ける（前から順に。数えるのは文字）。
///
/// 切る位置は、上限までの中でいちばん後ろの文の切れ目（。！？!? と改行）の後ろ。無ければ、いちばん後ろの `、`・`，`・
/// `,`・空白の後ろ。それも無ければ上限の文字数で切る。かたまりの前後の空白は落とし、空のかたまりは送らない。
/// Style-Bert-VITS2 の `auto_split` は改行でしか切らないので頼らない。
pub fn split_text(text: &str, max_chars: usize) -> Vec<String> {
    let max = max_chars.max(1);
    let chars: Vec<char> = text.chars().collect();
    let mut pieces = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let end = if chars.len() - start <= max {
            chars.len()
        } else {
            let window = &chars[start..start + max];
            let cut = window
                .iter()
                .rposition(|c| strong_break(*c))
                .or_else(|| window.iter().rposition(|c| weak_break(*c)))
                .map_or(max, |at| at + 1);
            start + cut
        };
        let piece: String = chars[start..end].iter().collect();
        let piece = piece.trim();
        if !piece.is_empty() {
            pieces.push(piece.to_string());
        }
        start = end;
    }
    pieces
}

/// 合成した 1 かたまり。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Synthesized {
    /// wav のバイト列（`/voice` の答えそのもの）。
    pub audio: Vec<u8>,
    /// 合成にかかったミリ秒（ログに出す）。
    pub ms: u64,
}

/// 覚えているモデルの一覧。
struct Catalog {
    /// 取りに行った時刻。
    at: Instant,
    /// 取れたか（取れなければ前の一覧を持ち越し、[`MODELS_RETRY`] で取り直す）。
    ok: bool,
    /// モデルの一覧（番号の順）。
    models: Arc<Vec<Model>>,
}

/// 合成の API（Style-Bert-VITS2。モデルの一覧・合成）。プロセスに 1 つだけ作って使い回す。
///
/// Style-Bert-VITS2 は鍵を見ない（tts-01 は DC の VLAN の中に置き、認証なしで受ける）ので、鍵は送らない（読む
/// 環境変数も無い）。
pub struct TtsApi {
    base_url: String,
    http: reqwest::Client,
    options: TtsOptions,
    catalog: Mutex<Option<Catalog>>,
}

impl TtsApi {
    /// 場所を受け取って作る（使い方は既定。末尾の `/` は落とす）。
    pub fn new(base_url: &str) -> Self {
        Self::with_options(base_url, TtsOptions::default())
    }

    /// 場所と使い方（既定の声・使わせる声・1 回の文字数）を受け取って作る。末尾の `/` は落とす。
    pub fn with_options(base_url: &str, options: TtsOptions) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            http: reqwest::Client::new(),
            options,
            catalog: Mutex::new(None),
        }
    }

    /// 使い方。
    pub fn options(&self) -> &TtsOptions {
        &self.options
    }

    /// モデルの一覧（`GET /models/info`）。覚えているものが [`MODELS_TTL`] より新しければ、それを返す（合成のたびに
    /// 取りに行かない）。取れなければ前の一覧（無ければ空）を返し、[`MODELS_RETRY`] のあとで取り直す。
    pub async fn models(&self) -> Arc<Vec<Model>> {
        let fresh = {
            let catalog = self.catalog.lock().unwrap_or_else(|p| p.into_inner());
            catalog
                .as_ref()
                .filter(|c| {
                    let keep = if c.ok { MODELS_TTL } else { MODELS_RETRY };
                    c.at.elapsed() < keep
                })
                .map(|c| Arc::clone(&c.models))
        };
        if let Some(models) = fresh {
            return models;
        }
        let fetched =
            tts_voices::fetch_models(&self.http, &self.base_url, Some(tts_voices::MODELS_TIMEOUT))
                .await;
        let mut catalog = self.catalog.lock().unwrap_or_else(|p| p.into_inner());
        let (ok, models) = match fetched {
            Ok(models) => (true, Arc::new(models)),
            Err(e) => {
                tracing::warn!(
                    "読み上げのモデルの一覧を取れませんでした（前の一覧で続けます）: {e}"
                );
                let previous = catalog.as_ref().map(|c| Arc::clone(&c.models));
                (false, previous.unwrap_or_default())
            }
        };
        *catalog = Some(Catalog {
            at: Instant::now(),
            ok,
            models: Arc::clone(&models),
        });
        models
    }

    /// 使える声の名前（/tts の補完）。モデルの一覧から作り、`TTS_VOICES` の外は出さない。取れなければ空。
    pub async fn fetch_voices(&self) -> Vec<String> {
        tts_voices::voice_names(&self.models().await, &self.options.voices)
    }

    /// 文を合成する。長い文は [`split_text`] で分け、前から順に 1 かたまりずつ合成して、できたものから `each` に渡す。
    /// 渡した数を返す。
    ///
    /// どれかの合成に失敗したら、そこで止める（残りは送らない。文の途中から読むより、そこで黙るほうがよい）。声は
    /// [`resolve_voice`]、速さは [`length_for`] で決める。
    pub async fn synthesize_each(
        &self,
        text: &str,
        voice: &str,
        rate: i64,
        mut each: impl FnMut(Synthesized),
    ) -> usize {
        let pieces = split_text(text, self.options.max_chars);
        if pieces.is_empty() {
            return 0;
        }
        let models = self.models().await;
        let choice = resolve_voice(voice, &models, &self.options);
        let length = length_for(rate);
        for (done, piece) in pieces.iter().enumerate() {
            let Some(synthesized) = self.synthesize_one(piece, &choice, length).await else {
                if done + 1 < pieces.len() {
                    tracing::warn!(
                        "長い発言の {}/{} 個目を合成できなかったので、残りも読み上げません",
                        done + 1,
                        pieces.len()
                    );
                }
                return done;
            };
            each(synthesized);
        }
        pieces.len()
    }

    /// 文を合成して、できたかたまりを順に返す（[`TtsApi::synthesize_each`] を並びに集めたもの）。
    pub async fn synthesize(&self, text: &str, voice: &str, rate: i64) -> Vec<Synthesized> {
        let mut done = Vec::new();
        self.synthesize_each(text, voice, rate, |piece| done.push(piece))
            .await;
        done
    }

    /// 1 かたまりを合成する。Python の `_synthesize` にあたる。
    ///
    /// `POST {TTS_BASE_URL}/voice`。値は全部問い合わせ（クエリ）に付ける（Style-Bert-VITS2 は POST でも本文を読まない。
    /// GET はサーバーのログに警告が出るので POST）。答えは wav のバイト列そのもの。200 以外（名前・スタイルが違う・
    /// 文が長すぎるは 422）・音声でない・つながらないときは `None`（理由はログに残す。本文の頭も）。
    async fn synthesize_one(
        &self,
        text: &str,
        choice: &VoiceChoice,
        length: f64,
    ) -> Option<Synthesized> {
        let started = Instant::now();
        let ms = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut query: Vec<(&str, String)> = vec![("text", text.to_string())];
        match &choice.model {
            ModelRef::Name(name) => query.push(("model_name", name.clone())),
            ModelRef::Id(id) => query.push(("model_id", id.to_string())),
        }
        query.push(("style", choice.style.clone()));
        query.push(("length", format!("{length:.2}")));
        query.push(("language", LANGUAGE.to_string()));
        let sent = self
            .http
            .post(format!("{}/voice", self.base_url))
            .query(&query)
            .timeout(SYNTH_TIMEOUT)
            .send()
            .await;
        // URL には読む文が入るので、誤りの文から外す（without_url）。
        let response = match sent {
            Ok(response) => response,
            Err(e) => {
                tracing::warn!(
                    "読み上げを合成できませんでした（この発言は読み上げません）（{}ms）: {}",
                    ms(),
                    e.without_url()
                );
                return None;
            }
        };
        let status = response.status();
        let is_audio = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().to_ascii_lowercase().starts_with("audio/"));
        let bytes = match response.bytes().await {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!(
                    "読み上げを合成できませんでした（この発言は読み上げません）（{}ms）: {}",
                    ms(),
                    e.without_url()
                );
                return None;
            }
        };
        if status != reqwest::StatusCode::OK {
            // 422 の本文は FastAPI の detail（どの値が違うか）。1 件を諦めるだけ。
            let head: String = String::from_utf8_lossy(&bytes).chars().take(200).collect();
            tracing::warn!(
                "読み上げの API に断られました（この発言は読み上げません） {}（{}ms / voice={choice}）: {head}",
                status.as_u16(),
                ms()
            );
            return None;
        }
        if !is_audio || bytes.is_empty() {
            tracing::warn!(
                "読み上げを合成できませんでした（この発言は読み上げません）（{}ms）: 音声でない応答",
                ms()
            );
            return None;
        }
        tracing::debug!(
            "合成 {}ms（{}文字 / voice={choice} / length={length:.2}）",
            ms(),
            text.chars().count()
        );
        Some(Synthesized {
            audio: bytes.to_vec(),
            ms: ms(),
        })
    }
}

/// 声の補完の候補。Python の `_voice_autocomplete`（入っている文字を含むもの。大文字小文字は見ない。25 件まで）。
pub fn voice_choices(voices: &[String], current: &str) -> Vec<String> {
    let needle = current.to_lowercase();
    voices
        .iter()
        .filter(|v| v.to_lowercase().contains(&needle))
        .take(25)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// 読み上げる VC の設定が 0 になるもの（文字の "0"・0 に切り捨てられる小数）は「未設定」で、読まないこと。
    ///
    /// Python は `if not vc_channel_id: return`。0 のまま進めると、serenity のチャンネルの ID が 0 を受け付けず、
    /// メッセージを受けるたびに、その処理ごと落ちる。ふつうの VC なら読む。
    #[test]
    fn a_vc_of_zero_is_not_read() {
        for vc in [
            json!("0"),
            json!(" 0 "),
            json!(0.5),
            json!(0),
            json!(null),
            json!(""),
        ] {
            let guild = json!({"tts": {"enabled": true, "vc_notify": true, "vc_channel_id": vc}});
            assert!(
                matches!(
                    message_utterance(Some(&guild), None, 1, "名前", "こんにちは"),
                    Ok(None)
                ),
                "{vc}"
            );
            assert!(
                matches!(
                    vc_event_utterance(Some(&guild), None, "名前", "name", true),
                    Ok(None)
                ),
                "{vc}"
            );
        }
        let guild = json!({"tts": {"enabled": true, "vc_notify": true, "vc_channel_id": "50"}});
        let spoken = message_utterance(Some(&guild), None, 1, "名前", "こんにちは");
        assert!(matches!(&spoken, Ok(Some(utterance)) if utterance.vc_channel_id == 50));
        let joined = vc_event_utterance(Some(&guild), None, "名前", "name", true);
        assert!(matches!(&joined, Ok(Some(utterance)) if utterance.vc_channel_id == 50));
        // 一時参加（/tts join）の VC は、設定が 0 でも読む（Python も、上書きがあればそれを使う）。
        let guild = json!({"tts": {"enabled": true, "vc_channel_id": "0"}});
        let temporary = message_utterance(Some(&guild), Some(60), 1, "名前", "こんにちは");
        assert!(matches!(&temporary, Ok(Some(utterance)) if utterance.vc_channel_id == 60));
    }

    /// 長い文の分け方: 上限までの中のいちばん後ろの文の切れ目 → 読点・空白 → 上限の文字数。空のかたまりは落とす。
    #[test]
    fn long_text_is_split_at_sentence_breaks() {
        let a = |n: usize| "あ".repeat(n);
        let i = |n: usize| "い".repeat(n);
        let u = |n: usize| "う".repeat(n);
        // 短い文は 1 つのまま。
        assert_eq!(split_text("こんにちは", 100), ["こんにちは"]);
        // 文の切れ目（。）の後ろで切る。
        let text = format!("{}。{}。", a(60), i(60));
        assert_eq!(
            split_text(&text, 100),
            [format!("{}。", a(60)), format!("{}。", i(60))]
        );
        // 文の切れ目があれば、後ろにある読点より先に使う。
        let text = format!("{}。{}、{}", a(10), i(80), u(20));
        assert_eq!(
            split_text(&text, 100),
            [format!("{}。", a(10)), format!("{}、", i(80)), u(20)]
        );
        // 文の切れ目が無ければ読点。
        let text = format!("{}、{}", a(70), i(70));
        assert_eq!(split_text(&text, 100), [format!("{}、", a(70)), i(70)]);
        // どちらも無ければ上限の文字数で切る。
        assert_eq!(split_text(&a(250), 100), [a(100), a(100), a(50)]);
        // 空白でも切り、かたまりの前後の空白は落とす。空白だけのかたまりは送らない。
        assert_eq!(
            split_text("Hello world! How are you?", 10),
            ["Hello", "world!", "How are", "you?"]
        );
        assert_eq!(split_text("ab\n\n\ncd", 3), ["ab", "cd"]);
        assert!(split_text("  \n ", 100).is_empty());
        // どのかたまりも上限を超えない（上限 0 は 1 として扱う）。
        let text = format!("{}！{}?{}\n{}", a(130), i(5), u(99), a(3));
        for max in [0, 1, 7, 100] {
            let pieces = split_text(&text, max);
            assert!(
                pieces.iter().all(|p| p.chars().count() <= max.max(1)),
                "{max}: {pieces:?}"
            );
            assert_eq!(pieces.concat().replace('\n', ""), text.replace('\n', ""));
        }
    }

    /// 速さ: `length = 200 / rate`（200 → 1.0、100 → 2.0、400 → 0.5）を 0.5〜2.0 に収める。壊れた値は 1.0。
    #[test]
    fn rate_becomes_length() {
        for (rate, length) in [
            (200, "1.00"),
            (100, "2.00"),
            (400, "0.50"),
            (150, "1.33"),
            (50, "2.00"),
            (1000, "0.50"),
            (0, "1.00"),
            (-5, "1.00"),
        ] {
            assert_eq!(format!("{:.2}", length_for(rate)), length, "{rate}");
        }
    }

    fn model(id: u64, name: &str, styles: &[&str]) -> Model {
        Model {
            id,
            name: name.to_string(),
            styles: styles.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    fn named(name: &str, style: &str) -> VoiceChoice {
        VoiceChoice {
            model: ModelRef::Name(name.to_string()),
            style: style.to_string(),
        }
    }

    /// 声の決め方: 一覧にある声はそのまま。空・知らない声（前の Mac の Kyoko）・TTS_VOICES の外は既定の声。
    #[test]
    fn voices_are_resolved_against_the_models() {
        let models = vec![
            model(0, "amitaro", &["Neutral", "Happy"]),
            model(1, "jvnv-F1-jp", &["Neutral", "Angry"]),
            model(2, "loud", &["Loud", "Calm"]),
        ];
        let plain = TtsOptions::default();
        let resolve = |voice: &str, options: &TtsOptions| resolve_voice(voice, &models, options);
        assert_eq!(resolve("amitaro/Happy", &plain), named("amitaro", "Happy"));
        assert_eq!(
            resolve("jvnv-F1-jp", &plain),
            named("jvnv-F1-jp", "Neutral")
        );
        // Neutral の無いモデルは、番号のいちばん小さいスタイル。
        assert_eq!(resolve("loud", &plain), named("loud", "Loud"));
        // モデルはあってスタイルが無いときは、そのモデルの既定のスタイル。
        assert_eq!(resolve("amitaro/Gone", &plain), named("amitaro", "Neutral"));
        // 空・知らない声は、番号のいちばん小さいモデルの既定のスタイル。
        assert_eq!(resolve("Kyoko", &plain), named("amitaro", "Neutral"));
        assert_eq!(resolve("", &plain), named("amitaro", "Neutral"));
        // TTS_DEFAULT_VOICE があれば、それ（それも知らなければ次へ）。
        let with_default = TtsOptions {
            default_voice: Some("jvnv-F1-jp/Angry".into()),
            ..TtsOptions::default()
        };
        assert_eq!(
            resolve("Kyoko", &with_default),
            named("jvnv-F1-jp", "Angry")
        );
        assert_eq!(resolve("loud/Calm", &with_default), named("loud", "Calm"));
        let unknown_default = TtsOptions {
            default_voice: Some("nobody".into()),
            ..TtsOptions::default()
        };
        assert_eq!(
            resolve("Kyoko", &unknown_default),
            named("amitaro", "Neutral")
        );
        // TTS_VOICES の外は既定の声（TTS_DEFAULT_VOICE が無ければ TTS_VOICES の最初）。
        let narrowed = TtsOptions {
            voices: vec!["jvnv-F1-jp".into(), "amitaro".into()],
            ..TtsOptions::default()
        };
        assert_eq!(resolve("amitaro", &narrowed), named("amitaro", "Neutral"));
        assert_eq!(
            resolve("amitaro/Happy", &narrowed),
            named("jvnv-F1-jp", "Neutral")
        );
        assert_eq!(resolve("Kyoko", &narrowed), named("jvnv-F1-jp", "Neutral"));
        // Neutral の無い最初のモデルでも、既定のスタイルで読む。
        let only_loud = vec![model(3, "loud", &["Loud", "Calm"])];
        assert_eq!(resolve_voice("", &only_loud, &plain), named("loud", "Loud"));
    }

    /// モデルの一覧が取れていないときは、名前をそのまま送る（既定は model_id=0 の Neutral）。TTS_VOICES の外は送らない。
    #[test]
    fn without_models_the_name_is_sent_as_written() {
        let plain = TtsOptions::default();
        assert_eq!(
            resolve_voice("Kyoko", &[], &plain),
            named("Kyoko", "Neutral")
        );
        assert_eq!(
            resolve_voice("amitaro/Happy", &[], &plain),
            named("amitaro", "Happy")
        );
        assert_eq!(
            resolve_voice("", &[], &plain),
            VoiceChoice {
                model: ModelRef::Id(0),
                style: "Neutral".into()
            }
        );
        let narrowed = TtsOptions {
            voices: vec!["amitaro".into()],
            ..TtsOptions::default()
        };
        assert_eq!(
            resolve_voice("amitaro", &[], &narrowed),
            named("amitaro", "Neutral")
        );
        assert_eq!(
            resolve_voice("Kyoko", &[], &narrowed),
            named("amitaro", "Neutral")
        );
    }

    /// 環境変数の読み方（TTS_DEFAULT_VOICE・TTS_VOICES・TTS_MAX_CHARS。既定 100・下限 1・上限 1000）。
    #[test]
    fn options_are_read_from_the_environment() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            sycs_core::env::Env::from_fn(move |key| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| (*v).to_string())
            })
        };
        assert_eq!(TtsOptions::from_env(&env(&[])), TtsOptions::default());
        assert_eq!(TtsOptions::default().max_chars, 100);
        let set = TtsOptions::from_env(&env(&[
            ("TTS_DEFAULT_VOICE", " koharune-ami/Neutral "),
            ("TTS_VOICES", "amitaro, koharune-ami ,,"),
            ("TTS_MAX_CHARS", "150"),
        ]));
        assert_eq!(
            set,
            TtsOptions {
                default_voice: Some("koharune-ami/Neutral".into()),
                voices: vec!["amitaro".into(), "koharune-ami".into()],
                max_chars: 150,
            }
        );
        assert_eq!(
            TtsOptions::from_env(&env(&[("TTS_MAX_CHARS", "0"), ("TTS_DEFAULT_VOICE", "/x")])),
            TtsOptions {
                max_chars: 1,
                ..TtsOptions::default()
            }
        );
        assert_eq!(
            TtsOptions::from_env(&env(&[("TTS_MAX_CHARS", "99999")])).max_chars,
            1000
        );
    }
}
