//! Bot のステータス欄（「〜をプレイ中」）に `Ping: 123ms | CPU: 4.2% | MEM: 37.1%` を出し、20 秒おきに書き換える。
//! Python の `events/background_tasks.py` の `_format_status_text`・`_update_status`・`register` の `update_status`
//! （`@tasks.loop(seconds=_STATUS_INTERVAL_SECONDS)`）と、`events/ready.py` の始め方の写し。
//!
//! - 文字: [`format_status_text`]。Ping はゲートウェイの往復の時間（秒）を 1000 倍して Python の `round()`（偶数への
//!   丸め）、まだ測れていなければ `N/A`。CPU と MEM は Python の `str(float)`（`4.2`・`100.0`）
//! - CPU とメモリ: [`ProcGauges`]。psutil 7.2.2 の `cpu_percent()`（引数なし。前に呼んでからの差）と
//!   `virtual_memory().percent`。読み方は共有の土台の [`sycs_core::host`]（管理画面と同じ。psutil と突き合わせた
//!   基準がある）
//! - 1 回分: [`update_once`]。ready でない・閉じているなら何もしない（測りもしない）。文字が前に送れたものと同じなら
//!   送らない。送れたら覚え、送れなければ覚えない（次の回にまた送る）
//! - 送るもの: [`presence_payload`]。discord.py 2.7.1 の `change_presence(activity=discord.Game(name=…))` がゲート
//!   ウェイへ送る op 3 と、バイトまで同じ文字
//! - 回し方: [`run_forever`]。1 回目はすぐ、そのあと `BOT_STATUS_INTERVAL_SECONDS`（既定 20・下限 5）ごと。始めるのは
//!   `handler.rs` の `start_after_cache_ready`（ready の 1 回目だけ。BOT_BACKGROUND_WORKER に関係なく、いつも）
//!
//! Discord のステータスの書き換えは、20 秒あたり 5 回までに抑えられている（Python のコメント）。間隔の下限 5 秒と
//! 「同じ文字なら送らない」は、そのための作り。
//!
//! serenity の `Context::set_activity`・`set_presence` は使わない。serenity 0.12.5 は op 3 の `since` を時刻の構造
//! （`{"secs_since_epoch": …, "nanos_since_epoch": …}`）で送り、活動の項目も discord.py と違う（`state`・`url` を送り、
//! `timestamps`・`platform`・`assets` を送らない）。discord.py と同じ文字を、シャードの係へ生のまま積む
//! （`ShardMessenger::websocket_message`）。
//!
//! 基準は `tests/fixtures/status_text/`（本物の `_format_status_text` と discord.py が送る文字、本物の psutil に偽物の
//! `/proc` を読ませた CPU とメモリの割合の並び）。

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serenity::gateway::{ConnectionStage, ShardManager, ShardMessenger};
use sycs_core::env::Env;
use sycs_core::host::{self, ProcFs};
use sycs_core::python_error::Crash;
use sycs_core::python_repr::repr_float;
use tracing::{debug, error};

/// 書き換えの間隔の既定（秒）。Python の `BOT_STATUS_INTERVAL_SECONDS` の既定。
pub const DEFAULT_INTERVAL_SECONDS: i64 = 20;
/// 書き換えの間隔の下限（秒）。5 秒おきで 20 秒あたり 4 回（Discord の 5 回に届かない）。
pub const MIN_INTERVAL_SECONDS: i64 = 5;

/// 書き換えの間隔（`BOT_STATUS_INTERVAL_SECONDS`。既定 20 秒・下限 5 秒・読めなければ既定）。Python の
/// `env_int("BOT_STATUS_INTERVAL_SECONDS", 20, minimum=5)`。
pub fn interval_from_env(env: &Env) -> Duration {
    let seconds = env.int(
        "BOT_STATUS_INTERVAL_SECONDS",
        DEFAULT_INTERVAL_SECONDS,
        Some(MIN_INTERVAL_SECONDS),
        None,
    );
    Duration::from_secs(seconds.unsigned_abs())
}

/// `{cpu}`・`{mem}`・`bot.latency` に入る Python の数。psutil と discord.py が返すのは小数（[`Number::Float`]）だけ
/// だが、Python の `str()` は整数なら小数点を付けないので、基準では整数も確かめる。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Number {
    /// `float`。
    Float(f64),
    /// `int`（64 ビットに収まるもの）。
    Int(i64),
}

