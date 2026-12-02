//! 日次の Web Push の配信と、起動時のテスト。Python の `webapp/app.py` の `dispatch_top_delta_notification`・
//! `_pick_top_delta`・`_send_push_to_subscriptions`・`_running_in_container`・`_startup_test_enabled`・
//! `_dispatch_startup_test_push_notification`・`_run_startup_test_jobs` と、`webapp/push_service.py` の
//! `build_push_payload` の写し。W3-5 のスケジューラが呼ぶ口 [`PushJobs`] の実装 [`WebPushJobs`]。計画の 6.3。
//!
//! # 日次の配信（[`WebPushJobs::dispatch`]）
//!
//! 1. VAPID が無効なら何もしない。`enforce_schedule_time`（起動時）なら、JST の今が配る時刻
//!    （`PUSH_NOTIFY_HOUR_JST`・`PUSH_NOTIFY_MINUTE_JST`）より前なら何もしない（定期の仕事は時刻を見ない）
//! 2. 最新の値段（[`latest_prices`]。キャッシュも使う）から、前日差の絶対値が最大の金属（同じなら gold・silver・
//!    platinum の順で先のもの。日付と前日差の両方がある金属だけ。[`pick_top_delta`]）。無ければ何もしない
//! 3. 購読を全部読む。無ければ何もしない
//! 4. その日付の枠を取る（`notification_dispatch`。取れなければ、ほかのプロセスが送った・送っている）
//! 5. 本文（[`build_push_payload`]）: `{"title": "本日の価格変動通知 (JST 11:00)", "body": "<表示名>の前日差が最大:
//!    <符号><前日差の .2f> 円/g (<日付>)", "url": "/", "tag": "metal-daily-delta"}`。前日差は Decimal の `.2f`
//!    （偶数への丸め。負の小さい値は `-0.00`）、符号は 0 以上（-0 も）なら `+`。題の「11:00」は、配る時刻を変えても
//!    そのまま（Python のまま。計画の 12.）
//! 6. 1 件ずつ順に送る（[`PushSender::send`]）。404・410 の購読を、枠の `detail`（`<金属>:<前日差の str>:ok=<数>:
//!    stale=<数>`）と同じトランザクションで消す。その書き込みが落ちたら、枠を消してから誤りを返す（次の回に送り
//!    直せるように）
//!
//! # 起動時のテスト（[`WebPushJobs::run_startup_tests`]。`STARTUP_TEST_*`。既定は無効）
//!
//! `STARTUP_TEST_MODE` が偽なら何もしない（実行の旗が立っていれば警告だけ）。`STARTUP_TEST_REQUIRE_DOCKER`（既定 真）
//! なら、コンテナの中でなければ何もしない。通れば、0 時の仕事（`STARTUP_TEST_RUN_MIDNIGHT_JOB_ON_BOOT`。強制の旗は
//! `STARTUP_TEST_FORCE_SNAPSHOT_REFRESH`〔既定 真〕を両方に）と、枠を取らずに本物の購読へ「【テスト】起動時 Push 通知」を
//! 送る（`STARTUP_TEST_RUN_PUSH_ON_BOOT`）。どちらの失敗もログだけ。
//!
//! APP_PUBLIC_PATH は Rust の Web では `/` だけ（[`crate::config`]。計画 11. の 9）なので、通知の `url` は `/`。

use std::cmp::Ordering;
use std::path::Path;
use std::sync::Arc;

use chrono::{NaiveDate, Timelike};
use serde_json::{Map, Value};
use sycs_core::env::Env;
use sycs_core::python_json::{Style, dumps};
use sycs_core::python_repr::python_str;
use tracing::{error, info, warn};

use super::send::{PushSender, Subscription};
use super::store::{DispatchStore, Target};
use crate::app::WebApp;
use crate::clock::jst;
use crate::decimal::Decimal;
use crate::errors::Crash;
use crate::jobs::{Duties, DutyFuture, JobError, JobFuture, PushJobs};
use crate::metals::{METALS, Metal};
use crate::prices::latest_prices;

