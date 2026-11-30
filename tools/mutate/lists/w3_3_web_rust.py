"""W3-3（貴金属の公開サイトの相場の読み方と履歴。rust/apps/web）の Rust の変異。

/api/prices/history が Python の Web と同じ答えを返すこと（基準 rust/apps/web/tests/fixtures/prices_history/）、
Postgres の読み方が Python の snapshot_service と同じ答えを返すこと（基準 store_pg/。CI の Postgres に当てる。
tests/store_pg_golden.rs）、表の版の確かめ・接続先・date の読み方（ユニットテスト）を確かめている。そのどれかが、
下の壊れをそれぞれ捕まえること。
"""

KIND = "rust"
H = "rust/apps/web/src/history.rs"
S = "rust/apps/web/src/store_pg.rs"
D = "rust/apps/web/src/db.rs"
T = "rust/apps/web/src/dates.rs"
Q = "rust/apps/web/src/params.rs"
P = "rust/apps/web/src/prices.rs"
MUTS = [
    (
        "変異なし（通るはず）",
        H,
        "    let custom = start.is_some() || end.is_some();",
        "    let custom = start.is_some() || end.is_some();",
    ),
    (
        "start と end の両方があるときだけ任意の範囲にする",
        H,
        "    let custom = start.is_some() || end.is_some();",
        "    let custom = start.is_some() && end.is_some();",
    ),
    (
        "終わりだけの任意の範囲を 365 日前から始める（Python は 364 日前）",
        H,
        "pub const CUSTOM_DEFAULT_SPAN: i64 = 364;",
        "pub const CUSTOM_DEFAULT_SPAN: i64 = 365;",
    ),
    (
        "逆の順の範囲を入れ替えない",
        H,
        "        std::mem::swap(&mut range_start, &mut range_end);",
        "        let _ = (&mut range_start, &mut range_end);",
    ),
    (
        "入れ替えたあとの終わりを、もう一度今日にしない",
        H,
        "    range_end = range_end.min(today);",
        "    range_end = range_end.min(range_end);",
    ),
    (
        "任意の範囲の長さの上限を 3651 日にする（Python は 3650 日）",
        H,
        "pub const CUSTOM_MAX_SPAN: i64 = 3649;",
        "pub const CUSTOM_MAX_SPAN: i64 = 3650;",
    ),
    (
        "all のときの日数を 7 日より短くもする",
        H,
        "            span.saturating_add(1).clamp(MIN_DAYS, MAX_DAYS)",
        "            span.saturating_add(1).clamp(1, MAX_DAYS)",
    ),
    (
        "all のキャッシュの鍵に日数を入れる（Python は all の 1 つだけ）",
        H,
        '            "all".to_string()',
        "            range.days.to_string()",
    ),
    (
        "all でなくても最古の日を読む",
        H,
        "        let earliest = if all_time {",
        "        let earliest = if true {",
    ),
    (
        "履歴を日付の新しい順に読む",
        S,
        '    ORDER BY snapshot_date ASC, id ASC";',
        '    ORDER BY snapshot_date DESC, id ASC";',
    ),
    (
        "期間の始めの日を含めない",
        S,
        "    WHERE snapshot_date >= $1::date AND snapshot_date <= $2::date \\",
        "    WHERE snapshot_date > $1::date AND snapshot_date <= $2::date \\",
    ),
    (
        "期間の始めを days - 1 日前ではなく days 日前にする",
        S,
        "        let start = minus_days(end_date, days - 1)?;",
        "        let start = minus_days(end_date, days)?;",
    ),
    (
        "最新の行を、金属ごとの最大ではなく最小の日付で選ぶ",
        S,
        "    JOIN (SELECT metal_key, max(snapshot_date) AS latest_date \\",
        "    JOIN (SELECT metal_key, min(snapshot_date) AS latest_date \\",
    ),
    (
        "表にだけある金属を履歴から落とす",
        S,
        "                None => history.push((metal_key, vec![point])),",
        "                None => drop((metal_key, point)),",
    ),
    (
        "いちばん古い日ではなく新しい日を読む",
        S,
        "    \"SELECT to_char(min(snapshot_date), 'YYYY-MM-DD') FROM metal_price_daily\";",
        "    \"SELECT to_char(max(snapshot_date), 'YYYY-MM-DD') FROM metal_price_daily\";",
    ),
    (
        "値段の numeric を 2 桁に丸めて読む（Python の str(Decimal) は 4 桁のまま）",
        S,
        "    m.price_per_gram::text, m.delta_from_previous::text \\",
        "    round(m.price_per_gram, 2)::text, m.delta_from_previous::text \\",
    ),
    (
        "alembic_version に行があれば、版を見ずに定期の仕事を許す",
        D,
        "    if versions == [EXPECTED_REVISION] {",
        "    if !versions.is_empty() {",
    ),
    (
        "版を確かめられなかったときも定期の仕事を許す",
        D,
        "        Err(e) => {\n            error!(",
        "        Err(e) => {\n            return true;\n            error!(",
    ),
    # 「2 月をいつも 29 日まで受ける（うるう年を見ない）」は入れない。月ごとの日数の確かめを通っても、そのあとの
    # chrono（NaiveDate::from_ymd_opt）が 2026-02-29 を同じ誤り（OutOfRangeDay）で断るので、答えが変わらない
    # （2026-11-30 に回して、捕まらずに分かった）。
    (
        "0 時ちょうどかを見るときに、秒の小数を見ない",
        T,
        "    Ok(hour == 0 && minute == 0 && second == 0 && micros == 0)",
        "    Ok(hour == 0 && minute == 0 && second == 0)",
    ),
    (
        "日付と時刻の区切りに空白を受けない",
        T,
        "    if !matches!(bytes.get(10), Some(b'T' | b't' | b' ' | b'_')) {",
        "    if !matches!(bytes.get(10), Some(b'T' | b't' | b'_')) {",
    ),
    (
        "bool の on を真として読まない",
        Q,
        '    const TRUE: [&str; 5] = ["t", "y", "on", "yes", "true"];',
        '    const TRUE: [&str; 5] = ["t", "y", "no", "yes", "true"];',
    ),
    (
        "int の ge を「より大きい」で比べる（7 日を断る）",
        Q,
        "            Self::Small(value) => *value >= bound,",
        "            Self::Small(value) => *value > bound,",
    ),
    (
        "0000 年の日付を、断らずに受ける",
        Q,
        "        Ok(date) if dates::in_python_range(date) => Some(date),",
        "        Ok(date) if true => Some(date),",
    ),
    (
        "+ の付いた小数を、UNIX 時刻として読まない",
        T,
        "        [b'+', first, rest @ ..] | [first, rest @ ..] => (false, *first, rest),\n"
        "        [] => return IntFloat::Err,",
        "        [first, rest @ ..] => (false, *first, rest),\n        [] => return IntFloat::Err,",
    ),
    (
        "答え用の最新の値段の前日差に、値段を入れる",
        P,
        '        let delta = python_float(item.get("delta_from_previous"))?;',
        '        let delta = python_float(item.get("price_per_gram"))?;',
    ),
]
