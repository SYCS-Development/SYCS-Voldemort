//! 定期の仕事の時計。Python の Web が使う APScheduler 3.11.3（`requirements.txt` にあった版。`AsyncIOScheduler`・
//! `CronTrigger`・`IntervalTrigger`・`Job._get_run_times`・`run_coroutine_job`）のうち、Web が使うところの写し。
//! 計画の 1.1 と 5.1・6.3（時刻）。突き合わせは基準 `scheduler`（本物の APScheduler の答え）。
//!
//! - [`CronTrigger`]: `CronTrigger(hour=…, minute=…, timezone=JST)`。時と分の式（`6,12,18`・`*/6`・`9-17/4` など。
//!   APScheduler の `AllExpression` と `RangeExpression`）を読み、秒は 0（分まで書くと、それより細かい欄は既定の
//!   最小になる）。次の時刻は「始まり（前の時刻の 1 マイクロ秒あと、か今）を秒に切り上げた時刻」以後で、式に合う
//!   いちばん早い時刻
//! - [`IntervalTrigger`]: `IntervalTrigger(minutes=…, timezone=JST)`。最初は「作った時刻 + 間隔」、あとは前の時刻の
//!   UNIX 時刻（小数）に間隔の秒を足す（Python と同じ小数の足し算と、`datetime.fromtimestamp` の丸め）
//! - [`run_times`]・[`missed`]: 起きたときに走らせる時刻（`Job._get_run_times`。まとめるなら最後の 1 つだけ）と、
//!   猶予（`misfire_grace_time`）を過ぎたか（走らせ始めた時刻 − 予定の時刻 > 猶予）
//! - [`Scheduler`]: 動かす部分（`AsyncIOScheduler` と `AsyncIOExecutor`）。始めたときに各仕事の次の時刻を決め、
//!   いちばん早い時刻まで眠り、起きたら来ている仕事を走らせる。同じ仕事が走っている間は次を走らせない
//!   （`max_instances`）。止めるときは走っている仕事も止める（`shutdown(wait=False)` で `AsyncIOExecutor` が
//!   未完了の future を cancel するのと同じ）
//!
//! 時刻は JST（+09:00。`Asia/Tokyo` は 1951 年から夏時間が無い）で、マイクロ秒まで持つ（Python の `datetime` と
//! 同じ細かさ。時計の時刻はマイクロ秒で切り捨てる）。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{
    DateTime, Datelike, FixedOffset, NaiveDate, NaiveTime, TimeDelta, TimeZone, Timelike,
};
use tokio::task::{JoinHandle, JoinSet};
use tracing::{error, info, warn};

use crate::clock::{Clock, jst};

/// JST の時刻（マイクロ秒まで）。
pub type Jst = DateTime<FixedOffset>;

/// APScheduler の `MAX_VALUES["year"]`（これより先の時刻は無い）。
const MAX_YEAR: i32 = 9999;

/// マイクロ秒より細かいところを落とす（Python の `datetime` はマイクロ秒まで）。
pub fn truncate_micros(time: Jst) -> Jst {
    let nanos = time.nanosecond();
    time.with_nanosecond(nanos - nanos % 1_000).unwrap_or(time)
}

/// いまの JST（マイクロ秒まで。Python の `datetime.now(JST)`）。
pub fn now_jst(clock: &dyn Clock) -> Jst {
    truncate_micros(clock.now().with_timezone(&jst()))
}

/// Python の `datetime.isoformat()`（マイクロ秒が 0 でなければ `.ffffff` を付ける）。
pub fn isoformat(time: &Jst) -> String {
    let micros = time.nanosecond() / 1_000;
    let fraction = if micros > 0 {
        format!(".{micros:06}")
    } else {
        String::new()
    };
    format!(
        "{}{fraction}{}",
        time.format("%Y-%m-%dT%H:%M:%S"),
        time.format("%:z")
    )
}

/// 秒に切り上げる（APScheduler の `datetime_ceil`）。
fn ceil_second(time: Jst) -> Jst {
    let micros = time.nanosecond() / 1_000;
    if micros == 0 {
        return time;
    }
    time + TimeDelta::seconds(1) - TimeDelta::microseconds(i64::from(micros))
}

