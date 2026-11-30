//! 時計。Python の `datetime.now(JST)`（キャッシュの鍵の「今日」）と `time.monotonic()`（応答のキャッシュの期限と
//! レート制限の窓）。テストでは止める（[`FixedClock`]）。
//!
//! **レート制限の窓は、Python と同じ時計（Linux の `CLOCK_MONOTONIC`）で数える**（計画 11. の 5）。Valkey の ZSET の
//! score はこの秒数なので、切り替えの間に Python の Web と Rust の Web が同じ鍵を数えても、同じ窓になる（コンテナは
//! 同じカーネルの時計を読む）。`std::time::Instant` は値を外に出せないので、rustix で直に読む。

use std::sync::Arc;

use chrono::{DateTime, FixedOffset, NaiveDate, Utc};

/// 日本の時差（+9 時間。`Asia/Tokyo` は 1951 年から夏時間が無いので、決まった差でよい）。
pub fn jst() -> FixedOffset {
    FixedOffset::east_opt(9 * 3600).expect("+9 時間は時差として読める")
}

/// 時計。
pub trait Clock: Send + Sync {
    /// いまの時刻。
    fn now(&self) -> DateTime<Utc>;

    /// 単調な時計の秒（Python の `time.monotonic()`）。
    fn monotonic(&self) -> f64;

    /// JST の今日（Python の `datetime.now(JST).date()`）。
    fn today_jst(&self) -> NaiveDate {
        self.now().with_timezone(&jst()).date_naive()
    }
}

/// 本当の時計。
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn monotonic(&self) -> f64 {
        monotonic_seconds()
    }
}

/// 本当の時計を共有の形で。
pub fn system() -> Arc<dyn Clock> {
    Arc::new(SystemClock)
}

/// 止めた時計（テスト用）。どちらの時計も進まない。
#[derive(Clone, Copy, Debug)]
pub struct FixedClock {
    /// いまの時刻。
    pub now: DateTime<Utc>,
    /// 単調な時計の秒。
    pub monotonic: f64,
}

impl Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        self.now
    }

    fn monotonic(&self) -> f64 {
        self.monotonic
    }
}

/// `CLOCK_MONOTONIC` の秒。Python の `time.monotonic()` と同じ計算（ナノ秒の整数を作り、秒にちょうどなら整数の割り算、
/// そうでなければ `f64` にしてから 1e9 で割る。CPython の `_PyTime_AsSecondsDouble`）。
#[cfg(target_os = "linux")]
pub fn monotonic_seconds() -> f64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let nanos = i128::from(now.tv_sec) * 1_000_000_000 + i128::from(now.tv_nsec);
    if nanos % 1_000_000_000 == 0 {
        (nanos / 1_000_000_000) as f64
    } else {
        nanos as f64 / 1e9
    }
}

/// Linux でないとき（手元の開発の道具が読むときだけ）は、このプロセスが最初に読んでからの経過。Valkey の窓は
/// Python と揃わないが、本番は Linux なので困らない。
#[cfg(not(target_os = "linux"))]
pub fn monotonic_seconds() -> f64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// JST の今日は、UTC の 15 時で次の日に変わること（キャッシュの鍵の日付）。
    #[test]
    fn the_jst_date_changes_at_utc_15() {
        let before = FixedClock {
            now: DateTime::parse_from_rfc3339("2026-11-27T14:59:59Z")
                .unwrap()
                .with_timezone(&Utc),
            monotonic: 0.0,
        };
        let after = FixedClock {
            now: DateTime::parse_from_rfc3339("2026-11-27T15:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
            monotonic: 0.0,
        };
        assert_eq!(before.today_jst().to_string(), "2026-11-27");
        assert_eq!(after.today_jst().to_string(), "2026-11-28");
    }

    /// 単調な時計は戻らないこと。
    #[test]
    fn the_monotonic_clock_does_not_go_back() {
        let first = monotonic_seconds();
        let second = monotonic_seconds();
        assert!(second >= first, "{first} → {second}");
        assert!(first > 0.0 || cfg!(not(target_os = "linux")));
    }
}
