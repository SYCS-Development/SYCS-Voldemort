//! 管理画面からの依頼（`dev_signal` 表）を巡回して実行する。Python の `events/background_tasks.py` の
//! `_process_dev_signals` と `_handle_dev_signal` にあたる。
//!
//! 取り出しは `sycs_core::signals::claim`（取り出すと同時に消える）。どの処理にも当たらない
//! 依頼は**必ず警告を出す。** 黙って消えると「受信」「完了」のログだけが残り、何も実行されない
//! まま成功に見える（Python で実際にあった）。
//!
//! 表は Bot も作る（巡回の最初に。Python の `claim` の頭の `_ensure_table`）。作るのが管理画面だけだと、空の DB では
//! 管理画面に一度触るまで、巡回のたびに「取り出せませんでした」の警告が出続けた。
//!
//! 1 件ずつ別のタスクで走らせて、終わるのを待つ（順番は置かれた順のまま）。どれかが途中で落ちても（パニック）、
//! 巡回は止めずに次の依頼へ進む（Python の 1 件ごとの `try`）。

use std::future::Future;
use std::time::Duration;

use sqlx::PgPool;
use sycs_core::signals::{self, Signal};
use tracing::{error, info, warn};

use crate::dev_test_notify;

/// 巡回の間隔。Python の dev_signal_task と同じ 30 秒。
pub const INTERVAL: Duration = Duration::from_secs(30);

/// 管理画面が置く依頼の用途名（Python の webapp_admin/api/dev.py の VALID_TASKS と、
/// 通知テストの `test_*`・地震リプレイ）。
pub const KNOWN_TASKS: &[&str] = &[
    "news_feeds",
    "sticky",
    "djaudio_cache",
    "earthquake_reconnect",
    "user_state_repair",
    "eq_replay",
];

/// Rust に移した用途。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    /// スティッキーの指示（貼る・消す）をいま片付ける。
    Sticky,
    /// ニュースをいま巡回する（`interval` が経ったフィードだけ。Python と同じ）。
    NewsFeeds,
    /// 地震の電文の受け取りをつなぎ直す。
    EarthquakeReconnect,
    /// 地震の電文を、本番と同じ経路で流し直す（中身は依頼の `payload`）。
    EqReplay,
    /// DJAudio の期限切れのファイルをいま消す。
    DjaudioCache,
    /// 利用者の状態を、全部のサーバーで突き合わせ直して直す（開発者パネルの「ユーザー状態DBの自動修復を今すぐ実行」）。
    UserStateRepair,
    /// 通知テスト（用途名は `test_<種類>`。送り先は依頼の `payload`）。
    TestNotify(dev_test_notify::Kind),
}

/// 1 件をどう扱ったか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// 移した用途なので実行する。
    Run(Task),
    /// 管理画面が置く用途だが、まだ Rust に移していない（いまは無い。管理画面に用途を足して、ここへ足し忘れたとき）。
    NotPortedYet,
    /// 知らない用途（打ち間違いか、実装漏れ。知らない種類の通知テストも）。
    Unknown,
}

/// 用途名から扱いを決める（用途を移すたびにここへ足す）。
pub fn route(task: &str) -> Outcome {
    match task {
        "sticky" => Outcome::Run(Task::Sticky),
        "news_feeds" => Outcome::Run(Task::NewsFeeds),
        "earthquake_reconnect" => Outcome::Run(Task::EarthquakeReconnect),
        "eq_replay" => Outcome::Run(Task::EqReplay),
        "djaudio_cache" => Outcome::Run(Task::DjaudioCache),
        "user_state_repair" => Outcome::Run(Task::UserStateRepair),
        t => match t
            .strip_prefix("test_")
            .and_then(dev_test_notify::Kind::from_name)
        {
            Some(kind) => Outcome::Run(Task::TestNotify(kind)),
            None if KNOWN_TASKS.contains(&t) => Outcome::NotPortedYet,
            None => Outcome::Unknown,
        },
    }
}

/// 取り出した依頼 1 件を受け取ったことを残し、扱いを決める。実行しないものはここで警告を出す。
fn handle_one(signal: &Signal) -> Outcome {
    info!(task = %signal.task, id = signal.id, "管理画面からの依頼を受け取りました");
    let outcome = route(&signal.task);
    match outcome {
        Outcome::Run(_) => {}
        Outcome::NotPortedYet => warn!(
            task = %signal.task,
            "まだ Rust に移していない用途なので何もしませんでした（依頼は消えています）"
        ),
        Outcome::Unknown => match signal.task.strip_prefix("test_") {
            // Python の `_signal_test_notify` と同じ文（管理画面は知っている種類しか置かないので、ふつうは出ない）。
            Some(kind) => warn!("未知の通知テストなので何もしませんでした: {kind}"),
            None => warn!(task = %signal.task, "未知のシグナルなので何もしませんでした"),
        },
    }
    outcome
}

/// 取り出した依頼を順に扱い、ログを残す。扱いの結果を返す（テストで確かめるため）。
pub fn handle_all(batch: &[Signal]) -> Vec<Outcome> {
    batch.iter().map(handle_one).collect()
}

