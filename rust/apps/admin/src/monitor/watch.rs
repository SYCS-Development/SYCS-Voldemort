//! 監視の巡回。Python の `webapp_admin/metrics.py` の `start_background_monitor`・`_monitor_loop` と、その中で呼ぶ
//! `_record_startup_downtime`・`_write_heartbeat`・`_record_threshold_alerts`・`_record_alert_with_cooldown`。
//!
//! - 起動のとき: 置き場を作り、前の心拍（`heartbeat.json` の `last_seen_epoch`）から今までの空白が
//!   `ADMIN_DOWNTIME_GRACE_SECONDS`（既定 120 秒）を超えていれば、停止（`downtime`）のインシデントを書く。それから心拍を書く
//! - `ADMIN_MONITOR_INTERVAL_SECONDS`（既定 30 秒・下限 5 秒）ごとに: ホストを測り（[`super::dashboard::collect`]）、
//!   心拍を書き、CPU・メモリ・TPS の割合がしきい値以上なら警告（`resource_alert`）のインシデントを書く。同じ種類は
//!   `ADMIN_MONITOR_ALERT_COOLDOWN_SECONDS`（既定 300 秒）あける
//! - 心拍は Python と同じファイル・同じ形（`json.dumps(…, ensure_ascii=False, indent=2)`。`.tmp` に書いてから
//!   入れ替える）。**Python と Rust を同時に動かさないこと**（巡回が二重になる。計画の 10.）
//!
//! ■ 受け渡しの DB（`sycs_runtime`）があるとき（[`crate::app::AdminApp::with_runtime`]。本番）
//!
//! - 巡回は担当（[`super::runtime::MONITOR_LEADER_KEY`] の advisory lock を取った台。[`sycs_core::leader`]）だけが回す。
//!   管理画面を何台並べても、心拍・止まっていた長さ・しきい値の警告は二重にならない。担当かどうかは巡回の間隔
//!   ごとに確かめる（[`Patrol::step`]。担当の台が止まれば、ほかの台が次の確かめで引き継ぐ）。DB に届かない間は、
//!   どの台も担当にならない（巡回は止まる。警告が出る）
//! - 担当になったとき（引き継ぎ・取り直しも）に「起動のときの処理」をする: 最初の取り込み（まだなら。
//!   [`super::runtime::RuntimeStore::import_files`]）→ 前の心拍（表。無い・読めなければファイル）からの空白が猶予を
//!   超えていれば停止を書く → 心拍。止まっていた長さは「どの台も巡回していなかった長さ」になる（引き継ぎは
//!   巡回の間隔のうちに済むので、猶予〔既定 120 秒〕を超えない）
//! - 心拍は表 `monitor_heartbeat` とファイルの両方に書く（表に書けなくても警告だけ。ファイルは古い版へ戻したときの
//!   読み先）
//!
//! ■ 古い台の心拍を消す
//!
//! 担当は巡回のたびに、Valkey の心拍（`hb:<アプリ>:<台>`）のうち、最後の報告から `METRICS_FORGET_AFTER_SECONDS`
//! （既定 3600 秒）より古く、同じアプリにもっと新しい心拍があるものを消す（[`forget_old_heartbeats`]。k8s で入れ
//! 替わった Pod・compose で作り直したコンテナ・前の版の台の無い鍵）。アプリのいちばん新しい心拍は残す（心拍に期限を
//! 付けないのと同じ理由。止まったアプリは消えずに `sycs_up` 0 で見える）。
//!
//! 受け渡しの DB が無いとき（テスト）は、いままでどおり、この台が担当を決めずに回す。
//!
//! Python は巡回をスレッドで回すが、Rust は tokio のタスクで回す（測るときの 0.1 秒も sleep で待つ）。1 回の失敗で
//! 巡回が止まらないのは Python と同じ（警告を残して次の回へ）。
//!
//! Python と違うところ: 心拍のファイルに `NaN` が書いてあると、Python は読んで（`nan` の停止を）書くが、Rust は読めない
//! ものとして飛ばす（Python も Rust も書かない値）。

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Map, Value, json};
use sycs_core::leader::{Gained, Leader, Note, Role};
use tracing::{debug, info, warn};

