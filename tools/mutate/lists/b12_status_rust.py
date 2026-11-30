"""B12（Bot のステータス欄）の Rust の変異。

ステータス欄の文字・discord.py が送る op 3・CPU とメモリの測り方（差の起点）が Python と同じであること（基準
rust/apps/bot/tests/fixtures/status_text/。本物の _format_status_text・discord.py 2.7.1・psutil 7.2.2）と、1 回分の
振る舞い（ready でなければ測らない・同じ文字なら送らない・送れなければ覚えない）・間隔の読み方・始め方（1 回目は
すぐ・BOT_BACKGROUND_WORKER の分かれ道より前・BOT_ONLY_GUILD_ID のときは始めない）を、
rust/apps/bot/tests/status_golden.rs と src/status.rs・src/handler.rs・src/config.rs のユニットテストが確かめている。
下の壊れを、そのどれかがそれぞれ捕まえること。
"""

KIND = "rust"
S = "rust/apps/bot/src/status.rs"
H = "rust/apps/bot/src/handler.rs"
C = "rust/apps/bot/src/config.rs"
MUTS = [
    (
        "変異なし（通るはず）",
        S,
        "pub const DEFAULT_INTERVAL_SECONDS: i64 = 20;",
        "pub const DEFAULT_INTERVAL_SECONDS: i64 = 20;",
    ),
    ("間隔の下限（5 秒）を外す", S, "        Some(MIN_INTERVAL_SECONDS),", "        None,"),
    (
        "Ping を偶数への丸めでなく四捨五入にする",
        S,
        "    let rounded = millis.round_ties_even();",
        "    let rounded = millis.round();",
    ),
    (
        "無限大の往復時間を N/A にしない",
        S,
        "Some(Number::Float(seconds)) if !seconds.is_finite() =>",
        "Some(Number::Float(seconds)) if seconds.is_nan() =>",
    ),
    ("整数の秒を 1000 倍しない", S, "i128::from(seconds) * 1000", "i128::from(seconds)"),
    ("-0.4 ms を -0 と書く", S, "    if rounded == 0.0 {", "    if rounded == 0.0 && rounded.is_sign_positive() {"),
    (
        "CPU と MEM を repr でなく Rust の書き方にする",
        S,
        "            Self::Float(x) => repr_float(x),",
        "            Self::Float(x) => x.to_string(),",
    ),
    (
        "op 3 の since を 0.0 でなく 0 で送る",
        S,
        'r#","timestamps":{},"platform":null,"assets":{}}],"afk":false,"since":0.0,"status":"online"}}"#',
        'r#","timestamps":{},"platform":null,"assets":{}}],"afk":false,"since":0,"status":"online"}}"#',
    ),
    ("同じ文字でも送る", S, "    if last.as_deref() == Some(text.as_str()) {", "    if false {"),
    (
        "送れなかった文字も覚える",
        S,
        "            Step::NotSent(text)",
        "            *last = Some(text.clone());\n            Step::NotSent(text)",
    ),
    (
        "ready でなくても CPU を測る（差の起点が進む）",
        S,
        "        return Step::NotReady;",
        "        let _ = gauges.cpu_percent();\n        return Step::NotReady;",
    ),
    ("差の起点を起動のときに読まない", S, "        let last = proc.cpu_times().ok();", "        let last = None;"),
    (
        "読めなかった回に差の起点を捨てる",
        S,
        "        let second = self.proc.cpu_times()?;",
        "        let second = match self.proc.cpu_times() {\n            Ok(times) => times,\n            Err(e) => {\n                self.last = None;\n                return Err(e);\n            }\n        };",
    ),
    (
        "1 回目も間隔を待ってから回す",
        S,
        "    let mut ticks = tokio::time::interval(interval);",
        "    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);",
    ),
    ("ステータス欄の書き換えを始めない", H, "    state.start_status();\n", ""),
    (
        "BOT_ONLY_GUILD_ID の柵を見ずに書き換えを始める",
        H,
        "        if !self.config.writes_status() {",
        "        if false {",
    ),
    ("BOT_ONLY_GUILD_ID でも書き換えると答える", C, "        self.only_guild_id.is_none()\n", "        true\n"),
]
