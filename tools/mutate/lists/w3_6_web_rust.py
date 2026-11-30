"""W3-6（Web の予測の材料・保存・予測の API。rust/apps/web/src/forecast/ の signals・pyjson・store・service・api）の
Rust の変異。

材料の読み方とプロンプトの文字（基準 rust/apps/web/tests/fixtures/forecast_signals/）、保存・読み出し・答え合わせ
（forecast_store_pg/。CI の Postgres に当てる）、予測の API（forecast_weekly_api/）、作り直しの通し（forecast_e2e/。
Postgres と偽の外のサービス）が、下の壊れをそれぞれ捕まえること。どの変異も、例のどれかで答えが変わる（同じ答えに
なる変異は入れていない。HANDBACK の 4.）。
"""

KIND = "rust"
S = "rust/apps/web/src/forecast/signals.rs"
J = "rust/apps/web/src/forecast/pyjson.rs"
T = "rust/apps/web/src/forecast/store.rs"
V = "rust/apps/web/src/forecast/service.rs"
A = "rust/apps/web/src/forecast/api.rs"
MUTS = [
    (
        "変異なし（通るはず）",
        S,
        "pub const NEWS_LIMIT: usize = 18;",
        "pub const NEWS_LIMIT: usize = 18;",
    ),
    (
        "ニュースを先頭の 20 件まで読む（Python は 18 件）",
        S,
        "pub const NEWS_LIMIT: usize = 18;",
        "pub const NEWS_LIMIT: usize = 20;",
    ),
    (
        "為替の週の変化を 5 つ前と比べる（Python は 6 つ前）",
        S,
        "        dated[dated.len() - 6].1",
        "        dated[dated.len() - 5].1",
    ),
    (
        "為替の日の係数を 7 で割る（Python は 5）",
        S,
        "        daily_factor: weekly_change / 5.0,",
        "        daily_factor: weekly_change / 7.0,",
    ),
    (
        "語の前の境目を見ない（support の up に当たる）",
        S,
        "        if start > 0 && is_word(text[start - 1]) {",
        "        if false {",
    ),
    (
        "AI のスコアを ±2 に丸める（Python は ±1）",
        S,
        "clamp(raw_score, -1.0, 1.0)",
        "clamp(raw_score, -2.0, 2.0)",
    ),
    (
        "0 をまたぐレンジでも、片側を言い切る要約を捨てない",
        S,
        '        "unclear" => has_up || has_down,',
        '        "unclear" => false,',
    ),
    (
        "横ばいの上の端を 0.3% ちょうどで含めない",
        S,
        "upper_pct.abs() <= FORECAST_FLAT_THRESHOLD_PCT",
        "upper_pct.abs() < FORECAST_FLAT_THRESHOLD_PCT",
    ),
    (
        "重なった鍵で、最初の値を残す（Python は最後の値）",
        J,
        "Some(slot) => slot.1 = value,",
        "Some(_) => {}",
    ),
    (
        "NaN を読まない（Python の json.loads は読む）",
        J,
        "            Some('N') if self.literal(\"NaN\") => Ok(PyJson::Float(f64::NAN)),",
        "            Some('N') if false => Ok(PyJson::Float(f64::NAN)),",
    ),
    (
        "整数の桁の上限を 5000 にする（Python は 4300）",
        J,
        "        if digits > INT_MAX_STR_DIGITS {",
        "        if digits > 5000 {",
    ),
    (
        "文字の値を float() で読まない",
        J,
        "        PyJson::Str(text) => python_float_str(text),",
        "        PyJson::Str(_) => None,",
    ),
    (
        "JSON の切り出しを最初の } までにする（Python は最後の }）",
        J,
        "raw.rfind('}')",
        "raw.find('}')",
    ),
    (
        "as_decimal の半分ちょうどを切り捨てる（Python は ROUND_HALF_UP）",
        T,
        "if (coefficient % divisor) * 2 >= divisor {",
        "if (coefficient % divisor) * 2 > divisor {",
    ),
    (
        "保存する行が無くても断らない",
        T,
        '        return Err(JobError::new("RuntimeError", NOTHING_TO_STORE));',
        "        return Ok(());",
    ),
    (
        "同じ（金属, 日）の行で、最初の値を残す（Python は後の値）",
        T,
        "Some(slot) => *slot = row,",
        "Some(_) => {}",
    ),
    (
        "as_of の日の予測も保存する",
        T,
        "forecast_date <= as_of",
        "forecast_date < as_of",
    ),
    (
        "答え合わせの控えの予測の日数を 0 から数える",
        T,
        "            let offset = i32::try_from(index + 1).unwrap_or(i32::MAX);",
        "            let offset = i32::try_from(index).unwrap_or(i32::MAX);",
    ),
    (
        "答え合わせで、予測の誤差と傾き無しの誤差を取り違える",
        T,
        "matched_rows.push((*id, actual.clone(), error_pct, baseline_error_pct, within));",
        "matched_rows.push((*id, actual.clone(), baseline_error_pct, error_pct, within));",
    ),
    (
        "傾き無しの誤差が 0 の金属にも、傾きの実績を作る",
        T,
        "if base == 0.0 || *count == 0 {",
        "if *count == 0 {",
    ),
    (
        "生成の時刻のマイクロ秒が 0 でも .000000 を書く",
        T,
        '    let base = text.strip_suffix(".000000").unwrap_or(text);',
        "    let base = text;",
    ),
    (
        "保存した日数と同じ days でも切り直す",
        T,
        "if i128::from(days) >= horizon {",
        "if i128::from(days) > horizon {",
    ),
    (
        "空の要約も payload に入れる",
        V,
        "if !text.is_empty()",
        "if true",
    ),
    (
        "days の上限を 8 にする（Python は 7）",
        A,
        "pub const MAX_DAYS: i64 = 7;",
        "pub const MAX_DAYS: i64 = 8;",
    ),
    (
        "予測のキャッシュの鍵に days を入れない",
        A,
        '    let cache_key = format!("forecast:{}:{days}", iso(app.clock().today_jst()));',
        '    let cache_key = format!("forecast:{}", iso(app.clock().today_jst()));',
    ),
]
