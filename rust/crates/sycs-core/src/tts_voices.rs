//! 読み上げの声（Style-Bert-VITS2 のモデルとスタイル）の読み方。Bot（合成・/tts の声の補完）と管理画面（設定パネルの
//! 声の選択肢）が同じ一覧を出すように、ここに 1 つだけ置く。
//!
//! 合成の API は litagin02/Style-Bert-VITS2 の `server_fastapi.py`（2026-12-21 に、Mac 専用の「OSX TTS API」から
//! 移した）。置き場は CT tts-01（GPU。認証なし）。
//!
//! - 声の名前は「モデル名」か「モデル名/スタイル名」。モデル名は model_assets の下のディレクトリの名前（`/voice` の
//!   `model_name`）。スタイルを省いたら、そのモデルの既定のスタイル（`Neutral`。無ければ style2id の番号が
//!   いちばん小さいもの）
//! - モデルの一覧は `GET {TTS_BASE_URL}/models/info`（`{"0": {"model_path": "model_assets/<名前>/…", "style2id": {…}}, …}`）。
//!   モデルの名前は決め打ちしない（`/models/refresh` で増えることがある）
//! - 使わせる声は `TTS_VOICES`（カンマ区切りの「モデル名」か「モデル名/スタイル」）で絞れる。モデルは最初に使うときに
//!   GPU に読み込まれ、全部を読むと VRAM が足りなくなるため。空なら絞らない

use std::collections::HashSet;
use std::time::Duration;

use serde_json::Value;

/// 合成の API の場所の既定（`TTS_BASE_URL`）。本番の値は ConfigMap で入れる（SETUP.ja.md）。
pub const DEFAULT_BASE_URL: &str = "http://localhost:5000";
/// スタイルを省いたときに使うスタイル（Style-Bert-VITS2 の `DEFAULT_STYLE`）。
pub const NEUTRAL: &str = "Neutral";
/// モデルの一覧を取るときの待ち時間。
pub const MODELS_TIMEOUT: Duration = Duration::from_secs(10);

/// モデル 1 つ（`/models/info` の 1 件）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    /// 番号（`/models/info` の鍵。`/voice` の `model_id`）。
    pub id: u64,
    /// 名前（`model_path` の親のディレクトリの名前。`/voice` の `model_name`）。
    pub name: String,
    /// スタイル（style2id の番号の順）。
    pub styles: Vec<String>,
}

impl Model {
    /// スタイルを省いたときのスタイル（`Neutral`。無ければ番号がいちばん小さいもの）。
    pub fn default_style(&self) -> Option<&str> {
        self.styles
            .iter()
            .find(|style| *style == NEUTRAL)
            .or_else(|| self.styles.first())
            .map(String::as_str)
    }

    /// そのスタイルがあるか。
    pub fn has_style(&self, style: &str) -> bool {
        self.styles.iter().any(|s| s == style)
    }
}

/// `model_path`（`model_assets/<名前>/<ファイル>.safetensors`）から、モデルの名前（親のディレクトリの名前）を取る。
/// Windows で動かしたときの `\` の区切りも読む。
fn model_name(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    let name = parts.len().checked_sub(2).and_then(|i| parts.get(i))?;
    Some((*name).to_string())
}

/// `/models/info` の答えから、モデルの一覧（番号の順）を作る。
///
/// 番号の鍵でないもの・`model_path` から名前が取れないもの・スタイルが 1 つも無いもの（`/voice` に渡せない）は
/// 飛ばす。同じ名前が 2 つあれば前のもの（Style-Bert-VITS2 はディレクトリの名前で引くので、重なることは無いはず）。
pub fn parse_models(data: &Value) -> Vec<Model> {
    let Some(entries) = data.as_object() else {
        return Vec::new();
    };
    let mut models: Vec<Model> = entries
        .iter()
        .filter_map(|(key, info)| {
            let id = key.trim().parse::<u64>().ok()?;
            let name = model_name(info.get("model_path")?.as_str()?)?;
            let mut styles: Vec<(i64, &String)> = info
                .get("style2id")?
                .as_object()?
                .iter()
                .filter(|(style, _)| !style.is_empty())
                .filter_map(|(style, number)| Some((number.as_i64()?, style)))
                .collect();
            // 番号の順（同じ番号なら、答えに書かれた順のまま）。
            styles.sort_by_key(|(number, _)| *number);
            let styles: Vec<String> = styles.into_iter().map(|(_, s)| s.clone()).collect();
            (!styles.is_empty()).then_some(Model { id, name, styles })
        })
        .collect();
    models.sort_by_key(|model| model.id);
    let mut seen = HashSet::new();
    models.retain(|model| seen.insert(model.name.clone()));
    models
}

