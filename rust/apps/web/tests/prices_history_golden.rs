//! 値段の履歴（`GET /api/prices/history`）と、その前後で効く層（int・bool・date の検証と 422 の言葉・範囲の計算と
//! 0001 年より前の溢れ・履歴と最新の値段のキャッシュ・既定の枠のレート制限・405・404・500）が、本物の Python の Web と
//! 同じ答えを返すこと。
//!
//! 基準は `fixtures/prices_history/expected.json`（generate.py が本物の `webapp.app` を TestClient で叩いて作った。
//! 例は cases.json）。比べ方は `support` の説明のとおり。置き場への呼び出しは、関数の名前と引数（`load_history` の
//! 日数と `end_date`）まで比べる。

mod support;

/// 基準の例を 1 つ残らず回して、Python と同じ答え（状態・見出し・本文・置き場への呼び出し）になること。
#[tokio::test]
async fn history_answers_like_python() {
    let data = support::expected("prices_history");
    assert_eq!(
        support::case_names(&data),
        support::document_names("prices_history"),
        "基準が例の文書（cases.json）と違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
    );
    let (wrong, cases, steps) = support::run_document(&data).await;
    assert_eq!((cases, steps), support::counts(&data));
    assert!(cases > 0 && steps >= cases, "基準に例が無い");
    support::finish(&wrong);
}
