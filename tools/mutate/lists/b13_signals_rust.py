"""B13-signals（Bot に残っていた依頼と数の移し漏れ）の Rust の変異。

開発者パネルの通知テスト（送り先の決め方・送る中身・理由と結果の文。基準は tests/fixtures/dev_test_notify/ の
本物の services/dev_test_notify.py）と、利用者の状態の修復の依頼（定期の同期と同じ錠・同じ履歴の書き方・修復つき・
出どころ manual_signal）、監視の数 sycs_bot_voice_clients（songbird の VC の数）、依頼の表を Bot が作ること、1 件が
落ちても依頼の巡回を止めないことを、rust/apps/bot/tests/dev_test_notify_golden.rs・signals_pg.rs・
user_state_sync_golden.rs と src/dev_test_notify.rs・signals.rs・voice_session.rs・user_state_sync.rs・handler.rs の
ユニットテストが確かめている。下の壊れを、そのどれかがそれぞれ捕まえること。

あわせて直した 1 つ: 読み上げる VC の設定が 0 になるもの（文字の "0" など）を、Python と同じく「未設定」として読まない
（src/tts.rs のユニットテスト）。
"""

KIND = "rust"
D = "rust/apps/bot/src/dev_test_notify.rs"
S = "rust/apps/bot/src/signals.rs"
V = "rust/apps/bot/src/voice_session.rs"
U = "rust/apps/bot/src/user_state_sync.rs"
H = "rust/apps/bot/src/handler.rs"
T = "rust/apps/bot/src/tts_voice.rs"
TT = "rust/apps/bot/src/tts.rs"
MUTS = [
    (
        "変異なし（通るはず）",
        D,
        'const TEST_USER_NAME: &str = "テストユーザー";',
        'const TEST_USER_NAME: &str = "テストユーザー";',
    ),
    (
        "BOT_ONLY_GUILD_ID の柵を見ずに送る",
        D,
        "if !(deps.handles)(u64::try_from(guild_id).unwrap_or(0)) {",
        "if false {",
    ),
    (
        "0 の ID も有効にする（_as_id）",
        D,
        "value.and_then(python_int).filter(|id| *id > 0)",
        "value.and_then(python_int)",
    ),
    (
        "空の文面を既定の文面にしない",
        D,
        "Some(Value::String(text)) if !text.is_empty() => Ok(text.clone()),",
        "Some(Value::String(text)) => Ok(text.clone()),",
    ),
    ("空のログレベルを INFO にしない", D, "if level.is_empty() {", "if false {"),
    (
        "知らないログレベルの色を light_grey にしない",
        D,
        "map_or(LIGHT_GREY, log_channel::Level::colour)",
        "map_or(BLUE, log_channel::Level::colour)",
    ),
    ("ログの題を 256 文字で切らない", D, 'ボットログ"), 256)', 'ボットログ"), 300)'),
    ("絵文字の両端の < > を落とさない", D, "emoji.trim_matches(['<', '>']).to_string()", "emoji.to_string()"),
    ("リアクションロールを 20 件より多く出す", D, "const SHOWN_LIMIT: usize = 20;", "const SHOWN_LIMIT: usize = 21;"),
    (
        "サーバーに無いロールもメンションにする",
        D,
        ".filter(|id| roles.contains(id))",
        ".filter(|id| *id > 0)",
    ),
    ("歓迎のテストでメンバー数を差し込まない", D, "count: Some(count),", "count: None,"),
    ("読み上げの VC が 0 でも未設定にしない", D, "vc.filter(|vc| *vc != 0)", "vc.filter(|_| true)"),
    (
        "Bot が居ないとき、ほかのメンバーを読み手にしない",
        D,
        "|| guild.members.values().min_by_key(|m| m.user.id)",
        "|| None",
    ),
    ("読み上げが無効でも読み上げに進む", D, 'if !python_truthy(settings.get("enabled")) {', "if false {"),
    (
        "依頼を別のタスクで走らせない（パニックで巡回が止まる）",
        S,
        "let job = tokio::spawn(run(task, signal.payload.clone()));",
        "let job = async { Ok::<(), tokio::task::JoinError>(run(task, signal.payload.clone()).await) };",
    ),
    ("表を作ったことを覚えない", S, "*table_ready = true;", ""),
    (
        "表を作れなくても、作ったことにする",
        S,
        "signals::ensure_table(pool).await?;\n        *table_ready = true;",
        "*table_ready = true;\n        signals::ensure_table(pool).await?;",
    ),
    ("利用者の状態の修復の依頼を実行しない", S, '"user_state_repair" => Outcome::Run(Task::UserStateRepair),', ""),
    (
        "通知テストを実行しない",
        S,
        "Some(kind) => Outcome::Run(Task::TestNotify(kind)),",
        "Some(_) => Outcome::NotPortedYet,",
    ),
    ("抜けた VC の呼び出しも数える", V, "if call.lock().await.current_channel().is_some() {", "if true {"),
    (
        "修復の出どころを manual_signal にしない",
        U,
        'pub const MANUAL_SIGNAL_SOURCE: &str = "manual_signal";',
        'pub const MANUAL_SIGNAL_SOURCE: &str = "auto_repair";',
    ),
    (
        "修復の依頼で、定期の同期の履歴の書き方に従わない",
        U,
        "MANUAL_SIGNAL_SOURCE,\n            self.config.repair_write_events,",
        "MANUAL_SIGNAL_SOURCE,\n            true,",
    ),
    (
        "修復の依頼で、修復をしない",
        U,
        "self.config.repair_write_events,\n            true,\n            lock,",
        "self.config.repair_write_events,\n            false,\n            lock,",
    ),
    (
        # 頭の 8 個の空白まで含める（同じ文が handler.rs のテストの中に、文字の値としてもう 1 つある）。
        "監視の数に VC の数を渡さない（0 の決め打ちに戻す）",
        H,
        "        let voice_clients = state.voice_out.voice_clients().await;",
        "        let voice_clients = 0;",
    ),
    ("人の居ない VC でも合成する", T, "&& nobody_to_hear(out, guild, vc)", "&& false"),
    (
        "読み上げる VC の設定が 0 でも読む（serenity の ID が 0 を受け付けず、メッセージの処理ごと落ちる）",
        TT,
        "    vc.filter(|vc| *vc != 0)",
        "    vc",
    ),
]
