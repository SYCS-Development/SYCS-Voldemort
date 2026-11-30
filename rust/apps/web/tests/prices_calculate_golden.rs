//! 値段の計算（`GET /api/prices/calculate`）と、その前後で効く層（入力の検証と 422 の言葉・最新の値段と計算のキャッシュ・
//! レート制限の 2 つの枠と数える相手・許すホスト・見出し・405・404・500）が、本物の Python の Web と同じ答えを返すこと。
//!
//! 基準は `fixtures/prices_calculate/expected.json`（generate.py が本物の `webapp.app` を TestClient で叩いて作った。
//! 例は cases.json）。比べ方は `support` の説明のとおり。

mod support;

/// 基準の例を 1 つ残らず回して、Python と同じ答え（状態・見出し・本文・置き場への呼び出し）になること。
#[tokio::test]
async fn calculate_answers_like_python() {
    let data = support::expected("prices_calculate");
    assert_eq!(
        support::case_names(&data),
        support::document_names("prices_calculate"),
        "基準が例の文書（cases.json）と違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
    );
    let (wrong, cases, steps) = support::run_document(&data).await;
    assert_eq!((cases, steps), support::counts(&data));
    assert!(cases > 0 && steps >= cases, "基準に例が無い");
    support::finish(&wrong);
}
