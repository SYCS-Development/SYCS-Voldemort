"""A10（管理画面の SQL エディタ。rust-06）の Rust の変異。

5 本の経路（servers・objects・ddl・query・cancel）が Python と同じ答えを返し、偽物の接続に同じ操作を同じ順で
届けること（基準 rust/apps/admin/tests/fixtures/sql_api/）、文の分け方（sql_split/）、型ごとのセルと
読み取り専用・打ち切り・止めるが本物の Postgres で Python と同じになること（sql_cells/。CI の Postgres）を、
rust/apps/admin/tests/sql_*_golden.rs とユニットテストが確かめている。下の壊れを、そのどれかがそれぞれ捕まえること。

ここに並べたのは、壊れると安全にかかわるもの（読み取り専用が外れる・印が居座って別の文を止める・記録が残らない・
上限が効かない）が中心。
"""

KIND = "rust"
M = "rust/apps/admin/src/sql/mod.rs"
P = "rust/apps/admin/src/sql/pg.rs"
S = "rust/apps/admin/src/sql/split.rs"
C = "rust/apps/admin/src/sql/cell.rs"
W = "rust/apps/admin/src/sql/wire.rs"
T = "rust/apps/admin/src/sql/types.rs"
MUTS = [
    (
        "変異なし（通るはず）",
        M,
        "pub const MAX_STATEMENTS: usize = 50;",
        "pub const MAX_STATEMENTS: usize = 50;",
    ),
    # ── 読み取り専用 ──
    (
        "読み取り専用でも BEGIN READ ONLY を宣言しない",
        P,
        '"BEGIN READ ONLY;"',
        '"BEGIN;"',
    ),
    (
        "読み取り専用の旗を逆にする",
        M,
        "    conn.transaction(!settings.write);",
        "    conn.transaction(settings.write);",
    ),
    (
        "読み取り専用でうまくいったら巻き戻さずに確定する",
        M,
        "    } else {\n        conn.rollback().await.map_err(DbError::into_crash)?;\n    }\n"
        "    Ok(run_reply(\n        results,\n        Value::Null,\n        settings.write,",
        "    } else {\n        conn.commit().await.map_err(DbError::into_crash)?;\n    }\n"
        "    Ok(run_reply(\n        results,\n        Value::Null,\n        settings.write,",
    ),
    (
        "書き込みでも確定せずに巻き戻す",
        M,
        "    if settings.write {\n        conn.commit().await.map_err(DbError::into_crash)?;",
        "    if settings.write {\n        conn.rollback().await.map_err(DbError::into_crash)?;",
    ),
    (
        "SQL が失敗しても巻き戻さない",
        M,
        "            Err(DbError::Postgres(error)) => {\n"
        "                conn.rollback().await.map_err(DbError::into_crash)?;\n",
        "            Err(DbError::Postgres(error)) => {\n",
    ),
    (
        "読み取りでも VACUUM などはトランザクションの外で流す",
        S,
        "    write && statements.len() == 1 && non_transactional(&strip_comments(&statements[0]))",
        "    statements.len() == 1 && non_transactional(&strip_comments(&statements[0])) || write && false",
    ),
    (
        "2 文以上でもトランザクションの外で流す",
        S,
        "    write && statements.len() == 1 && non_transactional(&strip_comments(&statements[0]))",
        "    write && !statements.is_empty() && non_transactional(&strip_comments(&statements[0]))",
    ),
    # ── 止めるための印 ──
    (
        "トランザクションのあとで止める印を消さない",
        M,
        "    app.sql().forget(&settings.token);\n    conn.close().await;\n    outcome",
        "    conn.close().await;\n    outcome",
    ),
    (
        "トランザクションの外で流したあとで止める印を消さない",
        M,
        "    app.sql().forget(token);\n    conn.close().await;\n    let committed = error.is_null();",
        "    conn.close().await;\n    let committed = error.is_null();",
    ),
    (
        "止める印を 65 文字まで受け取る（実行）",
        M,
        'let token: String = text_field(body, "token").chars().take(64).collect();',
        'let token: String = text_field(body, "token").chars().take(65).collect();',
    ),
    (
        "止める印を 65 文字まで受け取る（止める）",
        M,
        'let token: String = text_field(&body, "token").chars().take(64).collect();',
        'let token: String = text_field(&body, "token").chars().take(65).collect();',
    ),
    (
        "覚える印の上限を 1 つ増やす",
        M,
        "pub const MAX_RUNNING: usize = 32;",
        "pub const MAX_RUNNING: usize = 33;",
    ),
    # ── 上限 ──
    (
        "SQL の長さの上限ちょうどを断る",
        M,
        "    if script.chars().count() > MAX_SQL_CHARS {",
        "    if script.chars().count() >= MAX_SQL_CHARS {",
    ),
    (
        "文の数の上限ちょうどを断る",
        M,
        "    if statements.len() > MAX_STATEMENTS {",
        "    if statements.len() >= MAX_STATEMENTS {",
    ),
    (
        "行の上限を 1 つ増やす",
        M,
        "pub const MAX_ROWS: i64 = 5_000;",
        "pub const MAX_ROWS: i64 = 5_001;",
    ),
    (
        "打ち切りの秒の上限を 1 つ増やす",
        M,
        "pub const MAX_TIMEOUT_SECONDS: i64 = 120;",
        "pub const MAX_TIMEOUT_SECONDS: i64 = 121;",
    ),
    (
        "上限ちょうどの行数でも切ったことにしない（1 行多く読まない）",
        M,
        "conn.fetch_rows(&statement, limit + 1, timeout)",
        "conn.fetch_rows(&statement, limit, timeout)",
    ),
    (
        "1 セルの表示の上限ちょうどでも切る",
        C,
        "    if text.chars().count() <= MAX_CELL_CHARS {",
        "    if text.chars().count() < MAX_CELL_CHARS {",
    ),
    # ── 列の型の名前 ──
    (
        "配列の型の名前を「中の型[]」の形にしない",
        T,
        "    format!(\"{}[]\", typname.strip_prefix('_').unwrap_or(typname))",
        "    typname.to_string()",
    ),
    (
        "line を配列の名前にする（asyncpg が pg_type を調べない型の一覧から外す）",
        T,
        "const ELEMENT_BUT_NOT_ARRAY: [u32; 5] = [19, 600, 601, 603, 628];",
        "const ELEMENT_BUT_NOT_ARRAY: [u32; 4] = [19, 600, 601, 603];",
    ),
    (
        "表に無い型の名前を引くとき、typelem を見ない",
        P,
        "        let has_element = matches!(row.get(1), Some((_, PyValue::Bool(true))));",
        "        let has_element = matches!(row.get(1), Some((_, PyValue::Bool(false))));",
    ),
    # ── 打ち切り ──
    (
        "起動の設定に statement_timeout を入れない",
        P,
        "    if let Some(ms) = timeout_ms.filter(|ms| *ms != 0) {",
        "    if let Some(ms) = timeout_ms.filter(|ms| *ms == 0) {",
    ),
    (
        "手元の時間切れで Postgres に止める依頼を送らない",
        W,
        "    async fn after_timeout(&mut self) {\n        self.cancel().await;\n",
        "    async fn after_timeout(&mut self) {\n",
    ),
]