/// 枠の種類（Python の `NOTIFY_TOP_DELTA_TYPE`）。
pub const NOTIFY_TOP_DELTA_TYPE: &str = "daily_top_delta";
/// 日次の通知の題。
pub const DAILY_TITLE: &str = "本日の価格変動通知 (JST 11:00)";
/// 起動時のテストの通知の題。
pub const STARTUP_TITLE: &str = "【テスト】起動時 Push 通知";
/// 通知の tag（端末で 1 件にまとめる。Python の `build_push_payload` の決まった値）。
pub const PAYLOAD_TAG: &str = "metal-daily-delta";
/// 通知の url（Python の `APP_PUBLIC_ROOT`。Rust の Web は `/` だけ）。
pub const PUBLIC_ROOT: &str = "/";
/// 本文の書き方（`json.dumps(payload, ensure_ascii=False)`。区切りは既定の `", "`・`": "`）。
const PAYLOAD_STYLE: Style = Style {
    ensure_ascii: false,
    item_separator: ", ",
    key_separator: ": ",
};

/// 通知の本文（Python の `build_push_payload`。鍵は title・body・url・tag の順）。
pub fn build_push_payload(title: &str, body: &str, url: &str) -> String {
    let mut payload = Map::new();
    payload.insert("title".to_string(), Value::from(title));
    payload.insert("body".to_string(), Value::from(body));
    payload.insert("url".to_string(), Value::from(url));
    payload.insert("tag".to_string(), Value::from(PAYLOAD_TAG));
    dumps(&Value::Object(payload), PAYLOAD_STYLE)
}

/// 前日差がいちばん大きい金属（Python の `_pick_top_delta` の答え）。
#[derive(Clone, Debug, PartialEq)]
pub struct TopDelta {
    /// 金属。
    pub metal: &'static Metal,
    /// 前日差（`Decimal(delta_raw)`）。
    pub delta: Decimal,
    /// 日付（最新の値段の `date` のまま。いつもは `YYYY-MM-DD` の文字）。
    pub snapshot_date: Value,
}

impl TopDelta {
    /// `<符号><前日差の .2f>`（Python の `f"{delta_sign}{delta_value:.2f}"`）。
    pub fn signed_delta(&self) -> Result<String, Crash> {
        let sign = if is_negative(&self.delta) { "" } else { "+" };
        Ok(format!("{sign}{}", self.delta.format_fixed(2)?))
    }

    /// 日付の文字（f-string の `{snapshot_date}`）。
    pub fn date_text(&self) -> String {
        python_str(&self.snapshot_date)
    }
}

/// 辞書でない値に `.get` したときの例外（壊れたキャッシュの中身）。
fn no_get(what: &str) -> Crash {
    Crash::new(
        "AttributeError",
        format!("{what} は辞書ではありません（'get' がありません）"),
    )
}

/// Python の真偽の読み方（`if not item`）。
fn is_falsy(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(flag) => !flag,
        Value::Number(number) => number
            .as_f64()
            .is_some_and(|x| x.classify() == std::num::FpCategory::Zero),
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
    }
}

/// `Decimal(delta_raw)`（キャッシュの中身は、Python も Rust も文字で書く。整数も読む。ほかは TypeError にする）。
fn decimal_of(value: &Value) -> Result<Decimal, Crash> {
    match value {
        Value::String(text) => Ok(Decimal::parse(text)?),
        Value::Number(number) if !number.is_f64() => Ok(Decimal::parse(&number.to_string())?),
        other => Err(Crash::new(
            "TypeError",
            format!(
                "conversion from {} to Decimal is not supported",
                python_type(other)
            ),
        )),
    }
}