/// 声の名前を、モデル名とスタイル名に分ける（「モデル名」なら スタイルは `None`）。空・モデル名が空なら `None`。
///
/// モデル名はディレクトリの名前なので `/` を含まない。最初の `/` で分ける。
pub fn split_voice(voice: &str) -> Option<(&str, Option<&str>)> {
    let voice = voice.trim();
    let (model, style) = match voice.split_once('/') {
        Some((model, style)) => (model.trim(), Some(style.trim()).filter(|s| !s.is_empty())),
        None => (voice, None),
    };
    (!model.is_empty()).then_some((model, style))
}

/// `TTS_VOICES` の値（カンマ区切り）を、声の名前の並びにする。空の項目・読めない項目は落とす。
pub fn parse_voice_list(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|item| split_voice(item).is_some())
        .map(str::to_string)
        .collect()
}

/// そのモデルのそのスタイルを、`TTS_VOICES`（`allowed`）が使わせるか。空なら全部。
///
/// 項目が「モデル名」だけなら、そのモデルの既定のスタイル（Neutral）だけ。ほかのスタイルも使わせるなら
/// 「モデル名/スタイル」も並べる（一覧に出る名前と同じ書き方）。
pub fn allows(allowed: &[String], model: &Model, style: &str) -> bool {
    allowed.is_empty()
        || allowed
            .iter()
            .filter_map(|item| split_voice(item))
            .any(|(name, wanted)| {
                name == model.name && wanted.or_else(|| model.default_style()) == Some(style)
            })
}

/// 一覧に出す声の名前（/tts の補完・管理画面の選択肢）。モデルの番号の順に「モデル名」（既定のスタイル）と、
/// 既定でないスタイルごとの「モデル名/スタイル名」（スタイルの番号の順）。`TTS_VOICES` の外は出さない。
pub fn voice_names(models: &[Model], allowed: &[String]) -> Vec<String> {
    let mut names = Vec::new();
    for model in models {
        let Some(default) = model.default_style() else {
            continue;
        };
        if allows(allowed, model, default) {
            names.push(model.name.clone());
        }
        for style in model.styles.iter().filter(|s| *s != default) {
            if allows(allowed, model, style) {
                names.push(format!("{}/{style}", model.name));
            }
        }
    }
    names
}

