"""W3-8（貴金属の公開サイトの Web Push の送り方と日次の配信。rust/apps/web の src/webpush/）の Rust の変異。

暗号が RFC 8291 の付録 A の値と同じになること（src/webpush/ece.rs のテスト）、送り方が本物の pywebpush 2.5.0・py_vapid
1.9.6・http_ece 1.2.1 と同じ要求・同じ答えになること（基準 rust/apps/web/tests/fixtures/webpush/。偽物の Push サービスに
当てる。tests/webpush_golden.rs）、日次の配信と起動時のテストが本物の webapp/app.py と同じ要求・同じ表になること（基準
push_dispatch_pg/。CI の Postgres に当てる。tests/push_dispatch_pg_golden.rs）、と各ファイルのユニットテストを
確かめている。そのどれかが、下の壊れをそれぞれ捕まえること。

置き換える前の文は、rustfmt で形が変わりにくい短い行か、行の中の一部分にした（警告の出る置き換えも避けた）。
"""

KIND = "rust"
E = "rust/apps/web/src/webpush/ece.rs"
J = "rust/apps/web/src/webpush/jwt.rs"
S = "rust/apps/web/src/webpush/send.rs"
D = "rust/apps/web/src/webpush/dispatch.rs"
T = "rust/apps/web/src/webpush/store.rs"
MUTS = [
    (
        "変異なし（通るはず）",
        E,
        "const OVERHEAD: usize = 1 + TAG_LENGTH;",
        "const OVERHEAD: usize = 1 + TAG_LENGTH;",
    ),
    (
        "最後のレコードと途中のレコードの区切りを逆にする",
        E,
        "plain.push(if last { LAST_DELIMITER } else { DELIMITER });",
        "plain.push(if last { DELIMITER } else { LAST_DELIMITER });",
    ),
    (
        "IKM の info を送り手 ‖ 受け手の順にする（RFC 8291 は受け手が先）",
        E,
        "    info.extend_from_slice(receiver_public);\n    info.extend_from_slice(sender_public);",
        "    info.extend_from_slice(sender_public);\n    info.extend_from_slice(receiver_public);",
    ),
    (
        "nonce とレコードの番号の XOR を 1 つずらす",
        E,
        "(u64::from_be_bytes(mask) ^ counter)",
        "(u64::from_be_bytes(mask) ^ counter.wrapping_add(1))",
    ),
    (
        "IKM の HKDF に auth の半分しか使わない",
        E,
        "Hkdf::<Sha256>::new(Some(auth_secret), shared)",
        "Hkdf::<Sha256>::new(Some(&auth_secret[..auth_secret.len() / 2]), shared)",
    ),
    (
        "切れ目ちょうどで終わる平文の最後のレコードを、最後として閉じない",
        E,
        "        let last = start.saturating_add(chunk) >= content.len();\n"
        "        let mut plain = Vec::with_capacity(end - start + 1);",
        "        let last = start.saturating_add(chunk) > content.len();\n"
        "        let mut plain = Vec::with_capacity(end - start + 1);",
    ),
    (
        "JWT の claims の ASCII 以外を逃がさない（py_vapid は ensure_ascii の既定）",
        J,
        "    ensure_ascii: true,",
        "    ensure_ascii: false,",
    ),
    (
        "exp を 24 時間先にする（pywebpush は 12 時間）",
        J,
        "pub const EXPIRY_SECONDS: i64 = 12 * 60 * 60;",
        "pub const EXPIRY_SECONDS: i64 = 24 * 60 * 60;",
    ),
    (
        "aud の後ろに / を付ける",
        J,
        'Ok(format!("{}://{netloc}", url_scheme(endpoint)))',
        'Ok(format!("{}://{netloc}/", url_scheme(endpoint)))',
    ),
    (
        "aud のポートに Unicode の数字を受けない（Python の \\d は受ける）",
        J,
        "digits.chars().all(|c| python_chars::is(Class::Digit, c))",
        "digits.chars().all(|c| c.is_ascii_digit() && python_chars::is(Class::Digit, c))",
    ),
    (
        "sub の形を確かめない（空でなければ通す）",
        J,
        "    if !is_valid_vapid_subject(&keys.subject) {",
        "    if !is_valid_vapid_subject(&keys.subject) && keys.subject.is_empty() {",
    ),
    (
        "410 の購読を消さない",
        S,
        "Some(404 | 410)",
        "Some(404)",
    ),
    (
        "202 を失敗にする",
        S,
        "if status.as_u16() > 202 {",
        "if status.as_u16() >= 202 {",
    ),
    (
        "TTL を 60 秒にする（pywebpush の既定は 0）",
        S,
        'request.header("ttl", "0")',
        'request.header("ttl", "60")',
    ),
    (
        "p256dh が 65 バイトより短くても断らない",
        S,
        "        if receiver.len() != 65 {",
        "        if receiver.len() > 65 {",
    ),
    (
        "鍵のファイルが読めないときを、VapidException ではなく想定外にする",
        S,
        "if from_file => return Outcome::Vapid(error.0)",
        "if from_file => return Outcome::Unexpected(error.0)",
    ),
    (
        "定期の仕事（時刻を見ない）と起動時（時刻を守る）を逆にする",
        D,
        "        if enforce_schedule_time {",
        "        if !enforce_schedule_time {",
    ),
    (
        "前日差の絶対値が同じなら、後の金属を選ぶ",
        D,
        "compare_magnitude(&delta, &current.delta) == Ordering::Greater",
        "compare_magnitude(&delta, &current.delta) != Ordering::Less",
    ),
    (
        "本文の符号を逆にする（0 以上なら + のはず）",
        D,
        'let sign = if is_negative(&self.delta) { "" } else { "+" };',
        'let sign = if is_negative(&self.delta) { "+" } else { "" };',
    ),
    (
        "送ったあとの書き込みが落ちても、枠を消さない",
        D,
        "            if let Err(release) = self.store.release(dispatch_id).await {",
        "            if let Err(release) = Ok::<(), Crash>(()) {",
    ),
    (
        "404・410 の購読を消す並びに入れない",
        D,
        "            } else if outcome.remove() {",
        "            } else if outcome.ok() {",
    ),
    (
        "STARTUP_TEST_REQUIRE_DOCKER のとき、コンテナの中かを逆に見る",
        D,
        "        if self.require_docker && !in_container() {",
        "        if self.require_docker && in_container() {",
    ),
    (
        "起動時のテストで、届かない購読を消さない",
        D,
        "        self.store.delete_subscriptions(&stale).await?;",
        "        self.store.delete_subscriptions(&[]).await?;",
    ),
    (
        "購読を id の逆の順に読む（Python は並べ替えない）",
        T,
        'auth_key::text FROM push_subscription";',
        'auth_key::text FROM push_subscription ORDER BY id DESC";',
    ),
]
