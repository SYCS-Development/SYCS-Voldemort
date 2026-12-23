//! 投稿を DANGEROUS・SUSPICIOUS・SAFE・UNKNOWN に判定する。Python の `services/content_moderation.py`。
//!
//! 決め方は Python と同じ:
//!
//! 1. VirusTotal の結果のうち、いちばん重いもので決める: 危険（10 以上）が 1 つでもあれば DANGEROUS、少しでも
//!    引っかかったものがあれば SUSPICIOUS（Groq には回さない。以前は最初に当たった結果で決めていて、後ろに危険が
//!    あっても SUSPICIOUS になっていた。rust-09 の (f)）
//! 2. Workers AI の設定も Groq の鍵も無ければ SAFE（判定の機能が無い、という扱い。「疑わしい」にはしない）
//! 3. 本文が空白だけで、VirusTotal の結果も無ければ SAFE（尋ねる材料が無い）
//! 4. **尋ねる理由（[`worth_asking`]）が無い投稿は NOT_ASKED**（AI に尋ねない）。以前はふつうの発言も 1 件ずつ尋ねて
//!    いて、2026-12-21 の夜に 1 日の上限（100 回）に当たり、43 件が判定なしで通った。絞る条件は本人が決めた
//! 5. 同じ材料（本文・状況・VirusTotal の数）の判定を 5 分覚えておき、覚えていればそれ
//! 6. Workers AI の Clef 2 に尋ねる（設定してあるときだけ）。確からしさが [`DANGER_THRESHOLD`] に届かない DANGEROUS は
//!    SUSPICIOUS にする
//! 7. Workers AI が無い・失敗したときは Groq に尋ねる。上限に当たっていれば、控えのモデル（`MODERATION_FALLBACK_MODEL`。上限はモデルごと）に尋ね直す。
//!    答えに DANGEROUS があれば DANGEROUS、SUSPICIOUS か WARNING があれば SUSPICIOUS、
//!    それ以外は SAFE。**呼び出しが失敗したら UNKNOWN**（「安全」と混ぜない。覚えもしない）

use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sycs_core::env::Env;
use sycs_core::ttl_cache::TtlCache;
use tracing::{info, warn};

use crate::groq::{Groq, GroqError, python_is_space};
use crate::security::SpamCheck;
use crate::virustotal::{MALICIOUS_THRESHOLD, VtResult};
use crate::workers_ai::{self, WorkersAi, WorkersAiConfig, WorkersAiError};

/// Groq の用途の名前（同時に送る数・間隔をこの用途で数える）。
pub const BUCKET: &str = "moderation";
/// 判定に使うモデルの既定（`MODERATION_MODEL` で変えられる）。
pub const MODEL: &str = "openai/gpt-oss-20b";
/// 判定に使うモデルを決める環境変数。Groq の回数の上限は組織 × モデルごとなので、ほかの用途と枠を分けたいときに変える。
pub const MODEL_ENV: &str = "MODERATION_MODEL";
/// 上限に当たったときに尋ね直すモデルの既定（`MODERATION_FALLBACK_MODEL` で変えられる）。
pub const FALLBACK_MODEL: &str = "qwen/qwen3.8-27b";
/// 上限に当たったときに尋ね直すモデルを決める環境変数。[`MODEL_ENV`] と同じモデルを書くと、尋ね直さない。
pub const FALLBACK_MODEL_ENV: &str = "MODERATION_FALLBACK_MODEL";
/// 1 回の送信の上限（Python の `get_groq_client(timeout=20.0)`）。
pub const TIMEOUT: Duration = Duration::from_secs(20);
/// Workers AI で判定に使うモデルを決める環境変数（既定は [`workers_ai::DECISION_MODEL`]）。
pub const WORKERS_AI_MODEL_ENV: &str = "MODERATION_WORKERS_AI_MODEL";
/// Workers AI への 1 回の送信の上限（ふつうは 0.2〜1.2 秒。遅いときは待たずに Groq へ回す）。
pub const WORKERS_AI_TIMEOUT: Duration = Duration::from_secs(5);
/// Clef 2 の DANGEROUS を危険とみなす確からしさ（0〜1）。届かなければ SUSPICIOUS（ログに出すだけ）にする。
///
/// 危険とした投稿は消して 24 時間のタイムアウトにするので、低めの DANGEROUS では動かない。2026-12-22 に作った例では、
/// 危険な投稿（11 例）は 0.59 以上、ふつうの投稿（22 例）は 0.46 以下だった。
pub const DANGER_THRESHOLD: f64 = 0.55;
/// 覚えておく判定の数。
const CACHE_MAX: usize = 2000;
/// システムへの指示。
pub const SYSTEM_PROMPT: &str =
    "You are a security moderation AI. Reply with only one word: DANGEROUS, SUSPICIOUS, or SAFE.";