/// `GET {base_url}/models/info` を読んで、モデルの一覧にする。200 以外・つながらない・JSON でないときは `Err`
/// （理由の文。URL は入れない）。`timeout` が無ければ、クライアントの待ち時間に任せる。
pub async fn fetch_models(
    http: &reqwest::Client,
    base_url: &str,
    timeout: Option<Duration>,
) -> Result<Vec<Model>, String> {
    let mut request = http.get(format!("{}/models/info", base_url.trim_end_matches('/')));
    if let Some(timeout) = timeout {
        request = request.timeout(timeout);
    }
    let response = request
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    let status = response.status();
    if status != reqwest::StatusCode::OK {
        return Err(format!("状態 {}", status.as_u16()));
    }
    let body = response
        .bytes()
        .await
        .map_err(|e| e.without_url().to_string())?;
    let data: Value =
        serde_json::from_slice(&body).map_err(|e| format!("JSON として読めない（{e}）"))?;
    Ok(parse_models(&data))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn model(id: u64, name: &str, styles: &[&str]) -> Model {
        Model {
            id,
            name: name.to_string(),
            styles: styles.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    /// `/models/info` の読み方: 番号の順・名前は親のディレクトリ・スタイルは番号の順。読めないものは飛ばす。
    #[test]
    fn models_are_read_from_models_info() {
        let data = json!({
            "1": {
                "config_path": "model_assets/jvnv-F1-jp/config.json",
                "model_path": "model_assets/jvnv-F1-jp/jvnv-F1-jp_e160_s14000.safetensors",
                "device": "cuda",
                "spk2id": {"jvnv-F1-jp": 0},
                "id2spk": {"0": "jvnv-F1-jp"},
                "style2id": {"Sad": 2, "Neutral": 0, "Angry": 1}
            },
            "0": {"model_path": "model_assets/amitaro/amitaro.safetensors", "style2id": {"Neutral": 0, "Happy": 1}},
            "2": {"model_path": "model_assets\\koharune-ami\\x.safetensors", "style2id": {"Neutral": 0}},
            "3": {"model_path": "model_assets/no-styles/x.safetensors", "style2id": {}},
            "4": {"model_path": "x.safetensors", "style2id": {"Neutral": 0}},
            "5": {"model_path": "model_assets/amitaro/again.safetensors", "style2id": {"Neutral": 0}},
            "6": {"style2id": {"Neutral": 0}},
            "7": "amitaro",
            "x": {"model_path": "model_assets/not-a-number/x.safetensors", "style2id": {"Neutral": 0}}
        });
        assert_eq!(
            parse_models(&data),
            vec![
                model(0, "amitaro", &["Neutral", "Happy"]),
                model(1, "jvnv-F1-jp", &["Neutral", "Angry", "Sad"]),
                model(2, "koharune-ami", &["Neutral"]),
            ]
        );
        assert!(parse_models(&Value::Null).is_empty());
        assert!(parse_models(&json!([{"name": "Kyoko"}])).is_empty());
    }

    /// 既定のスタイルは Neutral。無ければ番号がいちばん小さいもの。
    #[test]
    fn the_default_style_is_neutral_or_the_first() {
        assert_eq!(
            model(0, "a", &["Happy", "Neutral"]).default_style(),
            Some("Neutral")
        );
        assert_eq!(
            model(0, "a", &["Loud", "Calm"]).default_style(),
            Some("Loud")
        );
        assert_eq!(model(0, "a", &[]).default_style(), None);
    }

    /// 声の名前の分け方（最初の `/` で分ける。空のスタイルは省いたのと同じ。空の名前は読めない）。
    #[test]
    fn voices_are_split_at_the_first_slash() {
        assert_eq!(split_voice("amitaro"), Some(("amitaro", None)));
        assert_eq!(
            split_voice(" amitaro / Happy "),
            Some(("amitaro", Some("Happy")))
        );
        assert_eq!(split_voice("amitaro/"), Some(("amitaro", None)));
        assert_eq!(split_voice("a/b/c"), Some(("a", Some("b/c"))));
        assert_eq!(split_voice("/Happy"), None);
        assert_eq!(split_voice("  "), None);
    }

    /// 一覧の名前: 既定のスタイルは「モデル名」、ほかは「モデル名/スタイル」。TTS_VOICES の外は出さない。
    #[test]
    fn voice_names_follow_models_and_tts_voices() {
        let models = vec![
            model(0, "amitaro", &["Neutral", "Happy"]),
            model(1, "jvnv-F1-jp", &["Neutral", "Angry", "Sad"]),
            model(2, "loud", &["Loud", "Calm"]),
        ];
        assert_eq!(
            voice_names(&models, &[]),
            [
                "amitaro",
                "amitaro/Happy",
                "jvnv-F1-jp",
                "jvnv-F1-jp/Angry",
                "jvnv-F1-jp/Sad",
                "loud",
                "loud/Calm"
            ]
        );
        let allowed = parse_voice_list(Some(" amitaro , jvnv-F1-jp/Sad,,/x, loud/Loud , nobody"));
        assert_eq!(
            allowed,
            ["amitaro", "jvnv-F1-jp/Sad", "loud/Loud", "nobody"]
        );
        assert_eq!(
            voice_names(&models, &allowed),
            ["amitaro", "jvnv-F1-jp/Sad", "loud"]
        );
        assert!(allows(&allowed, &models[0], "Neutral"));
        assert!(!allows(&allowed, &models[0], "Happy"));
        assert!(allows(&[], &models[0], "Happy"));
        assert!(parse_voice_list(None).is_empty());
    }
}