impl Number {
    /// Python の `str(値)`（小数は `repr` と同じ。`4.2`・`100.0`・`1e+16`）。
    fn python_str(self) -> String {
        match self {
            Self::Float(x) => repr_float(x),
            Self::Int(n) => n.to_string(),
        }
    }
}

/// Ping のミリ秒を作れなかった（Python の `round(latency * 1000)` が `OverflowError` を出すとき）。
///
/// 1000 倍すると無限大になるほど大きい往復の時間（1.8e305 秒より大きい）だけで起きる。serenity の往復の時間
/// （`Duration`）では起きない。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Overflow;

impl std::fmt::Display for Overflow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cannot convert float infinity to integer")
    }
}

/// Ping の表示（`123ms`・`N/A`）。Python の `_format_status_text` の `latency_display`。
fn ping_text(latency: Option<Number>) -> Result<String, Overflow> {
    let seconds = match latency {
        // 数でない（None）・有限でない（inf・nan）ときは N/A（discord.py は heartbeat の応答が来る前は inf）。
        None => return Ok("N/A".to_string()),
        Some(Number::Float(seconds)) if !seconds.is_finite() => return Ok("N/A".to_string()),
        // 整数の秒は、整数のまま 1000 倍する（Python の int は桁があふれない）。
        Some(Number::Int(seconds)) => return Ok(format!("{}ms", i128::from(seconds) * 1000)),
        Some(Number::Float(seconds)) => seconds,
    };
    let millis = seconds * 1000.0;
    if millis.is_infinite() {
        return Err(Overflow);
    }
    // Python の round() は、ちょうど半分なら偶数の側（0.5 → 0、1.5 → 2、2.5 → 2）。
    let rounded = millis.round_ties_even();
    if rounded == 0.0 {
        // -0.4 は -0.0 に丸まる。Python の round() は整数の 0 を返すので「0」と書く（「-0」にしない）。
        return Ok("0ms".to_string());
    }
    // 丸めた値は整数なので、小数点以下 0 桁の書き方で桁を全部書く（Python の int の str と同じ。1e23 も 23 桁）。
    Ok(format!("{rounded:.0}ms"))
}

/// ステータスの文字（Python の `_format_status_text(cpu, mem, latency_raw)`）。`latency` は秒（`None` は Python の
/// `None` と数でないもの）。
pub fn format_status_text(
    cpu: Number,
    mem: Number,
    latency: Option<Number>,
) -> Result<String, Overflow> {
    let ping = ping_text(latency)?;
    Ok(format!(
        "Ping: {ping} | CPU: {}% | MEM: {}%",
        cpu.python_str(),
        mem.python_str()
    ))
}