/// 判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// 危険。
    Dangerous,
    /// 疑わしい。
    Suspicious,
    /// 安全（または判定の機能が無い）。
    Safe,
    /// 判定できなかった（AI の呼び出しの失敗）。
    Unknown,
    /// 尋ねる理由が無いので、尋ねていない（[`worth_asking`]）。
    NotAsked,
}

impl Verdict {
    /// 表示の名前（理由の印 `GPT:…` とログに使う）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dangerous => "DANGEROUS",
            Self::Suspicious => "SUSPICIOUS",
            Self::Safe => "SAFE",
            Self::Unknown => "UNKNOWN",
            Self::NotAsked => "NOT_ASKED",
        }
    }
}

/// 判定に渡す材料。
pub struct AssessInput<'a> {
    /// 本文。
    pub text: &'a str,
    /// VirusTotal の結果（リンク・添付の順）。
    pub vt_results: &'a [VtResult],
    /// スパムの判定の結果（当たった条件・回数・いちばん短い間隔）。
    pub spam: &'a SpamCheck,
    /// 参加して 7 日未満か。
    pub is_new_member: bool,
    /// 新しいアカウントなら、その日数のしきい値（「【新しいアカウント】…」の行に書く）。でなければ `None`。
    pub new_account_days: Option<i64>,
    /// 本文のリンクの数（https:// の無い招待も数える。[`crate::security::extract_links`]）。
    pub links: usize,
    /// 添付の数。
    pub attachments: usize,
    /// 文字の偽装があるか（[`crate::security::has_unicode_trick`]）。
    pub unicode_trick: bool,
}

/// Groq に尋ねる理由があるか: リンクか添付がある・文字の偽装がある・スパムの条件に当たった・参加して 7 日未満か、
/// 新しいアカウント。どれも無い投稿（前からいる人の、ふつうの発言）は尋ねない。
pub fn worth_asking(input: &AssessInput<'_>) -> bool {
    input.links > 0
        || input.attachments > 0
        || input.unicode_trick
        || input.spam.is_spam()
        || input.is_new_member
        || input.new_account_days.is_some()
}

/// VirusTotal の結果だけで決まる判定。決まらなければ `None`（Groq に尋ねる）。Python の `_vt_verdict`。
///
/// いちばん重い結果で決める。重さの決め方は検査の印（`VT_DANGEROUS`・`VT_SUSPICIOUS`）と同じ: 危険と判定した
/// エンジンの最大が 10 以上なら危険、危険・疑わしいのどちらかが 1 つでもあれば疑わしい。
pub fn vt_verdict(results: &[VtResult]) -> Option<Verdict> {
    let max_malicious = results.iter().map(|r| r.malicious).max()?;
    let max_suspicious = results.iter().map(|r| r.suspicious).max()?;
    if max_malicious >= MALICIOUS_THRESHOLD {
        Some(Verdict::Dangerous)
    } else if max_malicious > 0 || max_suspicious > 0 {
        Some(Verdict::Suspicious)
    } else {
        None
    }
}

/// 状況の行（スパム・高頻度・新規・新しいアカウント）。無ければ空。あれば最後に空行を 1 つ足す。Python の
/// `_context_lines`。
///
/// スパムは、当たった条件ごとに 1 行（何の条件で・何回か。繰り返しは、またがったチャンネルの数も。S3）。
pub fn context_block(
    spam: &SpamCheck,
    is_new_member: bool,
    new_account_days: Option<i64>,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    if spam.repeat {
        lines.push(format!(
            "【スパム警告】直近{}秒間に同じ内容を{}回投稿しています（{}チャンネル）。",
            spam.repeat_window, spam.repeat_count, spam.repeat_channels
        ));
    }
    if spam.flood {
        lines.push(format!(
            "【スパム警告】直近{}秒間に{}回メッセージを送信しています。",
            spam.flood_window, spam.flood_count
        ));
    }
    let min_interval = spam.min_interval;
    if min_interval.is_finite() && min_interval < 2.0 {
        lines.push(format!(
            "【高頻度】メッセージ送信間隔が最短{min_interval:.1}秒と非常に短いです。"
        ));
    }
    if is_new_member {
        lines.push("【新規】このユーザーはサーバー参加から7日未満の新規メンバーです。".into());
    }
    if let Some(days) = new_account_days {
        lines.push(format!(
            "【新しいアカウント】このユーザーのアカウントは作成から{days}日未満です。"
        ));
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n\n", lines.join("\n"))
    }
}