/// Python の型の名前（誤りの文に使う）。
fn python_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `str(decimal)` を、先頭と末尾の 0 を落とした数字の並びと、最後の数字の桁（10 の何乗か）にする（0 は空の並び）。
fn magnitude(value: &Decimal) -> (String, i64) {
    let text = value.to_string();
    let unsigned = text.trim_start_matches('-');
    let (mantissa, exponent) = match unsigned.split_once('E') {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i64>().unwrap_or(0)),
        None => (unsigned, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    let significant = digits.trim_start_matches('0');
    let trimmed = significant.trim_end_matches('0');
    let shifted = i64::try_from(significant.len() - trimmed.len()).unwrap_or(0);
    let fraction_digits = i64::try_from(fraction.len()).unwrap_or(0);
    (trimmed.to_string(), exponent - fraction_digits + shifted)
}

/// `abs(a)` と `abs(b)` の大小（Python の Decimal の比べ方。桁は落とさずに比べる）。
pub fn compare_magnitude(a: &Decimal, b: &Decimal) -> Ordering {
    let (a_digits, a_exponent) = magnitude(a);
    let (b_digits, b_exponent) = magnitude(b);
    match (a_digits.is_empty(), b_digits.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        (false, false) => {}
    }
    // いちばん上の桁の位置で比べ、同じなら数字の並びを左から比べる（0.d1d2… の大小）。
    let top = |digits: &str, exponent: i64| exponent + i64::try_from(digits.len()).unwrap_or(0);
    top(&a_digits, a_exponent)
        .cmp(&top(&b_digits, b_exponent))
        .then_with(|| a_digits.cmp(&b_digits))
}

/// 0 より小さいか（Python の `not (delta >= 0)`。負の 0 は 0 と同じ）。
pub fn is_negative(value: &Decimal) -> bool {
    value.to_string().starts_with('-') && !magnitude(value).0.is_empty()
}

/// 前日差の絶対値が最大の金属（Python の `_pick_top_delta`）。最新の値段が辞書でない・金属の項目が辞書でない
/// （空のものは飛ばす）・前日差が読めない、は拾えなかった例外。
pub fn pick_top_delta(snapshot: &Value) -> Result<Option<TopDelta>, Crash> {
    let Value::Object(snapshot) = snapshot else {
        return Err(no_get("latest_snapshot"));
    };
    let mut top: Option<TopDelta> = None;
    for metal in METALS {
        let Some(item) = snapshot.get(metal.key) else {
            continue;
        };
        if is_falsy(item) {
            continue;
        }
        let Value::Object(item) = item else {
            return Err(no_get("item"));
        };
        let delta_raw = item.get("delta_from_previous").filter(|v| !v.is_null());
        let date = item.get("date").filter(|v| !v.is_null());
        let (Some(delta_raw), Some(date)) = (delta_raw, date) else {
            continue;
        };
        let delta = decimal_of(delta_raw)?;
        let larger = top
            .as_ref()
            .is_none_or(|current| compare_magnitude(&delta, &current.delta) == Ordering::Greater);
        if larger {
            top = Some(TopDelta {
                metal,
                delta,
                snapshot_date: date.clone(),
            });
        }
    }
    Ok(top)
}

/// `datetime.fromisoformat(snapshot_date).date()`（最新の値段の日付は `YYYY-MM-DD` の文字だけを読む。Python は時刻つきの
/// 形も読むが、Python も Rust もこの形でしか書かない）。
fn snapshot_day(value: &Value) -> Result<NaiveDate, Crash> {
    let Value::String(text) = value else {
        return Err(Crash::new(
            "TypeError",
            "fromisoformat: argument must be str",
        ));
    };
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .filter(|_| text.len() == 10)
        .ok_or_else(|| Crash::new("ValueError", format!("Invalid isoformat string: {text:?}")))
}

/// Python の真偽の書き方（ログの `True`・`False`）。
fn python_bool(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

/// 起動時のテストの設定（`STARTUP_TEST_*`。名前と既定は Python の `webapp/app.py` と同じ。読み方は `read_env_bool`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartupTestConfig {
    /// `STARTUP_TEST_MODE`（既定 偽）。偽なら、ほかの旗が立っていても走らせない。
    pub mode: bool,
    /// `STARTUP_TEST_REQUIRE_DOCKER`（既定 真）。真なら、コンテナの中でだけ走らせる。
    pub require_docker: bool,
    /// `STARTUP_TEST_RUN_PUSH_ON_BOOT`（既定 偽）。本物の購読へテストの通知を送る。
    pub run_push_on_boot: bool,
    /// `STARTUP_TEST_RUN_MIDNIGHT_JOB_ON_BOOT`（既定 偽）。0 時の仕事を走らせる。
    pub run_midnight_job_on_boot: bool,
    /// `STARTUP_TEST_FORCE_SNAPSHOT_REFRESH`（既定 真）。0 時の仕事の取り込みと予測を強制にする。
    pub force_snapshot_refresh: bool,
}

impl StartupTestConfig {
    /// 環境変数の引き方から読む。
    pub fn from_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String> + Send + Sync + 'static,
    {
        let env = Env::from_fn(lookup);
        Self {
            mode: env.boolean("STARTUP_TEST_MODE", false),
            require_docker: env.boolean("STARTUP_TEST_REQUIRE_DOCKER", true),
            run_push_on_boot: env.boolean("STARTUP_TEST_RUN_PUSH_ON_BOOT", false),
            run_midnight_job_on_boot: env.boolean("STARTUP_TEST_RUN_MIDNIGHT_JOB_ON_BOOT", false),
            force_snapshot_refresh: env.boolean("STARTUP_TEST_FORCE_SNAPSHOT_REFRESH", true),
        }
    }

    /// このプロセスの環境変数から読む。
    pub fn from_process() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// 走らせてよいか（Python の `_startup_test_enabled`。警告のログもここで出す）。
    pub fn enabled(&self, in_container: impl Fn() -> bool) -> bool {
        if !self.mode {
            if self.run_midnight_job_on_boot || self.run_push_on_boot {
                warn!(
                    "起動テスト設定を検出したが STARTUP_TEST_MODE=false のため、起動テストは走らせない。"
                );
            }
            return false;
        }
        if self.require_docker && !in_container() {
            warn!("起動テストを走らせない: コンテナ外で STARTUP_TEST_REQUIRE_DOCKER=true");
            return false;
        }
        true
    }
}

/// コンテナの中か（Python の `_running_in_container`: `/.dockerenv` があるか、`/proc/1/cgroup` に docker・
/// containerd・kubepods のどれかが出てくるか）。それに加えて、`KUBERNETES_SERVICE_HOST` があればコンテナの中とみなす
/// （k3s〔containerd・cgroup v2〕の Pod は `/.dockerenv` が無く、`/proc/1/cgroup` も `0::/` だけなので、前の 2 つでは
/// 「コンテナの外」になる。k8s は全部の Pod にこの環境変数を入れる）。
pub fn running_in_container() -> bool {
    let kubernetes = std::env::var_os("KUBERNETES_SERVICE_HOST").is_some_and(|v| !v.is_empty());
    if kubernetes || Path::new("/.dockerenv").exists() {
        return true;
    }
    cgroup_says_container(std::fs::read("/proc/1/cgroup").ok().as_deref())
}

/// [`running_in_container`] の判断（k8s の環境変数・`/.dockerenv` の有無・`/proc/1/cgroup` の中身から）。
pub fn looks_like_container(kubernetes: bool, dockerenv: bool, cgroup: Option<&[u8]>) -> bool {
    kubernetes || dockerenv || cgroup_says_container(cgroup)
}

/// `/proc/1/cgroup` に docker・containerd・kubepods のどれかが出てくるか（読めなければ偽）。
fn cgroup_says_container(cgroup: Option<&[u8]>) -> bool {
    let Some(bytes) = cgroup else {
        return false;
    };
    // Python は errors="ignore"（読めないバイトは落とす）で読んでから小文字にする。
    let text = String::from_utf8_lossy(bytes)
        .replace('\u{fffd}', "")
        .to_lowercase();
    ["docker", "containerd", "kubepods"]
        .iter()
        .any(|word| text.contains(word))
}

/// コンテナの中かを調べる関数。
type ContainerProbe = Arc<dyn Fn() -> bool + Send + Sync>;

/// Web Push の日次の配信と起動時のテスト（W3-5 の [`PushJobs`] の実装）。
pub struct WebPushJobs {
    app: Arc<WebApp>,
    store: Arc<dyn DispatchStore>,
    sender: Arc<PushSender>,
    startup: StartupTestConfig,
    in_container: ContainerProbe,
}

impl std::fmt::Debug for WebPushJobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebPushJobs")
            .field("startup", &self.startup)
            .finish_non_exhaustive()
    }
}