/// discord.py 2.7.1 の `Client.change_presence(activity=discord.Game(name=text))` がゲートウェイへ送る文字（op 3）。
///
/// `DiscordWebSocket.change_presence` が組む辞書（`activities`・`afk`・`since`・`status` の順。活動は `Game.to_dict()`
/// の `type`・`name`・`timestamps`・`platform`・`assets`）を、`utils._to_json`（本番は orjson。詰めた書き方）で
/// 書いたもの。`status` は渡さないので `online`、`since` は既定の `0.0`。名前は JSON の文字列として書く（`"` と `\` と
/// 制御文字だけを逃がし、ASCII でない字はそのまま。orjson と同じ）。
pub fn presence_payload(text: &str) -> String {
    let mut payload = String::from(r#"{"op":3,"d":{"activities":[{"type":0,"name":"#);
    payload.push_str(&serde_json::Value::from(text).to_string());
    payload.push_str(
        r#","timestamps":{},"platform":null,"assets":{}}],"afk":false,"since":0.0,"status":"online"}}"#,
    );
    payload
}

/// CPU とメモリの使用率を測る口（本番は [`ProcGauges`]。テストは決まった値を返す偽物）。
pub trait Gauges {
    /// 全体の CPU の使用率（%。小数 1 桁）。前に測ってからの差（psutil の `cpu_percent()`）。
    fn cpu_percent(&mut self) -> Result<f64, Crash>;
    /// メモリの使用率（%。小数 1 桁。psutil の `virtual_memory().percent`）。
    fn memory_percent(&mut self) -> Result<f64, Crash>;
}

/// `/proc` を読んで測る（psutil 7.2.2 の Linux の実装と同じ読み方。[`sycs_core::host`]）。
///
/// CPU の使用率は「前に測ってからの差」。差の起点は [`ProcGauges::start`] で読む（Python は psutil を import した
/// とき。Bot ではプロセスが起きたとき）。起点を読めなければ起点なしで始め、1 回目は「いま」と「いま」の差（ふつうは
/// 0.0）になる（psutil も同じ）。**同じ測り手を別の場所から呼ばないこと**（差の起点がずれる。Python も、ステータス欄の
/// 1 か所でしか `cpu_percent()` を呼んでいない）。
///
/// コンテナの中から見える `/proc/stat`・`/proc/meminfo` は、ホスト全体の数（Python も同じものを見ている。cgroup の
/// 数ではない）。
#[derive(Debug)]
pub struct ProcGauges {
    proc: ProcFs,
    last: Option<Vec<f64>>,
}

impl ProcGauges {
    /// 作り、CPU の差の起点を読む（psutil の `_last_cpu_times = {tid: cpu_times()}`。読めなければ起点なし）。
    pub fn start(proc: ProcFs) -> Self {
        let last = proc.cpu_times().ok();
        Self { proc, last }
    }
}

impl Gauges for ProcGauges {
    fn cpu_percent(&mut self) -> Result<f64, Crash> {
        // psutil: `t1 = _last_cpu_times.get(tid) or cpu_times()`、`_last_cpu_times[tid] = cpu_times()`。
        // 2 回目の読みに失敗したら、起点は前のまま（psutil も、覚える前に例外で抜ける）。
        let first = match &self.last {
            Some(times) => times.clone(),
            None => self.proc.cpu_times()?,
        };
        let second = self.proc.cpu_times()?;
        let percent = host::cpu_percent(&first, &second);
        self.last = Some(second);
        Ok(percent)
    }

    fn memory_percent(&mut self) -> Result<f64, Crash> {
        Ok(self.proc.virtual_memory()?.percent)
    }
}

/// ステータスを送れなかった（理由）。送れなかった文字は覚えないので、次の回にまた送る。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsent(pub String);

/// ステータスを送る口（本番は [`ShardOutlet`]。テストは送ったものを覚える偽物）。
pub trait Outlet {
    /// ゲートウェイへ op 3（[`presence_payload`] の文字）を積む。積めなければ `Err`。
    fn send(&self, payload: String) -> Result<(), Unsent>;
}

/// いま話せるシャード（Python の `bot` のうち、ステータスの書き換えが見るもの）。
#[derive(Debug)]
pub struct Shard<O> {
    /// ゲートウェイの往復の時間（秒）。まだ測れていなければ `None`（discord.py の `bot.latency` が inf のとき）。
    pub latency: Option<f64>,
    /// ステータスを送る口。
    pub outlet: O,
}

/// 1 回分の結果（ログとテストのため）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// ready でない・閉じている（何もしない。測りもしない）。
    NotReady,
    /// 前に送れた文字と同じなので送らなかった。
    Same(String),
    /// 送った（覚えた）。
    Sent(String),
    /// 送れなかった（覚えない）。
    NotSent(String),
    /// 測れなかった・文字を作れなかった（その文）。
    Failed(String),
}

/// 測って文字を作る（CPU → メモリの順。Python と同じく、CPU が測れなければメモリは測らない）。
fn measure<G: Gauges>(gauges: &mut G, latency: Option<f64>) -> Result<String, String> {
    let cpu = gauges.cpu_percent().map_err(|e| e.message)?;
    let mem = gauges.memory_percent().map_err(|e| e.message)?;
    format_status_text(
        Number::Float(cpu),
        Number::Float(mem),
        latency.map(Number::Float),
    )
    .map_err(|e| e.to_string())
}