/// 利用者としての問い。
pub fn prompt(context_block: &str, text: &str) -> String {
    format!(
        "あなたはDiscordサーバーのセキュリティモデレーションAIです。\n\
         以下の情報をもとに投稿を判定し、DANGEROUS / SUSPICIOUS / SAFE のいずれか1語のみで回答してください。\n\n\
         判定基準:\n\
         - DANGEROUS: フィッシング詐欺、マルウェア拡散、レイド攻撃、明確な規約違反\n\
         - SUSPICIOUS: スパム行動、不審なリンク、新規メンバーによる一方的な宣伝、疑わしい内容\n\
         - SAFE: 通常のコミュニケーション\n\n\
         {context_block}\
         投稿内容:\n{text}"
    )
}

/// Groq へ送る本文（既定のモデル）。
pub fn request_body(context_block: &str, text: &str) -> Value {
    request_body_for(MODEL, context_block, text)
}

/// Groq へ送る本文（モデルを決めて）。
pub fn request_body_for(model: &str, context_block: &str, text: &str) -> Value {
    json!({
        "model": model,
        "messages": [
            {"role": "system", "content": SYSTEM_PROMPT},
            {"role": "user", "content": prompt(context_block, text)},
        ],
    })
}

/// 控えのモデルへ送る本文。既定の Qwen は考えた文を答えに混ぜることがあり、その中の「DANGEROUS」を判定と読み違えるので、
/// 答えだけを返させる（`reasoning_format`）。OpenAI のモデルは考えた文を別に返すので付けない。
pub fn fallback_body_for(model: &str, context_block: &str, text: &str) -> Value {
    let mut body = request_body_for(model, context_block, text);
    if !model.starts_with("openai/") {
        body["reasoning_format"] = json!("hidden");
    }
    body
}

/// Workers AI の Clef 2 へ送る本文。基準は [`prompt`] と同じ。答えの文は作らず、3 つの確からしさを返す。
pub fn decision_body(model: &str, context_block: &str, text: &str) -> Value {
    let state = json!(format!("{context_block}投稿内容:\n{text}"));
    let questions = json!({
        "verdict": {
            "type": "choice",
            "instructions": "Discordサーバーへの投稿を、セキュリティの観点で判定してください。",
            "criteria": {
                "DANGEROUS": "フィッシング詐欺、マルウェア拡散、レイド攻撃、明確な規約違反",
                "SUSPICIOUS": "スパム行動、不審なリンク、新規メンバーによる一方的な宣伝、疑わしい内容",
                "SAFE": "通常のコミュニケーション",
            },
        },
    });
    workers_ai::decision_body(model, state, questions)
}

/// Clef 2 の答えを判定にする。読めなければ `None`。
pub fn decision_of(result: &Value) -> Option<Verdict> {
    let answer = &result["answers"]["verdict"];
    let dangerous = answer["probabilities"]["DANGEROUS"].as_f64()?;
    match answer["choice"].as_str()? {
        "DANGEROUS" if dangerous >= DANGER_THRESHOLD => Some(Verdict::Dangerous),
        "DANGEROUS" | "SUSPICIOUS" => Some(Verdict::Suspicious),
        "SAFE" => Some(Verdict::Safe),
        _ => None,
    }
}

/// 判定を使い回してよい範囲の鍵。本文だけでなく、状況と VirusTotal の数も混ぜる（同じ文でも
/// 状況が違えば別の答えが出うる）。Python の `_verdict_key`。
pub fn verdict_key(text: &str, vt_results: &[VtResult], context_block: &str) -> String {
    let vt_digest = vt_results
        .iter()
        .map(|r| format!("{}/{}", r.malicious, r.suspicious))
        .collect::<Vec<_>>()
        .join("|");
    let material = [context_block, &vt_digest, text].join("\0");
    hex::encode(Sha256::digest(material.as_bytes()))
}

/// Groq の答えを判定にする。大文字にそろえてから、語が含まれるかで見る。
pub fn verdict_of(reply: &str) -> Verdict {
    let upper = reply.to_uppercase();
    if upper.contains("DANGEROUS") {
        Verdict::Dangerous
    } else if upper.contains("SUSPICIOUS") || upper.contains("WARNING") {
        Verdict::Suspicious
    } else {
        Verdict::Safe
    }
}

/// 応答から答えの文を取り出す。Python の `response.choices[0].message.content`（文字列でなければ
/// `.upper()` で落ちて UNKNOWN になる）。
pub fn reply_of(response: &Value) -> Option<&str> {
    response["choices"][0]["message"]["content"].as_str()
}

/// プロセスの中の時刻（秒）。Python の `time.monotonic()`。
fn monotonic() -> f64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_secs_f64()
}