use crate::app::AdminApp;
use crate::metrics::{Incidents, NewIncident, iso};
use crate::monitor::Settings;
use crate::monitor::dashboard::{self, Meter, py_number};
use crate::monitor::prometheus;
use crate::monitor::pyfloat::{fixed, general};
use crate::monitor::runtime;
use crate::python;

/// 心拍のファイルの名前。
pub const HEARTBEAT_FILE: &str = "heartbeat.json";

/// 心拍の中身（`_write_heartbeat`。字下げ 2 の JSON。最後に改行は付けない）。
pub fn heartbeat_text(now: f64, started_at: f64, pid: u32) -> String {
    let fields = [
        ("last_seen_epoch", json!(now)),
        ("last_seen_at", json!(iso(now))),
        ("pid", json!(pid)),
        ("app_started_epoch", json!(started_at)),
        ("app_started_at", json!(iso(started_at))),
    ];
    let lines: Vec<String> = fields
        .iter()
        .map(|(key, value)| {
            format!(
                "  {}: {}",
                python::dumps(&json!(key), python::COMPACT),
                python::dumps(value, python::COMPACT)
            )
        })
        .collect();
    format!("{{\n{}\n}}", lines.join(",\n"))
}

/// 心拍を書く（`_write_json`。置き場を作り、`heartbeat.json.tmp` に書いてから入れ替える）。
pub fn write_heartbeat(dir: &Path, now: f64, started_at: f64, pid: u32) -> std::io::Result<()> {
    write_heartbeat_text(dir, &heartbeat_text(now, started_at, pid))
}

/// [`write_heartbeat`] の、中身を作ったあと。
fn write_heartbeat_text(dir: &Path, body: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(HEARTBEAT_FILE);
    let tmp = dir.join(format!("{HEARTBEAT_FILE}.tmp"));
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)
}

/// 前の心拍の `last_seen_epoch`（`_read_json` と `_record_startup_downtime` の頭）。
///
/// 無い・読めない・JSON でない・辞書でない・数でない（真偽は数に入る）なら `Ok(None)`。UTF-8 でなければ、Python と
/// 同じく例外（`Err`。起動のときの処理がそこで止まり、心拍もその回は書かない）。
pub fn last_seen(dir: &Path) -> Result<Option<f64>, String> {
    let Ok(bytes) = std::fs::read(dir.join(HEARTBEAT_FILE)) else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes)
        .map_err(|e| format!("UnicodeDecodeError: 心拍のファイルが UTF-8 ではありません（{e}）"))?;
    Ok(last_seen_of(&text))
}

/// [`last_seen`] の、心拍の文字（ファイルの中身。表 `monitor_heartbeat` の `body` も同じ文字）から先。
pub fn last_seen_of(text: &str) -> Option<f64> {
    let Ok(Value::Object(heartbeat)) = serde_json::from_str::<Value>(text) else {
        return None;
    };
    heartbeat.get("last_seen_epoch").and_then(py_number)
}

/// `_record_startup_downtime`（前の心拍からの空白が猶予を超えていれば、停止のインシデントを書く）。
pub fn record_startup_downtime(
    incidents: &Incidents,
    dir: &Path,
    now: f64,
    grace: f64,
) -> Result<(), String> {
    record_downtime(incidents, last_seen(dir)?, now, grace);
    Ok(())
}

/// [`record_startup_downtime`] の、前の心拍を読んだあと（無ければ何もしない）。
pub fn record_downtime(incidents: &Incidents, last_seen: Option<f64>, now: f64, grace: f64) {
    let Some(last_seen) = last_seen else {
        return;
    };
    let downtime = now - last_seen;
    if downtime <= grace {
        return;
    }
    let mut metadata = Map::new();
    metadata.insert("grace_seconds".to_string(), json!(grace));
    metadata.insert("source".to_string(), json!("startup_heartbeat_gap"));
    incidents.record(NewIncident {
        kind: "downtime".to_string(),
        severity: "critical".to_string(),
        title: "管理UIダウンタイム".to_string(),
        message: "前回 heartbeat から復帰までの空白をダウンタイムとして記録しました。".to_string(),
        metadata,
        start_epoch: Some(last_seen),
        end_epoch: Some(now),
        duration_seconds: Some(downtime),
    });
}