/// 1 回分（Python の `_update_status`）。`shard` は、いま話せるシャード（`None` は ready でない・閉じている。Python の
/// `not bot.is_ready() or bot.is_closed()`）。`last` は前に送れた文字（Python の `state.last_status_text`）。
///
/// 測れない・文字を作れないときは、Python の `logger.exception("ステータス更新エラー: %s", e)` と同じくエラーのログに
/// 残す。送れない（ゲートウェイがつなぎ直しの途中）ときは、Python が "Cannot write to closing transport" などを黙って
/// 捨てるのと同じく、エラーのログは出さない（覚えないので、次の回にまた送る）。
pub fn update_once<G: Gauges, O: Outlet>(
    shard: Option<&Shard<O>>,
    gauges: &mut G,
    last: &mut Option<String>,
) -> Step {
    let Some(shard) = shard else {
        return Step::NotReady;
    };
    let text = match measure(gauges, shard.latency) {
        Ok(text) => text,
        Err(message) => {
            error!("ステータス更新エラー: {message}");
            return Step::Failed(message);
        }
    };
    // CPU とメモリは数 % ずつ揺れるので、毎回送ると回数の制限にすぐ当たる。変わったときだけ送る。
    if last.as_deref() == Some(text.as_str()) {
        return Step::Same(text);
    }
    match shard.outlet.send(presence_payload(&text)) {
        Ok(()) => {
            *last = Some(text.clone());
            Step::Sent(text)
        }
        Err(Unsent(reason)) => {
            debug!("ステータスを送れませんでした（次の回にまた送ります）: {reason}");
            Step::NotSent(text)
        }
    }
}

/// 書き換えを回し続ける（Python の `@tasks.loop(seconds=…)` の `update_status`）。1 回目はすぐ、そのあと `interval`
/// ごと。`current` は、その回に話せるシャードを返す（本番は [`current_shard`]）。
///
/// discord.py の tasks.loop は、遅れた回を続けて取り戻す。こちらは取り戻さない（遅れたら、そこから `interval` を数え
/// 直す）。止まっていたあとに書き換えを続けて送ると、回数の制限に当たるため。
pub async fn run_forever<G, O, F, Fut>(interval: Duration, mut gauges: G, mut current: F)
where
    G: Gauges,
    O: Outlet,
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<Shard<O>>>,
{
    let mut last = None;
    let mut ticks = tokio::time::interval(interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        // 1 回目の tick はすぐに来る（discord.py の tasks.loop も、start した直後に 1 回目を回す）。
        ticks.tick().await;
        let shard = current().await;
        update_once(shard.as_ref(), &mut gauges, &mut last);
    }
}

/// 本番の送り口（シャードの管理役が持っている、そのシャードの係への道と、つながり具合）。
#[derive(Debug)]
pub struct ShardOutlet {
    stage: ConnectionStage,
    messenger: ShardMessenger,
}

impl Outlet for ShardOutlet {
    fn send(&self, payload: String) -> Result<(), Unsent> {
        // つないでいる途中（IDENTIFY の前）に op 3 を送ると、Discord はつなぎを切る（4003）。discord.py も、閉じかけの
        // つなぎへは送れずに例外になり、その回は覚えない。
        if self.stage != ConnectionStage::Connected {
            return Err(Unsent(format!("ゲートウェイの状態が {}", self.stage)));
        }
        self.messenger
            .websocket_message(serenity_tungstenite::Message::Text(payload));
        Ok(())
    }
}

