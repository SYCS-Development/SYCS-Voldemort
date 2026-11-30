//! 純度の一覧（`GET /api/purity/options`）と `/health`、それを通して見る層（経路の引き方〔% を戻す・末尾の改行・受け皿の
//! 予約・405〕・許すホスト〔`*.`・`www.` への付け替え・IPv6〕・レート制限の数える相手〔CF-Connecting-IP・X-Real-IP の
//! 書き方・読めない接続元〕）が、本物の Python の Web と同じ答えを返すこと。
//!
//! 基準は `fixtures/purity_options/expected.json`（generate.py が、許すホストに `www.example.com` と `*.wild.example` を、
//! `TRUST_CF_HEADERS=true` を足した Python の Web を TestClient で叩いて作った。例は cases.json）。比べ方は `support` の
//! 説明のとおり（設定は基準の `env` から組むので、足した環境変数も Rust に効く）。

mod support;

/// 基準の例を 1 つ残らず回して、Python と同じ答えになること（この API は置き場を読まない）。
#[tokio::test]
async fn purity_options_answer_like_python() {
    let data = support::expected("purity_options");
    assert_eq!(
        support::case_names(&data),
        support::document_names("purity_options"),
        "基準が例の文書（cases.json）と違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
    );
    let (wrong, cases, steps) = support::run_document(&data).await;
    assert_eq!((cases, steps), support::counts(&data));
    assert!(cases > 0 && steps >= cases, "基準に例が無い");
    support::finish(&wrong);
}