/// 実行した 1 件がどう終わったか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ran {
    /// 最後まで走った。
    Completed,
    /// 途中で落ちた（パニック）。巡回は止めずに次の依頼へ進んだ。
    Crashed,
}

/// 取り出した依頼を、置かれた順に 1 件ずつ実行する。依頼ごとに、実行したならどう終わったか（実行しない用途は
/// `None`）を返す。
///
/// 1 件ずつ別のタスクで走らせて、終わるのを待つ（並べて走らせない。同じ用途が複数溜まっていることがあり、順が
/// 入れ替わると噛み合わない）。落ちても（パニック）巡回のタスクごと終わらせない（Python の `_process_dev_signals` の
/// 1 件ごとの `try`。ニュースの巡回と同じ守り方）。そのまま待つと、1 件のパニックで巡回が終わり、Bot を
/// 再起動するまで、どの依頼も実行されなくなる。
pub async fn run_batch<F, Fut>(batch: &[Signal], run: &F) -> Vec<Option<Ran>>
where
    F: Fn(Task, String) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let mut ran = Vec::with_capacity(batch.len());
    for signal in batch {
        let Outcome::Run(task) = handle_one(signal) else {
            ran.push(None);
            continue;
        };
        let job = tokio::spawn(run(task, signal.payload.clone()));
        match job.await {
            Ok(()) => {
                info!(task = %signal.task, id = signal.id, "管理画面からの依頼を終えました");
                ran.push(Some(Ran::Completed));
            }
            Err(e) => {
                // パニックなどの拾えなかった失敗（バグ）。
                error!(
                    task = %signal.task,
                    id = signal.id,
                    "管理画面からの依頼の実行が途中で落ちました（次の依頼へ進みます）: {e}"
                );
                ran.push(Some(Ran::Crashed));
            }
        }
    }
    ran
}

/// 巡回 1 回ぶん。表をまだ確かめていなければ確かめて（無ければ作り）、依頼を取り出して実行する。
///
/// 表を作れなかった・取り出せなかったときは `Err`（取り出しと削除は同じ文なので、取り出せなかった依頼は表に
/// 残っている）。表を作れなかったときは `table_ready` を立てず、次の回にまた作る（Python の `_ensure_table` も、
/// 作れたときだけ覚える）。
pub async fn poll_once<F, Fut>(
    pool: &PgPool,
    table_ready: &mut bool,
    run: &F,
) -> Result<Vec<Option<Ran>>, sqlx::Error>
where
    F: Fn(Task, String) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    if !*table_ready {
        signals::ensure_table(pool).await?;
        *table_ready = true;
    }
    let batch = signals::claim(pool, signals::CLAIM_BATCH).await?;
    Ok(run_batch(&batch, run).await)
}