/// いまのシャード（Bot は 1 つのシャードで動く〔`Client::start`〕。番号のいちばん小さいもの）。シャードの管理役に
/// 無ければ `None`（止めている途中・作り直している途中。Python の `bot.is_closed()` にあたる）。
///
/// 往復の時間は、管理役が heartbeat の応答のたびに書き直すもの（[`crate::handler`] のメトリクスと同じ）。
pub async fn current_shard(manager: Arc<ShardManager>) -> Option<Shard<ShardOutlet>> {
    let runners = manager.runners.lock().await;
    let (_, runner) = runners.iter().min_by_key(|(id, _)| **id)?;
    Some(Shard {
        latency: runner.latency.map(|latency| latency.as_secs_f64()),
        outlet: ShardOutlet {
            stage: runner.stage,
            messenger: runner.runner_tx.clone(),
        },
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Env {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Env::from_fn(move |key| map.get(key).cloned())
    }

    /// 決まった値を返す測り手（呼ばれた回数を数える。`fail` なら CPU で失敗する）。
    #[derive(Default)]
    struct FixedGauges {
        cpu: f64,
        mem: f64,
        fail: bool,
        calls: usize,
    }

    impl Gauges for FixedGauges {
        fn cpu_percent(&mut self) -> Result<f64, Crash> {
            self.calls += 1;
            if self.fail {
                return Err(Crash::new("FileNotFoundError", "no /proc/stat"));
            }
            Ok(self.cpu)
        }

        fn memory_percent(&mut self) -> Result<f64, Crash> {
            self.calls += 1;
            Ok(self.mem)
        }
    }

    /// 送ったものを覚える送り口（`refuse` なら送れない）。
    #[derive(Default)]
    struct Recorder {
        sent: RefCell<Vec<String>>,
        refuse: bool,
    }

    impl Outlet for Recorder {
        fn send(&self, payload: String) -> Result<(), Unsent> {
            if self.refuse {
                return Err(Unsent("つなぎ直しの途中".to_string()));
            }
            self.sent.borrow_mut().push(payload);
            Ok(())
        }
    }

    fn shard(latency: Option<f64>, refuse: bool) -> Shard<Recorder> {
        Shard {
            latency,
            outlet: Recorder {
                sent: RefCell::default(),
                refuse,
            },
        }
    }

    fn gauges(cpu: f64, mem: f64) -> FixedGauges {
        FixedGauges {
            cpu,
            mem,
            ..FixedGauges::default()
        }
    }

    /// 間隔は既定 20 秒・下限 5 秒・読めなければ既定（Python の env_int と同じ）。
    #[test]
    fn the_interval_has_a_default_and_a_floor() {
        let key = "BOT_STATUS_INTERVAL_SECONDS";
        assert_eq!(interval_from_env(&env(&[])), Duration::from_secs(20));
        assert_eq!(
            interval_from_env(&env(&[(key, "")])),
            Duration::from_secs(20)
        );
        assert_eq!(
            interval_from_env(&env(&[(key, "abc")])),
            Duration::from_secs(20)
        );
        assert_eq!(
            interval_from_env(&env(&[(key, "1")])),
            Duration::from_secs(5)
        );
        assert_eq!(
            interval_from_env(&env(&[(key, "-30")])),
            Duration::from_secs(5)
        );
        assert_eq!(
            interval_from_env(&env(&[(key, "5")])),
            Duration::from_secs(5)
        );
        assert_eq!(
            interval_from_env(&env(&[(key, " 60 ")])),
            Duration::from_secs(60)
        );
    }

    /// 文字は Python と同じ（Python のテストの例と、N/A になるもの）。
    #[test]
    fn the_text_matches_the_python_examples() {
        let text = |latency| format_status_text(Number::Float(1.0), Number::Float(2.0), latency);
        assert_eq!(
            text(Some(Number::Float(0.05))).unwrap(),
            "Ping: 50ms | CPU: 1.0% | MEM: 2.0%"
        );
        for latency in [
            None,
            Some(Number::Float(f64::INFINITY)),
            Some(Number::Float(f64::NAN)),
        ] {
            assert_eq!(
                text(latency).unwrap(),
                "Ping: N/A | CPU: 1.0% | MEM: 2.0%"
            );
        }
        assert_eq!(text(Some(Number::Float(1e306))), Err(Overflow));
    }

    /// Ping は偶数への丸めで、-0 にならず、整数の秒は整数のまま 1000 倍すること。
    #[test]
    fn the_ping_rounds_half_to_even() {
        for (seconds, want) in [
            (0.0005, "0ms"),
            (0.0015, "2ms"),
            (0.0025, "2ms"),
            (0.0035, "4ms"),
            (-0.0004, "0ms"),
            (-0.0015, "-2ms"),
            (0.123, "123ms"),
            (1e20, "99999999999999991611392ms"),
        ] {
            assert_eq!(
                ping_text(Some(Number::Float(seconds))).unwrap(),
                want,
                "{seconds}"
            );
        }
        assert_eq!(ping_text(Some(Number::Int(2))).unwrap(), "2000ms");
        assert_eq!(ping_text(Some(Number::Int(0))).unwrap(), "0ms");
    }

    /// CPU と MEM は Python の str()（小数は 1 桁でも `.0` が付き、整数は付かない）。
    #[test]
    fn cpu_and_memory_are_written_like_python_str() {
        let text = format_status_text(Number::Float(100.0), Number::Int(5), None).unwrap();
        assert_eq!(text, "Ping: N/A | CPU: 100.0% | MEM: 5%");
    }

    /// discord.py が送る op 3 と同じ形（鍵の順・詰めた書き方・since は 0.0・status は online）。
    #[test]
    fn the_payload_has_the_discord_py_shape() {
        assert_eq!(
            presence_payload("Ping: 50ms | CPU: 1.0% | MEM: 2.0%"),
            concat!(
                r#"{"op":3,"d":{"activities":[{"type":0,"name":"Ping: 50ms | CPU: 1.0% | MEM: 2.0%","#,
                r#""timestamps":{},"platform":null,"assets":{}}],"afk":false,"since":0.0,"status":"online"}}"#
            )
        );
        let parsed: serde_json::Value =
            serde_json::from_str(&presence_payload("a\"b\\c")).unwrap();
        assert_eq!(parsed["d"]["activities"][0]["name"], "a\"b\\c");
    }

    /// ready でない・閉じているときは、測りもせず、送りもしないこと。
    #[test]
    fn not_ready_skips_everything() {
        let mut g = gauges(1.0, 2.0);
        let mut last = None;
        let step = update_once::<_, Recorder>(None, &mut g, &mut last);
        assert_eq!(step, Step::NotReady);
        assert_eq!(g.calls, 0);
        assert_eq!(last, None);
    }

    /// 文字が変わったら送り、送った文字を覚えること。
    #[test]
    fn a_changed_text_is_sent_and_remembered() {
        let s = shard(Some(0.05), false);
        let mut g = gauges(1.0, 2.0);
        let mut last = Some("Ping: 49ms | CPU: 1.0% | MEM: 2.0%".to_string());
        let text = "Ping: 50ms | CPU: 1.0% | MEM: 2.0%";
        assert_eq!(
            update_once(Some(&s), &mut g, &mut last),
            Step::Sent(text.to_string())
        );
        assert_eq!(last.as_deref(), Some(text));
        assert_eq!(*s.outlet.sent.borrow(), vec![presence_payload(text)]);
    }

    /// 前に送れた文字と同じなら送らないこと（測りはする。CPU の差の起点が進む）。
    #[test]
    fn an_unchanged_text_is_not_sent_again() {
        let s = shard(Some(0.05), false);
        let mut g = gauges(1.0, 2.0);
        let mut last = None;
        update_once(Some(&s), &mut g, &mut last);
        let step = update_once(Some(&s), &mut g, &mut last);
        assert!(matches!(step, Step::Same(_)), "{step:?}");
        assert_eq!(s.outlet.sent.borrow().len(), 1);
        assert_eq!(g.calls, 4);
    }

    /// 送れなかった文字は覚えず、次の回にまた送ること。
    #[test]
    fn a_text_that_could_not_be_sent_is_sent_again_next_time() {
        let refused = shard(None, true);
        let mut g = gauges(3.0, 4.0);
        let mut last = None;
        let step = update_once(Some(&refused), &mut g, &mut last);
        assert!(matches!(step, Step::NotSent(_)), "{step:?}");
        assert_eq!(last, None);
        let open = shard(None, false);
        let step = update_once(Some(&open), &mut g, &mut last);
        assert!(matches!(step, Step::Sent(_)), "{step:?}");
        assert_eq!(open.outlet.sent.borrow().len(), 1);
    }

    /// 測れなかったら送らず、覚えている文字も変えないこと（メモリも測らない）。
    #[test]
    fn a_failed_measurement_sends_nothing() {
        let s = shard(Some(0.05), false);
        let mut g = FixedGauges {
            fail: true,
            ..FixedGauges::default()
        };
        let mut last = Some("before".to_string());
        let step = update_once(Some(&s), &mut g, &mut last);
        assert_eq!(step, Step::Failed("no /proc/stat".to_string()));
        assert_eq!(g.calls, 1);
        assert_eq!(last.as_deref(), Some("before"));
        assert!(s.outlet.sent.borrow().is_empty());
    }

    /// 1 回目はすぐに回り、間隔が来るまで 2 回目は回らないこと（discord.py の tasks.loop と同じ始め方）。
    #[tokio::test]
    async fn the_first_round_runs_at_once() {
        let rounds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&rounds);
        let looping = run_forever(Duration::from_secs(3600), gauges(1.0, 2.0), move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { None::<Shard<Recorder>> }
        });
        let _ = tokio::time::timeout(Duration::from_millis(300), looping).await;
        assert_eq!(rounds.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