/// 1970 年からのマイクロ秒。
fn epoch_micros(time: &Jst) -> i64 {
    time.timestamp() * 1_000_000 + i64::from(time.timestamp_subsec_micros())
}

/// Python の `datetime.timestamp()`（マイクロ秒の整数を 10^6 で割った、正しく丸めた小数）。
pub fn timestamp(time: &Jst) -> f64 {
    epoch_micros(time) as f64 / 1e6
}

/// Python の `datetime.fromtimestamp(t, tz=JST)`（整数部と小数部に分け、小数部をマイクロ秒へ偶数への丸め。
/// CPython の `_PyTime_ObjectToTimeval(…, _PyTime_ROUND_HALF_EVEN)`）。
pub fn from_timestamp(value: f64) -> Option<Jst> {
    if !value.is_finite() {
        return None;
    }
    let mut whole = value.trunc();
    let mut micros = ((value - whole) * 1e6).round_ties_even();
    if micros >= 1e6 {
        micros -= 1e6;
        whole += 1.0;
    } else if micros < 0.0 {
        micros += 1e6;
        whole -= 1.0;
    }
    let seconds = whole as i64;
    let nanos = (micros as u32) * 1_000;
    DateTime::from_timestamp(seconds, nanos).map(|time| time.with_timezone(&jst()))
}

/// cron の式が読めない（Python の `ValueError` の文と同じ）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronError(pub String);

impl std::fmt::Display for CronError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CronError {}

/// 1 つの欄（時・分）の式を読み、合う値の表にする（APScheduler の `BaseField.compile_expressions`）。
///
/// 式は `,` で分け（`SEPARATOR = " *, *"`。`,` のまわりの空白だけを落とす）、1 つずつ `*`・`*/刻み`（`AllExpression`）か
/// `始め`・`始め-終わり`・`始め/刻み`・`始め-終わり/刻み`（`RangeExpression`）として読む。数字は ASCII だけ
/// （Python の `\d` は全角の数字も読む。設定に書かない形なので写していない）。
fn parse_field(name: &str, exprs: &str, min: i64, max: i64) -> Result<Vec<bool>, CronError> {
    let mut allowed = vec![false; usize::try_from(max + 1).unwrap_or(0)];
    let text = sycs_web::proxy::python_strip(exprs);
    for expr in text.split(',').map(|piece| piece.trim_matches(' ')) {
        let (first, last, step) = compile_expression(name, expr, min, max)?;
        let low = first.unwrap_or(min).max(min);
        let high = last.map_or(max, |last| last.min(max));
        let mut value = low;
        while value <= high {
            if let Some(slot) = usize::try_from(value)
                .ok()
                .and_then(|at| allowed.get_mut(at))
            {
                *slot = true;
            }
            value += step.unwrap_or(1);
        }
    }
    Ok(allowed)
}

/// `\d+`（ASCII の数字だけ）。
fn digits(text: &str) -> Option<i64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// 式 1 つを読んだもの（始め・終わり・刻み。`*` は始めも終わりも無し）。
type ExpressionBounds = (Option<i64>, Option<i64>, Option<i64>);