impl WebPushJobs {
    /// 作る（最新の値段・時計・VAPID の鍵・配る時刻は `app` のもの。コンテナの中かは本物の調べ方）。
    pub fn new(
        app: Arc<WebApp>,
        store: Arc<dyn DispatchStore>,
        sender: Arc<PushSender>,
        startup: StartupTestConfig,
    ) -> Self {
        Self {
            app,
            store,
            sender,
            startup,
            in_container: Arc::new(running_in_container),
        }
    }

    /// コンテナの中かの調べ方を差し替える（テスト用）。
    pub fn with_container_probe(
        mut self,
        probe: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.in_container = Arc::new(probe);
        self
    }

    /// 日次の配信（Python の `dispatch_top_delta_notification`。モジュールの説明の 1〜6）。
    pub async fn dispatch(&self, enforce_schedule_time: bool) -> Result<(), Crash> {
        let push = self.app.push();
        if !push.vapid().is_enabled() {
            return Ok(());
        }
        if enforce_schedule_time {
            let now = self.app.clock().now().with_timezone(&jst());
            let settings = push.settings();
            if (now.hour(), now.minute()) < (settings.notify_hour_jst, settings.notify_minute_jst) {
                return Ok(());
            }
        }
        let latest = latest_prices(&self.app).await?;
        let Some(top) = pick_top_delta(&latest)? else {
            return Ok(());
        };
        let targets = self.store.subscriptions().await?;
        if targets.is_empty() {
            return Ok(());
        }
        let date_text = top.date_text();
        let snapshot_date = snapshot_day(&top.snapshot_date)?;
        let Some(dispatch_id) = self
            .store
            .claim_slot(NOTIFY_TOP_DELTA_TYPE, snapshot_date)
            .await?
        else {
            info!(
                "日次Push通知は別インスタンスで処理中/送信済みのためスキップ。snapshot={date_text}"
            );
            return Ok(());
        };
        // Python も枠を取ってから本文を作る（ここで落ちると枠は pending のまま残る。値段の桁では起きない）。
        let body = format!(
            "{}の前日差が最大: {} 円/g ({date_text})",
            top.metal.display_name,
            top.signed_delta()?
        );
        let payload = build_push_payload(DAILY_TITLE, &body, PUBLIC_ROOT);
        let (success, stale) = self.send_all(&targets, &payload).await;
        let detail = format!(
            "{}:{}:ok={success}:stale={}",
            top.metal.key,
            top.delta,
            stale.len()
        );
        if let Err(failure) = self.store.finish(dispatch_id, &stale, &detail).await {
            // Python: rollback → 枠を消して commit（それも落ちたら rollback して黙る）→ 例外をそのまま出す。
            if let Err(release) = self.store.release(dispatch_id).await {
                warn!(
                    "日次Push通知の枠を消せませんでした（枠は残ったまま、送信の失敗を返します）（{}: {}）",
                    release.kind, release.message
                );
            }
            return Err(failure);
        }
        info!(
            "日次Push通知を送信した。snapshot={date_text} success={success} stale_removed={}",
            stale.len()
        );
        Ok(())
    }

