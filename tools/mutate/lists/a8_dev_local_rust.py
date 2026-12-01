"""A8（管理画面の開発者パネルのうち中で済むもの。rust-06）の Rust の変異。

概要・ログ・設定の書き出しと取り込み・DJAudio のキャッシュ・Bot への依頼（signal・test-notify・earthquake-replay）が
Python と同じ答えを返し、同じ依頼の行を置き、同じファイルを消すこと（基準 rust/apps/admin/tests/fixtures/dev_local/。
本物の Python を偽物の Discord と、SQLite に向けた本物の dev_signals・settings_pg で回して作った）を、
rust/apps/admin/tests/dev_local_golden.rs とユニットテストが確かめている。sycs-core の dev_signal の置き方は、
rust/crates/sycs-core/tests/postgres.rs（CI の Postgres）が確かめている。下の壊れを、そのどれかがそれぞれ捕まえること。
"""

KIND = "rust"
D = "rust/apps/admin/src/dev/mod.rs"
C = "rust/apps/admin/src/dev/cache.rs"
L = "rust/apps/admin/src/dev/logs.rs"
E = "rust/apps/admin/src/dev/env_rows.rs"
S = "rust/apps/admin/src/dev/signals.rs"
P = "rust/crates/sycs-core/src/signals.rs"
MUTS = [
    (
        "変異なし（通るはず）",
        D,
        "pub const HEAVY_PER_MINUTE: u32 = 5;",
        "pub const HEAVY_PER_MINUTE: u32 = 5;",
    ),
    (
        "定期の処理・通知のテストの回数の制限を 1 つ増やす",
        D,
        "pub const SIGNAL_PER_MINUTE: u32 = 10;",
        "pub const SIGNAL_PER_MINUTE: u32 = 11;",
    ),
    (
        "ログ・設定・削除の回数の制限を 1 つ増やす",
        D,
        "pub const READ_PER_MINUTE: u32 = 20;",
        "pub const READ_PER_MINUTE: u32 = 21;",
    ),
    (
        "取り込める設定の上限を 2 倍にする",
        D,
        "pub const MAX_IMPORT_BYTES: usize = 512 * 1024;",
        "pub const MAX_IMPORT_BYTES: usize = 1024 * 1024;",
    ),
    (
        "取り込みの上限ちょうどを断る",
        D,
        "    if encoded.len() > MAX_IMPORT_BYTES {",
        "    if encoded.len() >= MAX_IMPORT_BYTES {",
    ),
    (
        "ID を 19 文字で切る",
        D,
        "pub const ID_LENGTH: usize = 20;",
        "pub const ID_LENGTH: usize = 19;",
    ),
    (
        "空の ID も通す",
        D,
        "    if !text.is_empty() && digits {",
        "    if digits {",
    ),
    (
        "キャッシュの印に全角の文字（パスの外へ出る形ではないが Python が断るもの）を通す",
        D,
        "    let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';",
        "    let allowed = |c: char| c.is_alphanumeric() || c == '_' || c == '-';",
    ),
    (
        "通知のテストの用途名から test_ を落とす（Bot が拾えない）",
        D,
        '    let task = format!("test_{kind}");',
        '    let task = format!("{kind}");',
    ),
    (
        "定期の処理の依頼を、用途ごとに畳まず 1 回ごとに別の行にする",
        D,
        "    dev.write_signal(task, &text, false).await?;",
        "    dev.write_signal(task, &text, true).await?;",
    ),
    (
        "地震のリプレイを用途ごとに畳む（別のサーバー宛の依頼が消える）",
        D,
        '    dev.write_signal("eq_replay", &text, true).await?;',
        '    dev.write_signal("eq_replay", &text, false).await?;',
    ),
    (
        "サーバーを選ばずにチャンネルだけ選んだときも通す",
        D,
        "    if !raw_channel.is_empty() && guild.is_none() {",
        "    if raw_channel.is_empty() && guild.is_none() {",
    ),
    (
        "ID が 0 のとき（偽）も送り先に出す",
        D,
        '    id.filter(|id| *id != "0")',
        '    id.filter(|id| *id != "1")',
    ),
    (
        "Bot の参加サーバーを逆の順に並べる",
        D,
        "    keyed.sort_by(|a, b| a.0.cmp(&b.0));",
        "    keyed.sort_by(|a, b| b.0.cmp(&a.0));",
    ),
    (
        "Bot のトークンが無いときの理由を取り違える",
        D,
        "        Some(NO_BOT_TOKEN)",
        "        Some(GUILDS_UNAVAILABLE)",
    ),
    (
        "取り込むサーバーの ID を、全角のまま鍵にする",
        D,
        "    let key = to_int(&gid);",
        "    let key = gid.clone();",
    ),
    (
        "掃除で期限切れを消さない",
        C,
        "        blocking(move || files.cleanup_expired(now)).await??;",
        "        blocking(move || files.entries(now)).await??;",
    ),
    (
        "キャッシュを 1 件消す要求で何も消さない",
        C,
        "        blocking(move || files.delete_entry(&token)).await?;",
        "        let _ = (files, token);",
    ),
    (
        "5 分ちょうどの書きかけも消す",
        C,
        "            if now - at <= TMP_ORPHAN_MAX_AGE_SECONDS {",
        "            if now - at < TMP_ORPHAN_MAX_AGE_SECONDS {",
    ),
    (
        "zip を消す拡張子の表から外す",
        C,
        'pub const EXTENSIONS: [&str; 4] = [".mp3", ".zip", ".ogg", ".wav"];',
        'pub const EXTENSIONS: [&str; 4] = [".mp3", ".mp3", ".ogg", ".wav"];',
    ),
    (
        "期限ちょうども期限切れにする",
        C,
        '        entry.insert("expired".to_string(), Value::Bool(now > expiry));',
        '        entry.insert("expired".to_string(), Value::Bool(now >= expiry));',
    ),
    (
        "キャッシュの一覧を古い順に並べる",
        C,
        "        dated.sort_by(|a, b| b.0.total_cmp(&a.0));",
        "        dated.sort_by(|a, b| a.0.total_cmp(&b.0));",
    ),
    (
        "期限の無い登録を期限切れにしない（掃除）",
        C,
        "        None => Ok(now > 0.0),",
        "        None => Ok(false),",
    ),
    (
        "ログの読む行数の天井を 1 行増やす",
        L,
        "pub const SCAN_LIMIT: usize = 20_000;",
        "pub const SCAN_LIMIT: usize = 20_001;",
    ),
    (
        "天井ちょうどまで読んだときは打ち切りと言わない",
        L,
        "    let truncated = raw.len() >= SCAN_LIMIT;",
        "    let truncated = raw.len() > SCAN_LIMIT;",
    ),
    (
        "ログのレベルを「以上」ではなく「より上」にする",
        L,
        '    if level_number(&text_of(row, "level")) < min_level {',
        '    if level_number(&text_of(row, "level")) <= min_level {',
    ),
    (
        "環境変数の伏せ字の * を 21 個まで出す",
        E,
        '    let stars = "*".repeat((count - 4).min(20));',
        '    let stars = "*".repeat((count - 4).min(21));',
    ),
    (
        "ちょうど 4 文字の秘密を先頭だけ見せる",
        E,
        "    if count <= 4 {",
        "    if count < 4 {",
    ),
    (
        "テスト用の依頼の置き場が、サーバーごとの依頼も畳む",
        S,
        "        let key = (!per_guild).then(|| task.to_string());",
        "        let key = Some(task.to_string());",
    ),
    (
        "dev_signal: 同じ用途がもう待っていても中身を差し替えない",
        P,
        "    if replaced.rows_affected() > 0 {",
        "    if false {",
    ),
    (
        "dev_signal: サーバーごとの依頼にも畳む鍵を入れる",
        P,
        "            .bind(None::<&str>)",
        "            .bind(Some(name))",
    ),
    (
        "dev_signal: 待っている用途を逆の順に返す",
        P,
        "    tasks.sort();",
        "    tasks.reverse();",
    ),
]