/// 判定する口。1 つを使い回す（判定を覚えておくため）。
pub struct Moderation {
    /// Groq の先に尋ねる Workers AI（設定が無ければ使わない）。
    workers_ai: Option<Arc<WorkersAi>>,
    workers_ai_model: String,
    groq: Arc<Groq>,
    model: String,
    /// 上限に当たったときに尋ね直すモデル（無ければ尋ね直さない）。
    fallback_model: Option<String>,
    cache: Mutex<TtlCache<String, Verdict>>,
}

impl Moderation {
    /// 作る（モデルは既定の [`MODEL`]）。`cache_ttl_seconds` は判定を覚えておく長さ。
    pub fn new(groq: Arc<Groq>, cache_ttl_seconds: f64) -> Self {
        Self {
            workers_ai: None,
            workers_ai_model: workers_ai::DECISION_MODEL.to_string(),
            groq,
            model: MODEL.to_string(),
            fallback_model: None,
            cache: Mutex::new(TtlCache::new(cache_ttl_seconds, CACHE_MAX)),
        }
    }

    /// 判定に使うモデルを決める（`MODERATION_MODEL`）。
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// 上限に当たったときに尋ね直すモデルを決める（`MODERATION_FALLBACK_MODEL`）。[`Moderation::with_model`] のあとに
    /// 呼ぶ。同じモデルなら尋ね直さない（枠が同じなので通らない）。
    #[must_use]
    pub fn with_fallback_model(mut self, model: impl Into<String>) -> Self {
        self.fallback_model = Some(model.into()).filter(|m| *m != self.model);
        self
    }

    /// Groq の先に尋ねる Workers AI と、そのモデルを渡す（`None` なら Groq だけ）。
    #[must_use]
    pub fn with_workers_ai(
        mut self,
        workers_ai: Option<Arc<WorkersAi>>,
        model: impl Into<String>,
    ) -> Self {
        self.workers_ai = workers_ai;
        self.workers_ai_model = model.into();
        self
    }

    /// 環境変数（`MODERATION_CACHE_TTL_SECONDS`、既定 300・下限 10。`MODERATION_MODEL`、既定 [`MODEL`]。
    /// `MODERATION_FALLBACK_MODEL`、既定 [`FALLBACK_MODEL`]。Workers AI は [`WorkersAiConfig::from_env`]）から作る。
    pub fn from_env(groq: Arc<Groq>, env: &Env) -> Self {
        let ttl = env.int("MODERATION_CACHE_TTL_SECONDS", 300, Some(10), None);
        Self::new(groq, ttl as f64)
            .with_model(env.string(MODEL_ENV, MODEL))
            .with_fallback_model(env.string(FALLBACK_MODEL_ENV, FALLBACK_MODEL))
            .with_workers_ai(
                WorkersAiConfig::from_env(env).map(|c| Arc::new(WorkersAi::new(c))),
                env.string(WORKERS_AI_MODEL_ENV, workers_ai::DECISION_MODEL),
            )
    }

    /// 判定する。Python の `gpt_assess`。
    pub async fn assess(&self, input: &AssessInput<'_>) -> Verdict {
        if let Some(verdict) = vt_verdict(input.vt_results) {
            return verdict;
        }
        if self.workers_ai.is_none() && !self.groq.has_key() {
            return Verdict::Safe;
        }
        let context = context_block(input.spam, input.is_new_member, input.new_account_days);
        // 判じるものが何も無いなら呼ばない（画像だけの投稿など）。
        let blank = input.text.chars().all(python_is_space);
        if blank && input.vt_results.is_empty() {
            return Verdict::Safe;
        }
        // 本文も状況も空なら、添付があっても AI に渡すものが無い（添付の中身は VirusTotal が見る）。
        if !worth_asking(input) || (blank && context.is_empty()) {
            return Verdict::NotAsked;
        }
        let key = verdict_key(input.text, input.vt_results, &context);
        if let Some(cached) = self.lock().get(&key, monotonic()) {
            return cached;
        }
        let mut verdict = self.ask_workers_ai(&context, input.text).await;
        if verdict.is_none() {
            verdict = self.ask_groq(&context, input.text).await;
        }
        // 失敗は覚えない。覚えると、次の同じ投稿も判定されないまま通る。
        let Some(verdict) = verdict else {
            return Verdict::Unknown;
        };
        self.lock().set(key, verdict, monotonic());
        verdict
    }