    /// 全部の購読へ順に送る（Python の `_send_push_to_subscriptions` の送るところ）。答えは（送れた数, 消す購読）。
    async fn send_all(&self, targets: &[Target], payload: &str) -> (usize, Vec<String>) {
        let vapid = self.app.push().vapid();
        let mut success = 0usize;
        let mut stale = Vec::new();
        for target in targets {
            let subscription = Subscription {
                endpoint: &target.endpoint,
                p256dh: &target.p256dh_key,
                auth: &target.auth_key,
            };
            let outcome = self.sender.send(vapid, subscription, payload).await;
            if outcome.ok() {
                success += 1;
            } else if outcome.remove() {
                stale.push(target.endpoint.clone());
            }
        }
        (success, stale)
    }

    /// 起動時のテスト（Python の `_run_startup_test_jobs`）。
    pub async fn run_startup_tests(&self, duties: &dyn Duties) {
        let config = self.startup;
        if !config.enabled(|| (self.in_container)()) {
            return;
        }
        info!(
            "起動テストモード有効: midnight_job={} push={} force_snapshot={}",
            python_bool(config.run_midnight_job_on_boot),
            python_bool(config.run_push_on_boot),
            python_bool(config.force_snapshot_refresh)
        );
        if config.run_midnight_job_on_boot {
            // Rust の 0 時の仕事は、失敗を中でログに残して終わる（Python の try/except の中身と同じ扱い）。
            duties
                .collect_daily_data(config.force_snapshot_refresh, config.force_snapshot_refresh)
                .await;
            info!("起動時テスト: 0時更新ジョブを即時実行した。");
        }
        if config.run_push_on_boot
            && let Err(failure) = self.startup_push().await
        {
            error!(
                "起動時テスト: Push通知の即時送信に失敗した（起動は続ける）。（{}: {}）",
                failure.kind, failure.message
            );
        }
    }