/// しきい値の警告の、最後に書いた時刻（`_LAST_ALERT_AT`。種類ごと）。
#[derive(Debug, Default)]
pub struct Alerts {
    last: Mutex<HashMap<String, f64>>,
}

impl Alerts {
    /// `_record_threshold_alerts`（CPU・メモリ・TPS の順に、割合がしきい値以上なら、間をあけて警告を書く）。
    pub fn record(
        &self,
        incidents: &Incidents,
        meters: [(&str, &Meter); 3],
        settings: &Settings,
        now: f64,
    ) {
        let thresholds = [
            settings.cpu_alert_percent,
            settings.memory_alert_percent,
            settings.tps_alert_percent,
        ];
        for ((key, meter), threshold) in meters.into_iter().zip(thresholds) {
            let percent = meter.percent;
            if percent < threshold {
                continue;
            }
            let mut metadata = Map::new();
            metadata.insert("metric".to_string(), json!(key));
            metadata.insert("percent".to_string(), json!(percent));
            metadata.insert("threshold".to_string(), json!(threshold));
            metadata.insert("detail".to_string(), json!(meter.detail));
            self.record_with_cooldown(
                incidents,
                &format!("threshold:{key}"),
                settings.alert_cooldown_seconds,
                now,
                NewIncident {
                    kind: "resource_alert".to_string(),
                    severity: "warning".to_string(),
                    title: format!("{} 使用率アラート", meter.label),
                    message: format!(
                        "{}% がしきい値 {}% を超えました。",
                        fixed(percent, 1),
                        general(threshold)
                    ),
                    metadata,
                    ..NewIncident::default()
                },
            );
        }
    }

    /// `_record_alert_with_cooldown`（前に書いてから `cooldown` 秒たっていなければ書かない。初めては 0 から数える）。
    fn record_with_cooldown(
        &self,
        incidents: &Incidents,
        key: &str,
        cooldown: f64,
        now: f64,
        incident: NewIncident,
    ) {
        {
            let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
            let last_at = last.get(key).copied().unwrap_or(0.0);
            if now - last_at < cooldown {
                return;
            }
            last.insert(key.to_string(), now);
        }
        incidents.record(incident);
    }
}

/// 心拍を書く（表があれば表にも。表に書けなくても警告だけ）。ファイルに書けなければ失敗（理由の文）。
async fn beat(app: &AdminApp) -> Result<(), String> {
    let monitor = app.monitor();
    let body = heartbeat_text(monitor.now(), monitor.started_at(), std::process::id());
    if let Some(store) = app.runtime() {
        match tokio::time::timeout(runtime::WRITE_TIMEOUT, store.write_heartbeat(&body)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                warn!("心拍を受け渡しの DB に書けませんでした（ファイルには書きます）: {e}")
            }
            Err(_) => warn!(
                "心拍を受け渡しの DB に書くのに時間がかかりすぎました（ファイルには書きます）"
            ),
        }
    }
    write_heartbeat_text(&app.config().monitor_dir, &body).map_err(|e| e.to_string())
}

/// 1 回分の巡回（`_monitor_loop` の中身。測る → 心拍 → しきい値）。失敗は理由の文。
pub async fn tick(app: &AdminApp) -> Result<(), String> {
    let metrics = dashboard::collect(app)
        .await
        .map_err(|crash| format!("{}: {}", crash.kind, crash.message))?;
    beat(app).await?;
    let monitor = app.monitor();
    monitor.alerts().record(
        app.metrics().incidents(),
        [
            ("cpu", &metrics.cpu),
            ("memory", &metrics.memory),
            ("tps", &metrics.tps),
        ],
        monitor.settings(),
        monitor.now(),
    );
    Ok(())
}