/// 1 つの式を読む（`(始め, 終わり, 刻み)`。`*` は始めも終わりも無し）。誤りの文は APScheduler と同じ。
fn compile_expression(
    name: &str,
    expr: &str,
    min: i64,
    max: i64,
) -> Result<ExpressionBounds, CronError> {
    let invalid =
        |reason: String| CronError(format!("Error validating expression '{expr}': {reason}"));
    let step_too_big = |step: i64, range: i64| {
        invalid(format!(
            "the step value ({step}) is higher than the total range of the expression ({range})"
        ))
    };
    let (body, step_text) = match expr.split_once('/') {
        Some((body, step)) => (body, Some(step)),
        None => (expr, None),
    };
    let step = match step_text {
        None => None,
        Some(text) => Some(digits(text).ok_or_else(|| unrecognized(name, expr))?),
    };
    if body == "*" {
        // AllExpression
        if step == Some(0) {
            return Err(CronError("Increment must be higher than 0".into()));
        }
        if let Some(step) = step
            && step > max - min
        {
            return Err(step_too_big(step, max - min));
        }
        return Ok((None, None, step));
    }
    // RangeExpression
    let (first, last) = match body.split_once('-') {
        Some((first, last)) => (
            digits(first).ok_or_else(|| unrecognized(name, expr))?,
            Some(digits(last).ok_or_else(|| unrecognized(name, expr))?),
        ),
        None => (digits(body).ok_or_else(|| unrecognized(name, expr))?, None),
    };
    if step == Some(0) {
        return Err(CronError("Increment must be higher than 0".into()));
    }
    let last = if last.is_none() && step.is_none() {
        Some(first)
    } else {
        last
    };
    if let Some(last) = last
        && first > last
    {
        return Err(CronError(
            "The minimum value in a range must not be higher than the maximum".into(),
        ));
    }
    if let Some(step) = step
        && step > max - min
    {
        return Err(step_too_big(step, max - min));
    }
    if first < min {
        return Err(invalid(format!(
            "the first value ({first}) is lower than the minimum value ({min})"
        )));
    }
    if let Some(last) = last
        && last > max
    {
        return Err(invalid(format!(
            "the last value ({last}) is higher than the maximum value ({max})"
        )));
    }
    // Python: `(self.last or MAX_VALUES[field_name]) - self.first`（終わりが 0 なら最大として数える）。
    let range = last.filter(|last| *last != 0).unwrap_or(max) - first;
    if let Some(step) = step
        && step > range
    {
        return Err(step_too_big(step, range));
    }
    Ok((Some(first), last, step))
}

/// 読めない式の文（`Unrecognized expression "…" for field "…"`）。
fn unrecognized(name: &str, expr: &str) -> CronError {
    CronError(format!(
        "Unrecognized expression \"{expr}\" for field \"{name}\""
    ))
}

/// `CronTrigger(hour=…, minute=…, timezone=JST)`（年・月・日・曜日は `*`、秒は 0）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronTrigger {
    hours: Vec<bool>,
    minutes: Vec<bool>,
}

impl CronTrigger {
    /// 時と分の式から作る（どちらも APScheduler が読む式。時の誤りが先）。
    pub fn new(hour: &str, minute: &str) -> Result<Self, CronError> {
        let hours = parse_field("hour", hour, 0, 23)?;
        let minutes = parse_field("minute", minute, 0, 59)?;
        Ok(Self { hours, minutes })
    }

    /// その日の、`from`（時・分・秒）以後でいちばん早い合う時刻。
    fn first_in_day(&self, from: (u32, u32, u32)) -> Option<(u32, u32)> {
        let (hour0, minute0, second0) = from;
        for hour in hour0..24 {
            if !self.hours.get(hour as usize).copied().unwrap_or(false) {
                continue;
            }
            let start = if hour == hour0 { minute0 } else { 0 };
            for minute in start..60 {
                if !self.minutes.get(minute as usize).copied().unwrap_or(false) {
                    continue;
                }
                // 秒は 0 だけ。始まりの時と分のときは、始まりの秒が 0 でなければ合わない。
                if hour == hour0 && minute == minute0 && second0 > 0 {
                    continue;
                }
                return Some((hour, minute));
            }
        }
        None
    }

    /// 次の時刻（APScheduler の `CronTrigger.get_next_fire_time(previous_fire_time, now)`）。
    pub fn next_fire_time(&self, previous: Option<Jst>, now: Jst) -> Option<Jst> {
        let start = match previous {
            Some(previous) => {
                let start = now.min(previous + TimeDelta::microseconds(1));
                if start == previous {
                    start + TimeDelta::microseconds(1)
                } else {
                    start
                }
            }
            None => now,
        };
        let local = ceil_second(start).with_timezone(&jst()).naive_local();
        let mut day: NaiveDate = local.date();
        let mut from = (local.hour(), local.minute(), local.second());
        // どの日も同じ時と分に合うので、始まりの日と次の日を見れば足りる。
        for _ in 0..2 {
            if let Some((hour, minute)) = self.first_in_day(from) {
                if day.year() > MAX_YEAR {
                    return None;
                }
                let time = NaiveTime::from_hms_opt(hour, minute, 0)?;
                return jst().from_local_datetime(&day.and_time(time)).single();
            }
            day = day.succ_opt()?;
            from = (0, 0, 0);
        }
        None
    }
}