/// 止められるまで巡回する。移した用途は `run` で実行する（依頼の中身 `payload` も渡す）。データベースに届かなければ
/// 警告を出して次の巡回で取り直す（表を作るところも、取り出すところも。Python は表を作るのも `claim` の中なので、
/// どちらも同じ文になる）。
pub async fn run_forever<F, Fut>(pool: PgPool, run: F)
where
    F: Fn(Task, String) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let mut table_ready = false;
    loop {
        if let Err(e) = poll_once(&pool, &mut table_ready, &run).await {
            warn!("シグナルを取り出せませんでした（次の巡回で取り直します）: {e}");
        }
        tokio::time::sleep(INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::dev_test_notify::Kind;

    fn signal(task: &str) -> Signal {
        Signal {
            id: 1,
            task: task.into(),
            payload: "{}".into(),
        }
    }

    /// 管理画面が置く用途は全部実行し、通知テストは種類ごとに実行し、それ以外は「未知」。
    ///
    /// 区別しないと、移し忘れ（いつか移す）と打ち間違い（直す）の見分けが付かない。
    #[test]
    fn every_admin_task_runs_and_others_are_unknown() {
        assert_eq!(route("sticky"), Outcome::Run(Task::Sticky));
        assert_eq!(route("news_feeds"), Outcome::Run(Task::NewsFeeds));
        assert_eq!(route("djaudio_cache"), Outcome::Run(Task::DjaudioCache));
        assert_eq!(route("eq_replay"), Outcome::Run(Task::EqReplay));
        assert_eq!(
            route("earthquake_reconnect"),
            Outcome::Run(Task::EarthquakeReconnect)
        );
        assert_eq!(
            route("user_state_repair"),
            Outcome::Run(Task::UserStateRepair)
        );
        for kind in Kind::ALL {
            assert_eq!(
                route(&format!("test_{}", kind.name())),
                Outcome::Run(Task::TestNotify(*kind))
            );
        }
        // 管理画面の用途は、もう 1 つも「まだ移していない」に落ちない。
        for task in KNOWN_TASKS {
            assert!(matches!(route(task), Outcome::Run(_)), "{task}");
        }
        assert_eq!(route("test_mystery"), Outcome::Unknown);
        assert_eq!(route("test_"), Outcome::Unknown);
        assert_eq!(route("welcome"), Outcome::Unknown);
        assert_eq!(route("mystery"), Outcome::Unknown);
    }

    /// 管理画面（Rust の `sycs_admin::dev`）が置く用途名を、Bot が全部実行できること。通知テストの種類も同じ並びで
    /// あること。
    ///
    /// 管理画面に用途を足して Bot に足し忘れると、その依頼は「未知」として捨てられる（画面には「キューに追加しました」と
    /// 出るのに、何も起きない）。2 つの crate は互いに頼らないので、管理画面のソースを読んで確かめる。
    #[test]
    fn the_task_list_matches_the_admin_panel() {
        let admin = include_str!("../../admin/src/dev/mod.rs");
        let tasks = table_names(admin, "pub const VALID_TASKS: &[(&str, &str)] = &[");
        assert!(!tasks.is_empty(), "管理画面の VALID_TASKS を読めない");
        for name in &tasks {
            assert!(
                KNOWN_TASKS.contains(&name.as_str()),
                "Bot の KNOWN_TASKS に無い: {name}"
            );
            assert!(matches!(route(name), Outcome::Run(_)), "{name}");
        }
        let kinds = table_names(admin, "pub const TEST_KINDS: &[(&str, &str)] = &[");
        let ours: Vec<&str> = Kind::ALL.iter().map(|kind| kind.name()).collect();
        assert_eq!(kinds, ours, "通知テストの種類が、管理画面と Bot で違う");
    }

    /// 管理画面のソースの `&[("名前", "文"), …];` の表から、名前を並びのまま取り出す。
    fn table_names(source: &str, opening: &str) -> Vec<String> {
        let start = source
            .find(opening)
            .unwrap_or_else(|| panic!("{opening} が見つからない"))
            + opening.len();
        let block = &source[start..start + source[start..].find("];").unwrap()];
        block
            .lines()
            .filter_map(|line| line.trim().strip_prefix("(\""))
            .filter_map(|rest| rest.split('"').next())
            .map(str::to_string)
            .collect()
    }

    /// 1 件ずつ扱い、件数ぶんの結果が返ること。
    #[test]
    fn every_claimed_signal_is_handled_in_order() {
        let outcomes = handle_all(&[
            signal("sticky"),
            signal("djaudio_cache"),
            signal("test_welcome"),
            signal("test_nope"),
            signal("nope"),
        ]);
        assert_eq!(
            outcomes,
            [
                Outcome::Run(Task::Sticky),
                Outcome::Run(Task::DjaudioCache),
                Outcome::Run(Task::TestNotify(Kind::Welcome)),
                Outcome::Unknown,
                Outcome::Unknown
            ]
        );
    }

    /// 途中で落ちた（パニックした）依頼があっても、次の依頼を置かれた順に実行すること。実行しない用途は飛ばす。
    ///
    /// そのまま待つ作りだと、1 件のパニックで巡回のタスクごと終わり、Bot を再起動するまで依頼が実行されない。
    #[tokio::test]
    async fn a_crashing_signal_does_not_stop_the_rest() {
        let done: Arc<Mutex<Vec<(Task, String)>>> = Arc::default();
        let seen = Arc::clone(&done);
        let run = move |task: Task, payload: String| {
            let seen = Arc::clone(&seen);
            async move {
                assert!(payload != "boom", "わざと落とす依頼");
                seen.lock().unwrap().push((task, payload));
            }
        };
        let batch = [
            Signal {
                id: 1,
                task: "sticky".into(),
                payload: "boom".into(),
            },
            Signal {
                id: 2,
                task: "nope".into(),
                payload: "x".into(),
            },
            Signal {
                id: 3,
                task: "news_feeds".into(),
                payload: "a".into(),
            },
            Signal {
                id: 4,
                task: "test_vc".into(),
                payload: "b".into(),
            },
        ];
        let ran = run_batch(&batch, &run).await;
        assert_eq!(
            ran,
            [
                Some(Ran::Crashed),
                None,
                Some(Ran::Completed),
                Some(Ran::Completed)
            ]
        );
        assert_eq!(
            *done.lock().unwrap(),
            [
                (Task::NewsFeeds, "a".to_string()),
                (Task::TestNotify(Kind::Vc), "b".to_string())
            ]
        );
    }

    /// 表を作れなければ取り出しもせず、表を作ったことにもしないこと（次の回にまた作る。Python の `_ensure_table` も
    /// 作れたときだけ覚える）。
    #[tokio::test]
    async fn a_table_that_cannot_be_made_is_tried_again_next_time() {
        // 何も待ち受けていない場所（つながらない。sqlx は待ち時間いっぱい、つなぎ直しを試す）。
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(500))
            .connect_lazy("postgres://sycs:sycs@127.0.0.1:9/none")
            .unwrap();
        let run = |_task: Task, _payload: String| async {};
        let mut ready = false;
        assert!(poll_once(&pool, &mut ready, &run).await.is_err());
        assert!(!ready, "作れなかった表を、作ったことにしない");
        assert!(poll_once(&pool, &mut ready, &run).await.is_err());
        assert!(!ready);
    }
}