/// 古い台の心拍を消す（[`prometheus::forgettable_heartbeats`]。担当だけが呼ぶ）。Valkey を読めない・消せないときは
/// 何もしない（次の巡回でまた試す）。
pub async fn forget_old_heartbeats(app: &AdminApp) {
    let monitor = app.monitor();
    let scan = monitor.store().scan().await;
    if !scan.available {
        return;
    }
    let forget_after = monitor.settings().forget_after_seconds;
    let stale = prometheus::forgettable_heartbeats(&scan, monitor.now(), forget_after);
    if stale.is_empty() {
        return;
    }
    match monitor.store().forget(&stale).await {
        Ok(removed) => {
            // 台の ID（Pod の名前など）は毎回違うので並べない。app ごとの数にまとめる（hb:<app>:<台>）。
            let mut per_app = std::collections::BTreeMap::<&str, usize>::new();
            for key in &stale {
                let app = key
                    .strip_prefix("hb:")
                    .and_then(|rest| rest.split(':').next())
                    .unwrap_or("?");
                *per_app.entry(app).or_default() += 1;
            }
            let apps: Vec<String> = per_app
                .iter()
                .map(|(app, n)| format!("{app}×{n}"))
                .collect();
            info!(
                "{forget_after:.0} 秒より古い台の心拍を {removed} 件消しました（{}）",
                apps.join("・")
            );
        }
        Err(e) => warn!("古い台の心拍を消せませんでした（次の巡回でまた試します）: {e}"),
    }
}

/// 最初の取り込み（受け渡しの DB が無ければ何もしない）。済んだ（または、もう済んでいた）か。
pub async fn import(app: &AdminApp) -> bool {
    let Some(store) = app.runtime() else {
        return true;
    };
    let imported = store.import_files(
        &app.config().monitor_dir,
        &app.monitor().settings().backup_status_file,
    );
    match tokio::time::timeout(runtime::IMPORT_TIMEOUT, imported).await {
        Ok(Ok(done)) => {
            for item in done {
                info!("監視の控えのファイルを受け渡しの DB へ取り込みました: {item}");
            }
            true
        }
        Ok(Err(e)) => {
            warn!(
                "監視の控えのファイルを受け渡しの DB へ取り込めませんでした（次の巡回でまた試します）: {e}"
            );
            false
        }
        Err(_) => {
            warn!(
                "監視の控えのファイルの取り込みに時間がかかりすぎました（次の巡回でまた試します）"
            );
            false
        }
    }
}

/// 起動のとき（担当になったとき）の処理（置き場を作る → 停止の記録 → 心拍）。`start_background_monitor` と
/// `_monitor_loop` の頭。前の心拍は、表にあれば表、無い・読めなければファイル。
pub async fn startup(app: &AdminApp) {
    let dir = &app.config().monitor_dir;
    if let Err(e) = std::fs::create_dir_all(dir) {
        warn!(
            "監視の置き場を作れません（心拍のファイルは書けないまま続けます） {}: {e}",
            dir.display()
        );
    }
    let monitor = app.monitor();
    let started = match runtime::last_seen(app.runtime(), dir).await {
        Ok(last_seen) => {
            record_downtime(
                app.metrics().incidents(),
                last_seen,
                monitor.now(),
                monitor.settings().downtime_grace_seconds,
            );
            beat(app).await
        }
        Err(e) => Err(e),
    };
    if let Err(e) = started {
        warn!("監視の起動の処理に失敗しました（巡回は続けます）: {e}");
    }
}

/// 巡回の担当かどうか（[`Role`]。担当になったら「起動のときの処理」から始める）。
#[derive(Debug, Default)]
struct Duty {
    /// 担当（巡回を回す）。
    active: bool,
    /// 担当になったばかり（次の [`Patrol::step`] で起動のときの処理をする）。
    starting: bool,
}

impl Role for Duty {
    fn on_acquired(&mut self, gained: Gained) {
        self.active = true;
        self.starting = true;
        info!(
            "監視の巡回の担当{}。",
            match gained {
                Gained::Regained => "を取り直した",
                Gained::TookOver => "になった",
            }
        );
    }

    fn on_lost(&mut self) {
        warn!("監視の巡回の担当のロックを持つ DB 接続が切れていた。巡回を止めて取り直す。");
        self.active = false;
        self.starting = false;
    }