/// `IntervalTrigger(minutes=…, timezone=JST)`。
#[derive(Clone, Debug, PartialEq)]
pub struct IntervalTrigger {
    /// 間隔の秒（Python の `interval.total_seconds()`。0 なら 1 秒にしてから）。
    length: f64,
    /// 最初の時刻（作った時刻 + 間隔。Python の `start_date`）。
    start_date: Jst,
}

impl IntervalTrigger {
    /// 間隔と、作った時刻（Python は `datetime.now(JST)`）から作る。
    pub fn new(interval: TimeDelta, created: Jst) -> Self {
        let interval = if interval.is_zero() {
            TimeDelta::seconds(1)
        } else {
            interval
        };
        let micros = interval.num_microseconds().unwrap_or(i64::MAX);
        Self {
            length: micros as f64 / 1e6,
            start_date: truncate_micros(created) + interval,
        }
    }

    /// `IntervalTrigger(minutes=minutes)`。
    pub fn minutes(minutes: i64, created: Jst) -> Self {
        Self::new(TimeDelta::minutes(minutes), created)
    }

    /// 最初の時刻（Python の `start_date`）。
    pub fn start_date(&self) -> Jst {
        self.start_date
    }

    /// 次の時刻（APScheduler の `IntervalTrigger.get_next_fire_time(previous_fire_time, now)`）。
    pub fn next_fire_time(&self, previous: Option<Jst>, now: Jst) -> Option<Jst> {
        let next = match previous {
            Some(previous) => timestamp(&previous) + self.length,
            None if self.start_date > now => timestamp(&self.start_date),
            None => {
                let elapsed = timestamp(&now) - timestamp(&self.start_date);
                let count = (elapsed / self.length).ceil();
                timestamp(&self.start_date) + self.length * count
            }
        };
        from_timestamp(next)
    }
}

/// 仕事の時刻の決め方。
#[derive(Clone, Debug, PartialEq)]
pub enum Trigger {
    /// 決まった時と分。
    Cron(CronTrigger),
    /// 決まった間隔。
    Interval(IntervalTrigger),
}

impl Trigger {
    /// 次の時刻（`get_next_fire_time`）。
    pub fn next_fire_time(&self, previous: Option<Jst>, now: Jst) -> Option<Jst> {
        match self {
            Self::Cron(trigger) => trigger.next_fire_time(previous, now),
            Self::Interval(trigger) => trigger.next_fire_time(previous, now),
        }
    }

    /// APScheduler の型の名前（基準の表の `trigger`）。
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Cron(_) => "CronTrigger",
            Self::Interval(_) => "IntervalTrigger",
        }
    }
}

/// 予定の時刻のうち、`now` までに来ているもの（APScheduler の `Job._get_run_times`。予定から順に、次の時刻を
/// 求めては足す）。
pub fn run_times(trigger: &Trigger, next_run_time: Option<Jst>, now: Jst) -> Vec<Jst> {
    let mut times = Vec::new();
    let mut next = next_run_time;
    while let Some(at) = next {
        if at > now {
            break;
        }
        times.push(at);
        next = trigger.next_fire_time(Some(at), now);
    }
    times
}

/// まとめる（`coalesce`）なら最後の 1 つだけ（APScheduler の `_process_jobs` の `run_times[-1:]`）。
pub fn coalesced(mut times: Vec<Jst>, coalesce: bool) -> Vec<Jst> {
    if coalesce && times.len() > 1 {
        times.drain(..times.len() - 1);
    }
    times
}

/// 猶予を過ぎたか（APScheduler の `run_coroutine_job`。走らせ始めた時刻 − 予定の時刻 > 猶予の秒）。
pub fn missed(run_time: Jst, started: Jst, grace_seconds: i64) -> bool {
    started - run_time > TimeDelta::seconds(grace_seconds)
}

/// 仕事 1 回ぶんの future。
pub type RunFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
/// 仕事の中身（呼ぶたびに新しい future）。
pub type JobFn = Arc<dyn Fn() -> RunFuture + Send + Sync>;