    /// 起動時のテストの通知（Python の `_dispatch_startup_test_push_notification`。枠を取らず、記録も残さない）。
    async fn startup_push(&self) -> Result<(), Crash> {
        if !self.app.push().vapid().is_enabled() {
            info!("起動時テストPushをスキップ: Push通知が未設定");
            return Ok(());
        }
        let latest = latest_prices(&self.app).await?;
        let Some(top) = pick_top_delta(&latest)? else {
            info!("起動時テストPushをスキップ: 送信対象データが未取得");
            return Ok(());
        };
        let targets = self.store.subscriptions().await?;
        if targets.is_empty() {
            info!("起動時テストPushをスキップ: 購読ユーザーが存在しない");
            return Ok(());
        }
        let date_text = top.date_text();
        let body = format!(
            "{} 変動テスト: {} 円/g ({date_text})",
            top.metal.display_name,
            top.signed_delta()?
        );
        let payload = build_push_payload(STARTUP_TITLE, &body, PUBLIC_ROOT);
        let (success, stale) = self.send_all(&targets, &payload).await;
        self.store.delete_subscriptions(&stale).await?;
        info!(
            "起動時テストPushを送信した。snapshot={date_text} success={success} stale_removed={}",
            stale.len()
        );
        Ok(())
    }
}