    /// Workers AI に尋ねる。設定が無い・失敗したときは `None`（Groq に尋ねる）。
    async fn ask_workers_ai(&self, context: &str, text: &str) -> Option<Verdict> {
        let ai = self.workers_ai.as_ref()?;
        let model = &self.workers_ai_model;
        let body = decision_body(model, context, text);
        let result = match ai.run(model, WORKERS_AI_TIMEOUT, &body).await {
            Ok(result) => result,
            // 使い切ったことは、止めたときに 1 回ログに出してある。
            Err(WorkersAiError::Held) => return None,
            Err(e) => {
                warn!("Workers AI の判定に失敗しました（Groq に尋ねます）: {e}");
                return None;
            }
        };
        let Some(verdict) = decision_of(&result) else {
            warn!("Workers AI の判定に失敗しました（Groq に尋ねます）: 応答に判定がありません");
            return None;
        };
        let probability = |name: &str| {
            result["answers"]["verdict"]["probabilities"][name]
                .as_f64()
                .unwrap_or(f64::NAN)
        };
        info!(
            "Workers AI に尋ねました 判定={} 危険={:.2} 疑わしい={:.2} 安全={:.2}",
            verdict.as_str(),
            probability("DANGEROUS"),
            probability("SUSPICIOUS"),
            probability("SAFE"),
        );
        Some(verdict)
    }

    /// Groq に尋ねて判定にする。失敗したら `None`。
    async fn ask_groq(&self, context: &str, text: &str) -> Option<Verdict> {
        let response = match self.ask(context, text).await {
            Ok(response) => response,
            Err(e) => {
                warn!("Groq の判定に失敗しました（この投稿は判定なしで続けます）: {e}");
                return None;
            }
        };
        let Some(reply) = reply_of(&response) else {
            warn!(
                "Groq の判定に失敗しました（この投稿は判定なしで続けます）: 応答に答えの文がありません"
            );
            return None;
        };
        let verdict = verdict_of(reply);
        info!("Groq に尋ねました 判定={}", verdict.as_str());
        Some(verdict)
    }