/// 定期の仕事 1 本（APScheduler の `add_job` の引数のうち、Web が使うもの）。
pub struct JobSpec {
    /// 名前（`id`。ログに出す）。
    pub id: String,
    /// 時刻の決め方。
    pub trigger: Trigger,
    /// 遅れてもよい秒（`misfire_grace_time`）。
    pub misfire_grace_seconds: i64,
    /// 溜まった回をまとめて 1 回にするか（`coalesce`）。
    pub coalesce: bool,
    /// 同時に走らせてよい数（`max_instances`）。
    pub max_instances: usize,
    /// 中身。
    pub run: JobFn,
}

impl std::fmt::Debug for JobSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobSpec")
            .field("id", &self.id)
            .field("trigger", &self.trigger)
            .field("misfire_grace_seconds", &self.misfire_grace_seconds)
            .field("coalesce", &self.coalesce)
            .field("max_instances", &self.max_instances)
            .finish_non_exhaustive()
    }
}

/// 走っている数を、終わったとき（止められたときも）に 1 つ減らす。
struct Running(Arc<AtomicUsize>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 仕事 1 本の、動かしている間の状態。
struct Slot {
    spec: JobSpec,
    next: Option<Jst>,
    running: Arc<AtomicUsize>,
}

/// 動いているスケジューラ。落とすと（[`Scheduler::shutdown`] でも）、走っている仕事ごと止まる。
#[derive(Debug)]
pub struct Scheduler {
    task: JoinHandle<()>,
}

impl Scheduler {
    /// 仕事を登録して動かす（`AsyncIOScheduler.start()`。各仕事の次の時刻は、いまから決める）。
    pub fn start(jobs: Vec<JobSpec>, clock: Arc<dyn Clock>) -> Self {
        Self {
            task: tokio::spawn(run_loop(jobs, clock)),
        }
    }

    /// 止める（`shutdown(wait=False)`。走っている仕事も止める）。
    pub fn shutdown(self) {
        drop(self);
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// 動かす部分（`_process_jobs` を起きるたびに回す）。走らせた仕事は `JoinSet` に持つので、この task を止めると
/// 仕事も止まる。
async fn run_loop(jobs: Vec<JobSpec>, clock: Arc<dyn Clock>) {
    let now = now_jst(clock.as_ref());
    let mut slots: Vec<Slot> = jobs
        .into_iter()
        .map(|spec| Slot {
            next: spec.trigger.next_fire_time(None, now),
            spec,
            running: Arc::new(AtomicUsize::new(0)),
        })
        .collect();
    let mut tasks = JoinSet::new();
    loop {
        while let Some(done) = tasks.try_join_next() {
            if let Err(e) = done
                && e.is_panic()
            {
                error!("定期の仕事が途中で落ちました（panic）: {e}");
            }
        }
        let now = now_jst(clock.as_ref());
        process_due(&mut slots, &mut tasks, &clock, now);
        let next = slots.iter().filter_map(|slot| slot.next).min();
        match next {
            Some(next) => {
                let wait = (next - now_jst(clock.as_ref()))
                    .to_std()
                    .unwrap_or(std::time::Duration::ZERO);
                tokio::time::sleep(wait).await;
            }
            None => std::future::pending::<()>().await,
        }
    }
}

/// 来ている仕事を走らせ、次の時刻を決める（APScheduler の `_process_jobs`。来ている順〔時刻・名前の順〕に）。
fn process_due(slots: &mut [Slot], tasks: &mut JoinSet<()>, clock: &Arc<dyn Clock>, now: Jst) {
    let mut due: Vec<usize> = (0..slots.len())
        .filter(|&at| slots[at].next.is_some_and(|next| next <= now))
        .collect();
    due.sort_by_key(|&at| (slots[at].next, slots[at].spec.id.clone()));
    for at in due {
        let slot = &mut slots[at];
        let times = coalesced(
            run_times(&slot.spec.trigger, slot.next, now),
            slot.spec.coalesce,
        );
        let Some(last) = times.last().copied() else {
            continue;
        };
        if slot.running.load(Ordering::SeqCst) >= slot.spec.max_instances {
            warn!(
                "Execution of job \"{}\" skipped: maximum number of running instances reached ({})",
                slot.spec.id, slot.spec.max_instances
            );
        } else {
            slot.running.fetch_add(1, Ordering::SeqCst);
            let guard = Running(Arc::clone(&slot.running));
            let run = Arc::clone(&slot.spec.run);
            let id = slot.spec.id.clone();
            let grace = slot.spec.misfire_grace_seconds;
            let clock = Arc::clone(clock);
            tasks.spawn(async move {
                let _guard = guard;
                for run_time in times {
                    let started = now_jst(clock.as_ref());
                    if missed(run_time, started, grace) {
                        warn!(
                            "Run time of job \"{id}\" was missed by {} 秒",
                            (started - run_time).num_milliseconds() as f64 / 1000.0
                        );
                        continue;
                    }
                    info!(
                        "Running job \"{id}\" (scheduled at {})",
                        isoformat(&run_time)
                    );
                    run().await;
                    info!("Job \"{id}\" executed successfully");
                }
            });
        }
        slot.next = slot.spec.trigger.next_fire_time(Some(last), now);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;

    fn at(text: &str) -> Jst {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&jst())
    }

    fn cron(hour: &str, minute: &str) -> CronTrigger {
        CronTrigger::new(hour, minute).unwrap()
    }

    /// 0 時 0 分の仕事: 夜からは次の 0 時、ちょうど 0 時ならその時刻、1 マイクロ秒過ぎなら次の日。
    #[test]
    fn midnight_is_found_like_apscheduler() {
        let midnight = cron("0", "0");
        let next = |now: &str| {
            midnight
                .next_fire_time(None, at(now))
                .map(|t| isoformat(&t))
        };
        assert_eq!(
            next("2026-11-28T21:15:30.25+09:00").as_deref(),
            Some("2026-11-29T00:00:00+09:00")
        );
        assert_eq!(
            next("2026-11-29T00:00:00+09:00").as_deref(),
            Some("2026-11-29T00:00:00+09:00")
        );
        assert_eq!(
            next("2026-11-29T00:00:00.000001+09:00").as_deref(),
            Some("2026-11-30T00:00:00+09:00")
        );
        assert_eq!(
            next("2026-12-31T23:59:59.999999+09:00").as_deref(),
            Some("2027-01-01T00:00:00+09:00")
        );
        // 前の時刻があれば、その 1 マイクロ秒あとから（時計が戻っていれば、今から）。
        let previous = at("2026-11-29T00:00:00+09:00");
        let after = midnight.next_fire_time(Some(previous), previous).unwrap();
        assert_eq!(isoformat(&after), "2026-11-30T00:00:00+09:00");
        let back = midnight
            .next_fire_time(Some(previous), at("2026-11-28T23:59:59+09:00"))
            .unwrap();
        assert_eq!(back, previous);
    }

    /// 時の式（`6,12,18`・刻み・範囲・終わりが 0 の範囲）と、読めない式の文。
    #[test]
    fn hour_expressions_are_read_like_apscheduler() {
        let intraday = cron("6,12,18", "5");
        let next = intraday
            .next_fire_time(None, at("2026-11-28T06:05:30+09:00"))
            .unwrap();
        assert_eq!(isoformat(&next), "2026-11-28T12:05:00+09:00");
        let hours = |expr: &str| -> Vec<usize> {
            let trigger = cron(expr, "0");
            (0..24).filter(|h| trigger.hours[*h]).collect()
        };
        assert_eq!(hours("*/6"), [0, 6, 12, 18]);
        assert_eq!(hours("9-17/4"), [9, 13, 17]);
        assert_eq!(hours("1/5"), [1, 6, 11, 16, 21]);
        assert_eq!(hours("0-0/5"), [0]);
        assert_eq!(hours(" 6 , 12 "), [6, 12]);
        let error = |expr: &str| CronTrigger::new(expr, "0").unwrap_err().0;
        assert_eq!(
            error("24"),
            "Error validating expression '24': the last value (24) is higher than the maximum value (23)"
        );
        assert_eq!(error("*/0"), "Increment must be higher than 0");
        assert_eq!(
            error("5-3"),
            "The minimum value in a range must not be higher than the maximum"
        );
        assert_eq!(
            error("1-5/5"),
            "Error validating expression '1-5/5': the step value (5) is higher than the total range of the expression (4)"
        );
        assert_eq!(
            error("x"),
            "Unrecognized expression \"x\" for field \"hour\""
        );
        assert_eq!(error(""), "Unrecognized expression \"\" for field \"hour\"");
    }

    /// 間隔の仕事: 最初は作った時刻 + 間隔、あとは前の時刻 + 間隔（小数の足し算と丸め）。
    #[test]
    fn intervals_add_seconds_like_apscheduler() {
        let created = at("2026-11-28T00:10:00.123456+09:00");
        let trigger = IntervalTrigger::minutes(30, created);
        assert_eq!(
            isoformat(&trigger.start_date()),
            "2026-11-28T00:40:00.123456+09:00"
        );
        let first = trigger.next_fire_time(None, created).unwrap();
        assert_eq!(first, trigger.start_date());
        let second = trigger.next_fire_time(Some(first), first).unwrap();
        assert_eq!(isoformat(&second), "2026-11-28T01:10:00.123456+09:00");
        // 最初の時刻を過ぎていれば、次の区切りへ切り上げる。
        let late = trigger
            .next_fire_time(None, at("2026-11-28T01:00:00+09:00"))
            .unwrap();
        assert_eq!(late, second);
        assert_eq!(
            from_timestamp(timestamp(&second)).map(|t| isoformat(&t)),
            Some(isoformat(&second))
        );
    }

    /// 来ている時刻を並べ、まとめると最後だけ。猶予ちょうどは間に合い、1 マイクロ秒過ぎは取りこぼし。
    #[test]
    fn run_times_coalesce_and_misfire_like_apscheduler() {
        let trigger = Trigger::Cron(cron("0", "0"));
        let times = run_times(
            &trigger,
            Some(at("2026-11-27T00:00:00+09:00")),
            at("2026-11-29T00:30:00+09:00"),
        );
        assert_eq!(times.len(), 3);
        assert_eq!(
            coalesced(times.clone(), true),
            [at("2026-11-29T00:00:00+09:00")]
        );
        assert_eq!(coalesced(times, false).len(), 3);
        let due = at("2026-11-29T00:00:00+09:00");
        assert!(!missed(due, at("2026-11-29T01:00:00+09:00"), 3600));
        assert!(missed(due, at("2026-11-29T01:00:00.000001+09:00"), 3600));
        assert!(run_times(&trigger, Some(due), at("2026-11-28T23:00:00+09:00")).is_empty());
    }

    /// 動かすと時刻に走らせ、同じ仕事は前が終わるまで次を走らせず、止めると走っている仕事も止まる。
    #[tokio::test]
    async fn the_scheduler_runs_one_at_a_time_and_stops_its_jobs() {
        let started = Arc::new(AtomicUsize::new(0));
        let finished = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicBool::new(false));
        struct Flag(Arc<AtomicBool>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let run: JobFn = {
            let started = Arc::clone(&started);
            let finished = Arc::clone(&finished);
            let dropped = Arc::clone(&dropped);
            Arc::new(move || -> RunFuture {
                let started = Arc::clone(&started);
                let finished = Arc::clone(&finished);
                let flag = Flag(Arc::clone(&dropped));
                Box::pin(async move {
                    let _flag = flag;
                    started.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                    finished.store(true, Ordering::SeqCst);
                })
            })
        };
        let clock = crate::clock::system();
        let job = JobSpec {
            id: "every_second".into(),
            trigger: Trigger::Interval(IntervalTrigger::new(
                TimeDelta::seconds(1),
                now_jst(clock.as_ref()),
            )),
            misfire_grace_seconds: 60,
            coalesce: true,
            max_instances: 1,
            run,
        };
        let scheduler = Scheduler::start(vec![job], clock);
        for _ in 0..200 {
            if started.load(Ordering::SeqCst) > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(started.load(Ordering::SeqCst), 1, "1 回も走らなかった");
        // 1 秒ごとの時刻が 2 回以上来ても、前の回が終わっていないので走らせない。
        tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
        assert_eq!(
            started.load(Ordering::SeqCst),
            1,
            "前の回が終わる前に次を走らせた"
        );
        scheduler.shutdown();
        for _ in 0..100 {
            if dropped.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            dropped.load(Ordering::SeqCst),
            "止めても走っている仕事が止まらない"
        );
        assert!(!finished.load(Ordering::SeqCst));
    }
}
