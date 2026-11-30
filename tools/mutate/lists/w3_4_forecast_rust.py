"""W3-4（貴金属の公開サイトの予測の計算。rust/apps/web/src/forecast/）の Rust の変異。

予測の計算は Python と同じ答え（数のビット・根拠の文・鍵の並び）を返すこと（基準
rust/apps/web/tests/fixtures/forecast_pure/ と tests/forecast_pure_golden.rs）を、module の中の単体テストと合わせて
確かめている。そのどれかが、下の壊れをそれぞれ捕まえること。どれも「素直に書くとこうなる」形の間違い（f64 の丸め・
安定でない並べ替え・境目の等号・Python の min/max の向き）にしてある。
"""

KIND = "rust"
M = "rust/apps/web/src/forecast/pymath.rs"
S = "rust/apps/web/src/forecast/series.rs"
F = "rust/apps/web/src/forecast/models.rs"
U = "rust/apps/web/src/forecast/utils.rs"
MUTS = [
    ("変異なし（通るはず）", M, "    if b < a { b } else { a }", "    if b < a { b } else { a }"),
    (
        "min で等しいときに後ろの値を返す（-0.0 と 0.0 の向きが変わる）",
        M,
        "    if b < a { b } else { a }",
        "    if b <= a { b } else { a }",
    ),
    (
        "round(x, n) を、10^n 倍して丸めて戻す f64 の計算にする（0.125 が 0.13 になる）",
        M,
        '    let text = format!("{x:.ndigits$}");\n    text.parse().unwrap_or(x)',
        "    let scale = 10f64.powi(ndigits as i32);\n    (x * scale).round() / scale",
    ),
    (
        "sum の補正を最後に足さない（3.12 より前の素直な和）",
        M,
        "        total += compensation;",
        "        total += 0.0;",
    ),
    (
        "sum の最初の -0.0 を 0.0 にしない",
        M,
        "    let mut total = if first == 0.0 { 0.0 } else { first };",
        "    let mut total = first;",
    ),
    ("fsum の偶数への丸めの直しをしない", M, "                hi = x;", "                let _ = x;"),
    (
        "median の偶数個で、真ん中の 2 つの片方だけを使う",
        M,
        "    let total = data[i - 1] + data[i];",
        "    let total = data[i] + data[i];",
    ),
    (
        "pstdev の分散から (Σx)² を引かない",
        M,
        "        .minus(&total.times(&total))",
        "        .minus(&BigUint::zero())",
    ),
    (
        "平方根の丸めで、ちょうど半分を偶数へではなく切り上げる",
        M,
        "        if remainder > half || (remainder == half && !quotient.is_multiple_of(2)) {",
        "        if remainder >= half {",
    ),
    (
        "0 の偶数乗で、負の 0 の符号を残す",
        M,
        "        return Ok(if is_odd_integer(iw) { iv } else { 0.0 });",
        "        return Ok(iv);",
    ),
    (
        "並べ替えを安定でなくする（等しいものの順が入れ替わる）",
        M,
        "        if before(&right[j], &left[i]) {",
        "        if !before(&left[i], &right[j]) {",
    ),
    (
        "頑健な σ で、経過 1 日のリターンが 10 本未満でも全部のリターンへ戻さない",
        S,
        "    if clean.len() < MIN_SIGMA_SAMPLES {",
        "    if clean.len() < 2 {",
    ),
    (
        "MAD から σ への係数を変える",
        S,
        "pub const MAD_TO_SIGMA: f64 = 1.4826;",
        "pub const MAD_TO_SIGMA: f64 = 1.4825;",
    ),
    (
        "分位点の補間で、上の値を使わない",
        S,
        "    Ok(low * (1.0 - weight) + high * weight)",
        "    Ok(low * (1.0 - weight) + low * weight)",
    ),
    (
        "経験分位点の境目（20 本ちょうど）を正規近似へ回す",
        S,
        "    if raw_samples.len() >= MIN_QUANTILE_SAMPLES {",
        "    if raw_samples.len() > MIN_QUANTILE_SAMPLES {",
    ),
    (
        "7 日リターンから平均を引かずに分位点を取る",
        S,
        "        let centered: Vec<f64> = raw_samples.iter().map(|value| value - mean).collect();",
        "        let centered: Vec<f64> = raw_samples.iter().map(|value| value - 0.0).collect();",
    ),
    (
        "日付を YYYY-MM-DD（10 バイト）だけ読む（3.11 からの YYYYMMDD・週の日付を読まない）",
        S,
        "    if !matches!(bytes.len(), 7 | 8 | 10) {",
        "    if !matches!(bytes.len(), 10) {",
    ),
    (
        "正規分位点の裾の境目を 0.025 にする",
        S,
        "    let (plow, phigh) = (0.02425, 1.0 - 0.02425);",
        "    let (plow, phigh) = (0.025, 1.0 - 0.025);",
    ),
    (
        "欠けを 1 日あきから数える",
        S,
        "        .filter(|pair| (pair[1].0 - pair[0].0).num_days() > 1)",
        "        .filter(|pair| (pair[1].0 - pair[0].0).num_days() >= 1)",
    ),
    (
        "β の推定に要る本数の境目（40 ちょうど）で既定へ戻す",
        F,
        "    if (common.len() as i64) < config.fx_beta_min_samples {",
        "    if (common.len() as i64) <= config.fx_beta_min_samples {",
    ),
    (
        "履歴 60 点ちょうどに +0.10 を付けない",
        F,
        "    if fit.history_points >= 60 {",
        "    if fit.history_points > 60 {",
    ),
    (
        "答え合わせの実績が無いときに、信頼度を 0.75 までに抑えない",
        F,
        "        confidence = py_min(confidence, config.confidence_cap_without_accuracy);",
        "        confidence = py_min(confidence, 1.0);",
    ),
    (
        "中心の傾きを ±0.15%/日 に丸めない",
        F,
        "    let tilt = clamp(raw_tilt, -config.tilt_max_per_day, config.tilt_max_per_day);",
        "    let tilt = raw_tilt;",
    ),
    (
        "signal の行を、効いた順（大きい順）ではなく小さい順に並べる",
        F,
        "    let descending = |a: &DriverRow, b: &DriverRow| magnitude(a) > magnitude(b);",
        "    let descending = |a: &DriverRow, b: &DriverRow| magnitude(a) < magnitude(b);",
    ),
    ("被覆率のずれを、引かずに足す", F, "    -clamp(gap * 0.5, 0.0, 0.15)", "    clamp(gap * 0.5, 0.0, 0.15)"),
    (
        "前日差を、前の日の中心ではなく今の値段から取る",
        F,
        "            delta_from_previous: py_round(center - previous_center, 2),",
        "            delta_from_previous: py_round(center - start_price, 2),",
    ),
    (
        "区間を √(日/horizon) ではなく線形に広げる",
        F,
        "        let scale = py_sqrt(offset as f64 / horizon_days as f64)?;",
        "        let scale = offset as f64 / horizon_days as f64;",
    ),
    (
        "clip_text の max_chars が 0 のとき、Python のスライス（[:-1]）にしない",
        U,
        "    let stop = max_chars.checked_sub(1).unwrap_or(length - 1);",
        "    let stop = max_chars.checked_sub(1).unwrap_or(0);",
    ),
    (
        "float() の _ の決まり（数字と数字の間だけ）を見ずに全部落とす",
        U,
        "        without_underscores(&ascii)?",
        "        ascii.replace('_', \"\")",
    ),
]