impl PushJobs for WebPushJobs {
    fn dispatch_top_delta(&self, enforce_schedule_time: bool) -> JobFuture<'_, ()> {
        Box::pin(async move {
            self.dispatch(enforce_schedule_time)
                .await
                .map_err(JobError::from)
        })
    }

    fn startup_tests<'a>(&'a self, duties: &'a dyn Duties) -> DutyFuture<'a, ()> {
        Box::pin(self.run_startup_tests(duties))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn d(text: &str) -> Decimal {
        Decimal::parse(text).unwrap()
    }

    /// 本文は json.dumps の既定の区切り（`", "`・`": "`）で、ASCII 以外はそのまま、鍵は title・body・url・tag の順。
    /// 配信の記録の種類（`daily_top_delta`）は、本番の DB に残っている記録と同じ値（Python の頃の
    /// `NOTIFY_TOP_DELTA_TYPE`）。
    #[test]
    fn payloads_are_dumped_like_python() {
        assert_eq!(NOTIFY_TOP_DELTA_TYPE, "daily_top_delta");
        assert_eq!(
            build_push_payload(
                DAILY_TITLE,
                "金の前日差が最大: -50.00 円/g (2026-11-27)",
                PUBLIC_ROOT
            ),
            concat!(
                r#"{"title": "本日の価格変動通知 (JST 11:00)", "#,
                r#""body": "金の前日差が最大: -50.00 円/g (2026-11-27)", "#,
                r#""url": "/", "tag": "metal-daily-delta"}"#
            )
        );
        assert_eq!(
            build_push_payload("a\"b", "c\nd", "/"),
            r#"{"title": "a\"b", "body": "c\nd", "url": "/", "tag": "metal-daily-delta"}"#
        );
    }

    /// 絶対値の比べ方（桁を落とさない）・符号（-0 は + 側）・.2f の偶数への丸め。
    #[test]
    fn deltas_are_compared_and_written_like_decimal() {
        assert_eq!(
            compare_magnitude(&d("-50.0000"), &d("49.9999")),
            Ordering::Greater
        );
        assert_eq!(compare_magnitude(&d("5.0000"), &d("-5")), Ordering::Equal);
        assert_eq!(compare_magnitude(&d("12.3"), &d("12.345")), Ordering::Less);
        assert_eq!(
            compare_magnitude(&d("0.0000"), &d("-0.0001")),
            Ordering::Less
        );
        assert_eq!(compare_magnitude(&d("0.0000"), &d("-0")), Ordering::Equal);
        assert_eq!(
            compare_magnitude(&d("12345678901234.5679"), &d("12345678901234.5678")),
            Ordering::Greater
        );
        assert_eq!(
            compare_magnitude(&d("1E+3"), &d("999.9999")),
            Ordering::Greater
        );
        let signed = |text: &str| {
            TopDelta {
                metal: &crate::metals::GOLD,
                delta: d(text),
                snapshot_date: json!("2026-11-27"),
            }
            .signed_delta()
            .unwrap()
        };
        assert_eq!(signed("-50.0000"), "-50.00");
        assert_eq!(signed("0.0000"), "+0.00");
        assert_eq!(signed("-0.0000"), "+-0.00");
        assert_eq!(signed("-0.0050"), "-0.00");
        assert_eq!(signed("12.3450"), "+12.34");
        assert_eq!(signed("12.3550"), "+12.36");
        assert!(is_negative(&d("-0.0001")));
        assert!(!is_negative(&d("-0.0000")));
    }

    /// いちばん大きい金属: 絶対値が最大・同じなら先の金属・日付か前日差の無い金属と空の項目は飛ばす。
    #[test]
    fn the_top_delta_is_picked_like_python() {
        let latest = json!({
            "gold": {"date": "2026-11-27", "price_per_gram": "1", "delta_from_previous": "5.0000"},
            "silver": {"date": null, "price_per_gram": "1", "delta_from_previous": "-900.0000"},
            "platinum": {"date": "2026-11-26", "price_per_gram": "1", "delta_from_previous": "-5.0000"},
        });
        let top = pick_top_delta(&latest).unwrap().unwrap();
        assert_eq!(top.metal.key, "gold");
        assert_eq!(top.delta.to_string(), "5.0000");
        let platinum = json!({
            "gold": {}, "silver": {"date": "2026-11-27", "delta_from_previous": null},
            "platinum": {"date": "2026-11-26", "delta_from_previous": "-0.0001"},
        });
        let top = pick_top_delta(&platinum).unwrap().unwrap();
        assert_eq!(
            (top.metal.key, top.date_text()),
            ("platinum", "2026-11-26".to_string())
        );
        assert_eq!(pick_top_delta(&json!({})).unwrap(), None);
        assert_eq!(
            pick_top_delta(&json!([])).unwrap_err().kind,
            "AttributeError"
        );
        assert_eq!(
            pick_top_delta(&json!({"gold": "x"})).unwrap_err().kind,
            "AttributeError"
        );
        assert_eq!(pick_top_delta(&json!({"gold": 0})).unwrap(), None);
        let broken = json!({"gold": {"date": "2026-11-27", "delta_from_previous": "abc"}});
        assert_eq!(
            pick_top_delta(&broken).unwrap_err().kind,
            "InvalidOperation"
        );
        assert_eq!(
            snapshot_day(&json!("2026-11-27")).unwrap().to_string(),
            "2026-11-27"
        );
        assert_eq!(
            snapshot_day(&json!("2026-1-27")).unwrap_err().kind,
            "ValueError"
        );
        assert_eq!(
            snapshot_day(&json!(20261127)).unwrap_err().kind,
            "TypeError"
        );
    }

    /// 起動時のテストの設定の既定（Python の頃の app.py と同じ値）と、走らせてよいかの決め方。
    #[test]
    fn startup_tests_follow_webapp() {
        let defaults = StartupTestConfig::from_lookup(|_| None);
        assert_eq!(
            defaults,
            StartupTestConfig {
                mode: false,
                require_docker: true,
                run_push_on_boot: false,
                run_midnight_job_on_boot: false,
                force_snapshot_refresh: true,
            }
        );
        assert!(!defaults.enabled(|| true));
        let on = StartupTestConfig {
            mode: true,
            ..defaults
        };
        assert!(!on.enabled(|| false));
        assert!(on.enabled(|| true));
        let anywhere = StartupTestConfig {
            require_docker: false,
            ..on
        };
        assert!(anywhere.enabled(|| false));
        let read = StartupTestConfig::from_lookup(|key| {
            matches!(
                key,
                "STARTUP_TEST_MODE" | "STARTUP_TEST_FORCE_SNAPSHOT_REFRESH"
            )
            .then(|| {
                if key == "STARTUP_TEST_MODE" {
                    "yes"
                } else {
                    "off"
                }
                .to_string()
            })
        });
        assert!(read.mode && !read.force_snapshot_refresh);
    }

    /// k3s（containerd・cgroup v2）の Pod は、`/.dockerenv` が無く `/proc/1/cgroup` も `0::/` だけ。
    /// `KUBERNETES_SERVICE_HOST` があればコンテナの中とみなすこと（無いと起動時のテストが「コンテナの外」で止まる）。
    #[test]
    fn kubernetes_pods_count_as_containers() {
        let cgroup_v2: &[u8] = b"0::/\n";
        assert!(!looks_like_container(false, false, Some(cgroup_v2)));
        assert!(looks_like_container(true, false, Some(cgroup_v2)));
        assert!(looks_like_container(true, false, None));
        assert!(looks_like_container(false, true, None));
        let kubepods: &[u8] = b"12:memory:/kubepods/besteffort/pod1\n";
        assert!(looks_like_container(false, false, Some(kubepods)));
        let docker: &[u8] = b"1:name=systemd:/DOCKER/abc\n";
        assert!(looks_like_container(false, false, Some(docker)));
        let host: &[u8] = b"0::/init.scope\n";
        assert!(!looks_like_container(false, false, Some(host)));
        assert!(!looks_like_container(false, false, None));
    }
}