    fn on_note(&mut self, note: Note<'_>) {
        match note {
            Note::AcquireFailed(e) => warn!(
                "監視の巡回の担当のロックを取りに行けなかった（受け渡しの DB に届かない間は、どの台も巡回しない）: {e}"
            ),
            Note::TakenByOther => {
                info!("監視の巡回の担当は他の台が持っている。この台は巡回しない。")
            }
            Note::CloseFailed(e) => debug!("切れたロック用接続を捨てるときに失敗した（{e}）"),
            Note::CloseTimedOut => debug!("切れたロック用接続を捨てるのに時間がかかりすぎた"),
            Note::UnlockFailed(e) => warn!(
                "監視の巡回の担当のロックを外せなかった（接続を閉じるので、ロックは Postgres 側で外れる）: {e}"
            ),
            Note::AlreadyGone(e) => info!(
                "監視の巡回の担当のロックを持つ接続は既に切れていた（ロックは Postgres 側で外れている）。（{e}）"
            ),
        }
    }
}

/// 監視の巡回（担当の決め方と、最初の取り込みが済んだか）。[`spawn`] が間隔ごとに [`Patrol::step`] を呼ぶ。
#[derive(Debug)]
pub struct Patrol {
    leader: Option<Leader>,
    duty: Duty,
    import_pending: bool,
}

impl Patrol {
    /// 作る。受け渡しの DB があれば、担当を取りに行く形（まだ担当ではない）。無ければ、この台が担当。
    pub fn new(app: &AdminApp) -> Self {
        let leader = app
            .runtime()
            .map(|store| Leader::new(store.pool().clone(), store.leader_key()));
        let alone = leader.is_none();
        Self {
            leader,
            duty: Duty {
                active: alone,
                starting: alone,
            },
            import_pending: true,
        }
    }

    /// この台が巡回の担当か。
    pub fn is_active(&self) -> bool {
        self.duty.active
    }

    /// 1 回分（担当かを確かめ、担当なら、なったばかりのときは起動のときの処理、そうでなければ 1 回分の巡回）。
    pub async fn step(&mut self, app: &AdminApp) {
        if let Some(leader) = self.leader.as_mut() {
            leader.check(&mut self.duty).await;
        }
        if !self.duty.active {
            return;
        }
        if std::mem::take(&mut self.duty.starting) {
            self.import_pending = !import(app).await;
            startup(app).await;
            return;
        }
        if self.import_pending {
            self.import_pending = !import(app).await;
        }
        if let Err(e) = tick(app).await {
            warn!("監視の巡回の 1 回に失敗しました（次の回で続けます）: {e}");
        }
        forget_old_heartbeats(app).await;
    }

    /// 担当を降りる（ロックを外す。持っていなければ何もしない）。
    pub async fn release(&mut self) {
        if let Some(leader) = self.leader.as_mut() {
            leader.release(&mut self.duty).await;
            self.duty.active = false;
            self.duty.starting = false;
        }
    }
}

/// 監視の巡回を始める（間隔ごとに [`Patrol::step`]。最初の 1 回はすぐ）。止めるのはプロセスの終わり（ロックは
/// 接続が切れたときに Postgres が外す）。
pub fn spawn(app: Arc<AdminApp>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // 大きすぎる間隔は「ずっと待つ」にする（Python は time.sleep が OverflowError になって巡回が止まる）。
        let interval = Duration::try_from_secs_f64(app.monitor().settings().interval_seconds)
            .unwrap_or(Duration::MAX);
        let mut patrol = Patrol::new(&app);
        loop {
            patrol.step(&app).await;
            tokio::time::sleep(interval).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 心拍の形が Python の json.dumps(indent=2) と同じこと。
    #[test]
    fn the_heartbeat_is_written_like_python() {
        assert_eq!(
            heartbeat_text(1_798_761_600.25, 1_798_760_000.0, 42),
            "{\n  \"last_seen_epoch\": 1798761600.25,\n  \"last_seen_at\": \"2027-01-01T00:00:00.250000+00:00\",\n  \
             \"pid\": 42,\n  \"app_started_epoch\": 1798760000.0,\n  \"app_started_at\": \"2026-12-31T23:33:20+00:00\"\n}"
        );
        let dir = tempfile::tempdir().unwrap();
        write_heartbeat(&dir.path().join("a/b"), 2.5, 1.0, 7).unwrap();
        assert_eq!(last_seen(&dir.path().join("a/b")).unwrap(), Some(2.5));
        assert!(!dir.path().join("a/b/heartbeat.json.tmp").exists());
        assert_eq!(last_seen(dir.path()).unwrap(), None);
    }
}