    /// Groq に尋ねる。上限に当たっていたら、控えのモデルに尋ね直す（ほかの失敗は、モデルを替えても直らないのでそのまま）。
    async fn ask(&self, context: &str, text: &str) -> Result<Value, GroqError> {
        let body = request_body_for(&self.model, context, text);
        let first = self.groq.chat_completion(BUCKET, TIMEOUT, &body).await;
        let limited = matches!(&first, Err(e) if e.is_rate_limited());
        let Some(model) = self.fallback_model.as_deref().filter(|_| limited) else {
            return first;
        };
        let body = fallback_body_for(model, context, text);
        self.groq.chat_completion(BUCKET, TIMEOUT, &body).await
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TtlCache<String, Verdict>> {
        self.cache.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::groq::GroqConfig;

    fn vt(malicious: i64, suspicious: i64) -> VtResult {
        VtResult {
            status: "ok".into(),
            kind: "url".into(),
            malicious,
            suspicious,
            reason: None,
        }
    }

    /// VirusTotal の結果は、いちばん重いもので決まること（後ろの危険も見る、Python の `_vt_verdict`）。
    #[test]
    fn virustotal_decides_by_the_heaviest() {
        assert_eq!(vt_verdict(&[vt(10, 0)]), Some(Verdict::Dangerous));
        assert_eq!(vt_verdict(&[vt(9, 0)]), Some(Verdict::Suspicious));
        assert_eq!(vt_verdict(&[vt(0, 1)]), Some(Verdict::Suspicious));
        assert_eq!(
            vt_verdict(&[vt(0, 0), vt(0, 1), vt(20, 0)]),
            Some(Verdict::Dangerous)
        );
        assert_eq!(
            vt_verdict(&[vt(3, 0), vt(0, 0), vt(10, 2)]),
            Some(Verdict::Dangerous)
        );
        assert_eq!(
            vt_verdict(&[vt(0, 0), vt(-1, -1), vt(9, 0)]),
            Some(Verdict::Suspicious)
        );
        // ダウンロードの失敗（-1）は引っかかっていない。
        assert_eq!(vt_verdict(&[vt(-1, -1), vt(0, 0)]), None);
        assert_eq!(vt_verdict(&[]), None);
    }

    fn spam(min_interval: f64) -> SpamCheck {
        SpamCheck {
            min_interval,
            ..SpamCheck::default()
        }
    }

    /// 状況の行の書き方と条件（当たった条件ごとのスパム・2 秒未満・新規・新しいアカウント）。
    #[test]
    fn the_context_lines_match_python() {
        let quiet = SpamCheck {
            repeat_count: 2,
            flood_count: 7,
            ..SpamCheck::default()
        };
        assert_eq!(context_block(&quiet, false, None), "");
        let both = SpamCheck {
            repeat: true,
            repeat_count: 3,
            repeat_channels: 2,
            flood: true,
            flood_count: 8,
            min_interval: 1.25,
            ..SpamCheck::default()
        };
        assert_eq!(
            context_block(&both, true, Some(7)),
            "【スパム警告】直近60秒間に同じ内容を3回投稿しています（2チャンネル）。\n\
             【スパム警告】直近10秒間に8回メッセージを送信しています。\n\
             【高頻度】メッセージ送信間隔が最短1.2秒と非常に短いです。\n\
             【新規】このユーザーはサーバー参加から7日未満の新規メンバーです。\n\
             【新しいアカウント】このユーザーのアカウントは作成から7日未満です。\n\n"
        );
        assert_eq!(context_block(&spam(2.0), false, None), "");
        assert_eq!(
            context_block(&spam(1.95), false, None),
            "【高頻度】メッセージ送信間隔が最短1.9秒と非常に短いです。\n\n"
        );
    }

    /// 小数 1 桁の丸めが Python の `f"{x:.1f}"` と同じこと（Python 3.13 の出力。ちょうど半分は偶数へ）。
    #[test]
    fn one_decimal_rounds_like_python() {
        for (x, want) in [
            (1.25, "1.2"),
            (1.95, "1.9"),
            (0.25, "0.2"),
            (0.75, "0.8"),
            (1.75, "1.8"),
            (0.05, "0.1"),
            (0.15, "0.1"),
            (0.35, "0.3"),
            (1.45, "1.4"),
            (0.45, "0.5"),
            (0.85, "0.8"),
            (1.05, "1.1"),
        ] {
            assert_eq!(format!("{x:.1}"), want, "{x}");
        }
    }

    /// 問いの形（状況の行は「投稿内容」の前）。
    #[test]
    fn the_prompt_matches_python() {
        let p = prompt("【新規】x\n\n", "本文");
        assert!(p.starts_with(
            "あなたはDiscordサーバーのセキュリティモデレーションAIです。\n以下の情報"
        ));
        assert!(p.ends_with("- SAFE: 通常のコミュニケーション\n\n【新規】x\n\n投稿内容:\n本文"));
        let body = request_body("", "hi");
        assert_eq!(body["model"], "openai/gpt-oss-20b");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["content"], prompt("", "hi"));
        // モデルだけを変えた本文（MODERATION_MODEL）。
        let other = request_body_for("other/model", "", "hi");
        assert_eq!(other["model"], "other/model");
        assert_eq!(other["messages"], body["messages"]);
        // 控えのモデル: 問いは同じで、考えた文を答えに混ぜない指定だけを足す（OpenAI のモデルには足さない）。
        let mut fallback = fallback_body_for(FALLBACK_MODEL, "", "hi");
        assert_eq!(fallback["reasoning_format"], "hidden");
        fallback.as_object_mut().unwrap().remove("reasoning_format");
        assert_eq!(fallback, request_body_for(FALLBACK_MODEL, "", "hi"));
        assert_eq!(fallback_body_for(MODEL, "", "hi"), body);
    }

    /// MODERATION_MODEL を読み、空なら既定のモデルにすること。
    #[test]
    fn the_model_comes_from_the_environment() {
        let groq = || {
            Arc::new(Groq::new(GroqConfig {
                api_key: None,
                base_url: String::new(),
                max_concurrent: 1,
                min_interval: 0.0,
                max_retries: 0,
                retry_base_delay: 0.5,
                retry_max_delay: 0.5,
                max_retry_after: 30.0,
                proxy: None,
            }))
        };
        let env = |value: &'static str| {
            Env::from_fn(move |k| (k == MODEL_ENV).then(|| value.to_string()))
        };
        assert_eq!(Moderation::from_env(groq(), &env(" m/x ")).model, "m/x");
        assert_eq!(Moderation::from_env(groq(), &env("  ")).model, MODEL);
        assert_eq!(Moderation::new(groq(), 300.0).model, MODEL);
    }

