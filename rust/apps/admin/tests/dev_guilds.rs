//! 開発者パネルの概要に出す Bot のサーバーの一覧の使い回し（`sycs_admin::dev::guilds`）。偽物の Discord に届いた
//! 要求の数と、返る一覧を確かめる。

mod support;

use serde_json::{Value, json};
use sycs_admin::auth::{Discord, DiscordConfig};
use sycs_admin::dev::GUILDS_PATH;
use sycs_admin::dev::guilds::GuildList;

use support::FakeDiscord;

const START: f64 = 1_780_000_000.25;

fn discord(fake: &FakeDiscord) -> Discord {
    let config = DiscordConfig {
        bot_token: "guilds-test-token".to_string(),
        ..DiscordConfig::from_lookup(|_| None)
    };
    Discord::new(config, fake.api_base()).unwrap()
}

/// 一覧の答え方を決める（届いた要求の控えは空になる）。
fn answers(fake: &FakeDiscord, answer: Value) {
    let mut script = json!({});
    script[format!("GET {GUILDS_PATH}")] = answer;
    fake.script(&script);
}

fn refused() -> Value {
    json!({
        "status": 429,
        "json": {"message": "You are being rate limited.", "retry_after": 0.4, "global": false},
        "headers": {"Retry-After": "1"}
    })
}

/// 1 分は Discord に尋ねずに同じ一覧を返し、1 分たったら尋ね直して新しい一覧にする。
#[tokio::test]
async fn the_list_is_kept_for_a_minute() {
    let fake = FakeDiscord::start().await;
    let discord = discord(&fake);
    let list = GuildList::default();
    let (one, two) = (json!([{"id": "1"}]), json!([{"id": "1"}, {"id": "2"}]));

    answers(&fake, json!({"json": one}));
    assert_eq!(list.fetch(&discord, &|| START).await, Some(one.clone()));
    assert_eq!(fake.take().len(), 1);

    answers(&fake, json!({"json": two}));
    assert_eq!(list.fetch(&discord, &|| START + 59.0).await, Some(one));
    assert_eq!(fake.take().len(), 0);
    assert_eq!(
        list.fetch(&discord, &|| START + 60.0).await,
        Some(two.clone())
    );
    assert_eq!(fake.take().len(), 1);
    // 時計が戻ったら、いつ取ったものか分からないので尋ね直す。
    assert_eq!(list.fetch(&discord, &|| START).await, Some(two));
    assert_eq!(fake.take().len(), 1);
}

/// 断られたら前に取れた一覧を出し、覚えた時刻は進めない（次も尋ね直す）。一度も取れていなければ `None`。
#[tokio::test]
async fn a_refusal_falls_back_to_the_last_list() {
    let fake = FakeDiscord::start().await;
    let discord = discord(&fake);
    let list = GuildList::default();
    let guilds = json!([{"id": "1"}]);

    answers(&fake, refused());
    assert_eq!(list.fetch(&discord, &|| START).await, None);

    answers(&fake, json!({"json": guilds}));
    assert_eq!(list.fetch(&discord, &|| START).await, Some(guilds.clone()));

    answers(&fake, refused());
    for _ in 0..2 {
        assert_eq!(
            list.fetch(&discord, &|| START + 3600.0).await,
            Some(guilds.clone())
        );
        assert_eq!(fake.take().len(), 1);
    }
}

/// 同時に開いても、Discord に尋ねるのは 1 回だけ。
#[tokio::test]
async fn requests_at_the_same_time_ask_once() {
    let fake = FakeDiscord::start().await;
    let discord = discord(&fake);
    let list = GuildList::default();
    let guilds = json!([{"id": "1"}]);

    answers(&fake, json!({"json": guilds, "delay": 0.05}));
    let clock = || START;
    let (first, second) =
        tokio::join!(list.fetch(&discord, &clock), list.fetch(&discord, &clock));
    assert_eq!(first, Some(guilds.clone()));
    assert_eq!(second, Some(guilds));
    assert_eq!(fake.take().len(), 1);
}

/// 並びでない答えはそのまま返すが、覚えない。
#[tokio::test]
async fn an_odd_answer_is_not_kept() {
    let fake = FakeDiscord::start().await;
    let discord = discord(&fake);
    let list = GuildList::default();
    let odd = json!({"message": "?"});

    answers(&fake, json!({"json": odd}));
    for _ in 0..2 {
        assert_eq!(list.fetch(&discord, &|| START).await, Some(odd.clone()));
        assert_eq!(fake.take().len(), 1);
    }
}
