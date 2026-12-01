"""k3s へ向けた順番 1（土台）: 担当を 1 つに決める仕組み（rust/crates/sycs-core/src/leader.rs。もとは公開サイトの
background.rs にあった advisory lock）の Rust の変異。

本物の Postgres での取り合い・引き継ぎ・取り直し（rust/crates/sycs-core/tests/leader_pg.rs）と、届かない DB での
振る舞い（leader.rs のユニットテスト）が、下の壊れをそれぞれ捕まえること。公開サイトでの使われ方
（rust/apps/web/tests/background_pg.rs）は、sycs-core の変異では回らない（tools/mutate/run.py は sycs-core と Bot の
テストを回す）ので、ここでは sycs-core のテストだけで捕まえる。
"""

KIND = "rust"
L = "rust/crates/sycs-core/src/leader.rs"
MUTS = [
    (
        "変異なし（通るはず）",
        L,
        "    Ok(acquired.then_some(conn))",
        "    Ok(acquired.then_some(conn))",
    ),
    (
        "ロックを取れなかったのに、取れたことにする",
        L,
        "    Ok(acquired.then_some(conn))",
        "    Ok(Some(conn))",
    ),
    (
        "持っていた接続が切れていたのに、失ったことを知らせずに取り直しへ進む（仕事が止まらない）",
        L,
        "            role.on_lost();",
        "            {}",
    ),
    (
        "答えが誤りでも、接続は生きているとみなす",
        L,
        "        matches!(tokio::time::timeout(ALIVE_TIMEOUT, alive).await, Ok(Ok(_)))",
        "        matches!(tokio::time::timeout(ALIVE_TIMEOUT, alive).await, Ok(_))",
    ),
    (
        "切れた接続から取り直したのを、引き継ぎとして知らせる（降りたことも知らせない）",
        L,
        "            true\n        } else {\n            false\n        };",
        "            false\n        } else {\n            false\n        };",
    ),
    (
        "持っていなかったのに、取れなかったときに「降りた」と知らせる",
        L,
        "            if was_holding {",
        "            if true {",
    ),
]