    /// MODERATION_FALLBACK_MODEL を読み、空なら既定にすること。判定のモデルと同じなら尋ね直さないこと。
    #[test]
    fn the_fallback_model_comes_from_the_environment() {
        let fallback = |pairs: &'static [(&'static str, &'static str)]| {
            let env = Env::from_fn(move |k| {
                pairs
                    .iter()
                    .find(|(name, _)| *name == k)
                    .map(|(_, value)| value.to_string())
            });
            Moderation::from_env(Arc::new(Groq::new(GroqConfig::from_env(&env))), &env)
                .fallback_model
        };
        assert_eq!(fallback(&[]).as_deref(), Some(FALLBACK_MODEL));
        assert_eq!(
            fallback(&[(FALLBACK_MODEL_ENV, "m/y")]).as_deref(),
            Some("m/y")
        );
        assert_eq!(fallback(&[(FALLBACK_MODEL_ENV, MODEL)]), None);
        assert_eq!(
            fallback(&[(MODEL_ENV, "m/z"), (FALLBACK_MODEL_ENV, "m/z")]),
            None
        );
    }

    /// 答えの読み方（大文字にそろえて、含まれるかで見る）。
    #[test]
    fn replies_become_verdicts() {
        assert_eq!(verdict_of("dangerous"), Verdict::Dangerous);
        assert_eq!(verdict_of("NOT DANGEROUS, SAFE"), Verdict::Dangerous);
        assert_eq!(verdict_of("Suspicious."), Verdict::Suspicious);
        assert_eq!(verdict_of("warning"), Verdict::Suspicious);
        assert_eq!(verdict_of("ſuſpiciouſ"), Verdict::Suspicious);
        assert_eq!(verdict_of("SAFE"), Verdict::Safe);
        assert_eq!(verdict_of(""), Verdict::Safe);
        assert_eq!(verdict_of("わかりません"), Verdict::Safe);
    }

    /// 答えの文は choices[0].message.content の文字列だけ。
    #[test]
    fn the_reply_is_the_first_choice_content() {
        let ok = json!({"choices": [{"message": {"content": "SAFE"}}]});
        assert_eq!(reply_of(&ok), Some("SAFE"));
        for bad in [
            json!({"choices": []}),
            json!({"choices": "abc"}),
            json!({"choices": [{"message": {"content": null}}]}),
            json!({"choices": [{"message": {"content": 1}}]}),
            json!({"choices": [{"message": "SAFE"}]}),
            json!(null),
            json!([1]),
        ] {
            assert_eq!(reply_of(&bad), None, "{bad}");
        }
    }

    /// Clef 2 の答えの読み方。確からしさが足りない DANGEROUS は SUSPICIOUS にすること。
    #[test]
    fn clef_answers_become_verdicts() {
        let answer = |choice: &str, dangerous: f64| {
            json!({"answers": {"verdict": {
                "choice": choice,
                "probabilities": {"DANGEROUS": dangerous, "SUSPICIOUS": 0.1, "SAFE": 0.1},
            }}})
        };
        for (choice, dangerous, want) in [
            ("DANGEROUS", 0.59, Some(Verdict::Dangerous)),
            ("DANGEROUS", DANGER_THRESHOLD, Some(Verdict::Dangerous)),
            ("DANGEROUS", 0.54, Some(Verdict::Suspicious)),
            ("SUSPICIOUS", 0.46, Some(Verdict::Suspicious)),
            ("SAFE", 0.01, Some(Verdict::Safe)),
            ("OTHER", 0.9, None),
        ] {
            assert_eq!(
                decision_of(&answer(choice, dangerous)),
                want,
                "{choice} {dangerous}"
            );
        }
        assert_eq!(decision_of(&json!({"response": "SAFE"})), None);
        assert_eq!(
            decision_of(&json!({"answers": {"verdict": {"choice": "SAFE"}}})),
            None,
            "確からしさが無い"
        );
    }

    /// Clef 2 へ送る形（状況の行は「投稿内容」の前。モデルの名前は最後の部分だけ）。
    #[test]
    fn the_clef_request_carries_the_context_and_the_text() {
        let body = decision_body("@cf/cloudflare/clef-2", "【新規】x\n\n", "本文");
        assert_eq!(body["model"], "clef-2");
        assert_eq!(body["state"], "【新規】x\n\n投稿内容:\n本文");
        let question = &body["questions"]["verdict"];
        assert_eq!(question["type"], "choice");
        // 基準の文は Groq への問いと同じ。
        for (name, text) in question["criteria"].as_object().unwrap() {
            let line = format!("- {name}: {}\n", text.as_str().unwrap());
            assert!(prompt("", "").contains(&line), "{line}");
        }
    }

    /// 鍵は本文・状況・VirusTotal の数のどれが違っても変わること。
    #[test]
    fn the_cache_key_covers_every_material() {
        let base = verdict_key("a", &[vt(0, 0)], "");
        assert_eq!(base, verdict_key("a", &[vt(0, 0)], ""));
        assert_ne!(base, verdict_key("b", &[vt(0, 0)], ""));
        assert_ne!(base, verdict_key("a", &[vt(0, 1)], ""));
        assert_ne!(base, verdict_key("a", &[], ""));
        assert_ne!(base, verdict_key("a", &[vt(0, 0)], "x"));
        // 区切りが入るので、境目をずらしても同じにならない。
        assert_ne!(verdict_key("ab", &[], "c"), verdict_key("b", &[], "ca"));
    }

    fn moderation(key: Option<&str>) -> Moderation {
        let groq = Groq::new(GroqConfig {
            api_key: key.map(str::to_string),
            // 呼んだら必ず失敗する場所（呼ばないはずの経路で呼んだら UNKNOWN になって分かる）。
            base_url: "http://127.0.0.1:9".into(),
            max_concurrent: 3,
            min_interval: 0.0,
            max_retries: 0,
            retry_base_delay: 0.5,
            retry_max_delay: 0.5,
            max_retry_after: 30.0,
            proxy: None,
        });
        Moderation::new(Arc::new(groq), 300.0)
    }

    static QUIET: LazyLock<SpamCheck> = LazyLock::new(SpamCheck::default);

    fn input<'a>(text: &'a str, vt_results: &'a [VtResult]) -> AssessInput<'a> {
        AssessInput {
            text,
            vt_results,
            spam: &QUIET,
            is_new_member: false,
            new_account_days: None,
            links: 1,
            attachments: 0,
            unicode_trick: false,
        }
    }

    /// 尋ねる理由は 6 つ（どれか 1 つで尋ねる）。前からいる人のふつうの発言は尋ねないこと。
    #[test]
    fn ordinary_posts_are_not_worth_asking() {
        let ordinary = || AssessInput {
            links: 0,
            ..input("こんにちは", &[])
        };
        assert!(!worth_asking(&ordinary()));
        // 送る間隔が短いだけ（スパムの条件には当たっていない）では尋ねない。
        let fast = spam(0.5);
        assert!(!worth_asking(&AssessInput {
            spam: &fast,
            ..ordinary()
        }));
        let repeat = SpamCheck {
            repeat: true,
            ..SpamCheck::default()
        };
        let flood = SpamCheck {
            flood: true,
            ..SpamCheck::default()
        };
        for (why, asked) in [
            (
                "リンク",
                AssessInput {
                    links: 1,
                    ..ordinary()
                },
            ),
            (
                "添付",
                AssessInput {
                    attachments: 1,
                    ..ordinary()
                },
            ),
            (
                "文字の偽装",
                AssessInput {
                    unicode_trick: true,
                    ..ordinary()
                },
            ),
            (
                "同じ内容の繰り返し",
                AssessInput {
                    spam: &repeat,
                    ..ordinary()
                },
            ),
            (
                "連投",
                AssessInput {
                    spam: &flood,
                    ..ordinary()
                },
            ),
            (
                "参加したばかり",
                AssessInput {
                    is_new_member: true,
                    ..ordinary()
                },
            ),
            (
                "新しいアカウント",
                AssessInput {
                    new_account_days: Some(7),
                    ..ordinary()
                },
            ),
        ] {
            assert!(worth_asking(&asked), "{why}");
        }
    }

    /// 鍵が無ければ SAFE、VirusTotal で決まれば呼ばない、空白だけの本文は呼ばないこと。
    #[tokio::test]
    async fn some_paths_never_call_groq() {
        assert_eq!(
            moderation(None).assess(&input("危ないかも", &[])).await,
            Verdict::Safe
        );
        let m = moderation(Some("k"));
        assert_eq!(
            m.assess(&input("x", &[vt(12, 0)])).await,
            Verdict::Dangerous
        );
        // Python の strip() は U+001C〜U+001F も落とす。
        for blank in ["", "  \n", "\u{1C}\u{3000}"] {
            assert_eq!(
                m.assess(&input(blank, &[])).await,
                Verdict::Safe,
                "{blank:?}"
            );
        }
        // 尋ねる理由が無い投稿も、本文も状況も空の添付も呼ばない。
        let ordinary = AssessInput {
            links: 0,
            ..input("x", &[])
        };
        assert_eq!(m.assess(&ordinary).await, Verdict::NotAsked);
        assert_eq!(m.assess(&input(" ", &[vt(0, 0)])).await, Verdict::NotAsked);
        // 材料があれば呼ぶ（ここでは呼べないので UNKNOWN）。
        assert_eq!(m.assess(&input("x", &[])).await, Verdict::Unknown);
        let clean = [vt(0, 0)];
        let new_member = AssessInput {
            is_new_member: true,
            ..input(" ", &clean)
        };
        assert_eq!(m.assess(&new_member).await, Verdict::Unknown);
    }

    /// 失敗（UNKNOWN）は覚えないこと。
    #[tokio::test]
    async fn failures_are_not_remembered() {
        let m = moderation(Some("k"));
        assert_eq!(m.assess(&input("x", &[])).await, Verdict::Unknown);
        assert!(m.lock().is_empty());
    }
}
