//! Bot を何台動かしても、Discord のゲートウェイにつなぐのを 1 つだけにする（Bot の担当の決め方）。
//!
//! 同じトークンで 2 つがゲートウェイにつなぐと、どちらにも同じイベントが届き、ログ・通知・措置が二重になる。k3s で
//! Bot を複数のノードに置く（片方が止まったら、もう片方が代わる）ために、つなぐ前に担当を 1 つに決める。いまの
//! compose（Bot は 1 つ）でも、そのまま動く。
//!
//! 仕組み（`sycs_runtime` の中。docs/DESIGN.ja.md の 4.5）:
//!
//! 1. 担当の advisory lock（鍵 [`BOT_GATEWAY_LOCK_KEY`]。取り方・見張りは [`sycs_core::leader`]）を取りに行く。
//!    **取れるまではゲートウェイにつながない**（[`Timing::retry_interval`] ごとに取り直す。DB に届かない間も同じ）
//! 2. 取れたら、前の担当の記録（表 `bot_leader`。1 行だけ）を読み、すぐつなぐか、待つかを決める（[`decide`]）。
//!    前の担当が「下りた」（`released`）と書いて抜けていれば、すぐ。書かずに、最後の確かめから
//!    [`Timing::grace`]（`BOT_LEADER_GRACE_SECONDS`、既定 45 秒）経っていなければ、**前の担当はまだ生きていて、
//!    ロックを取り直しに来るかもしれない**。そのときは**ロックをすぐ離して**（[`NotYet::PreviousMayReturn`]）、
//!    1. からやり直す。`grace` が経てば、すぐつなぐ
//!
//!    以前はロックを持ったまま `grace` の残りを待っていた。DB の本体が入れ替わる（CloudNativePG の切り替え）と、
//!    担当と控えのロックが両方切れ、5 秒おきに取りに来る控えが先に新しい本体で取って待ち始めるので、担当は取り直せず
//!    [`Timing::give_up`] で抜け、控えが `grace` のあとでつなぐまで Bot が約 40 秒 Discord から外れた（2026-12-21）。
//!    離すようにしたので、担当はそのまま取り直して続ける
//! 3. つなぐ直前に、表へ自分（ホスト名。k8s なら Pod 名）を書く（`released = false`）。書いたあと、取ったときの
//!    接続がまだ生きている（取ってからずっと持っていた）ことを確かめる。切れていたら 1. からやり直す
//! 4. つないでいる間は [`Timing::check_interval`]（10 秒）ごとに確かめる（ロックの接続が生きているか・表の
//!    `renewed_at` を書き直せたか。[`Leadership::watch`]）。**[`Timing::give_up`] のあいだ確かめられなければ、
//!    Discord から抜けてプロセスを終える**（終了コード [`LOST_EXIT_CODE`]。compose・k8s が起こし直し、1. に回る）
//! 5. 止める合図（SIGTERM）では、ゲートウェイを閉じる → 表に「下りた」と書く → ロックを外す、の順で抜ける
//!    （[`Leadership::release`]。次の Bot が待たずにつなげる）
//!
//! 二重につながないこと（本人の決め: 二重を防ぐ側。DB が落ちている間は Bot も止まる）:
//!
//! - 担当は自分の最後の確かめ（の始まり）から [`Timing::give_up`]（= `grace` − [`SHUTDOWN_MARGIN`]）で抜ける。
//!   確かめが通ったら `renewed_at` を書くので、`renewed_at` は最後の確かめの始まりより後
//! - 次の担当は、前の担当の `renewed_at` から `grace` 経つまでつながない（[`decide`] は「`grace` − 経った時間」だけ
//!   待つ）。前の担当は `renewed_at` + `grace` − [`SHUTDOWN_MARGIN`] までに抜け始めているので、抜けるのに
//!   [`SHUTDOWN_MARGIN`] まで使える
//! - ロックの接続が切れても、[`Timing::give_up`] のうちに取り直せれば担当を続ける（Postgres の再起動や本体の
//!   入れ替わりが短ければ Bot は止まらない）。取り直せたなら、その間に他の Bot はつないでいない（つなぐには、
//!   前の担当の `renewed_at` から `grace` が経っている必要があり、担当はそれより前に確かめを書き直している）
//!
//! 待たずにつなぐのは、記録が無い（初めて）・「下りた」と書いてある・前の担当が自分と同じホスト名（同じコンテナ・
//! Pod の前のプロセス。もう居ない）・`renewed_at` から `grace` 以上経っている、のとき（[`Why`]）。

use std::time::Duration;

use sqlx::PgPool;
use sycs_core::env::Env;
use sycs_core::leader::{Gained, Leader, Note, Role};
use tokio::time::Instant;
use tracing::{debug, info, warn};

/// ゲートウェイにつなぐ Bot を 1 つに決める advisory lock の鍵（`sycs_runtime` の中）。ほかの鍵（Web の定期の仕事
/// 721045501・管理画面の監視の巡回 721045601・表を作る 721045602・`sycs_core` のテストの 731000001/2）と重ねないこと。
/// 値を変えると、入れ替えの間に古い版と新しい版の両方がつなぐ。
pub const BOT_GATEWAY_LOCK_KEY: i64 = 721_045_701;

/// 前の担当が「下りた」と書かずに居なくなったとき、つなぐまで空ける時間の既定（`BOT_LEADER_GRACE_SECONDS`）。
pub const DEFAULT_GRACE_SECONDS: f64 = 45.0;
/// `BOT_LEADER_GRACE_SECONDS` の下限（担当が抜けるまでの [`SHUTDOWN_MARGIN`] と、確かめ 2 回ぶんを残す）。
pub const MIN_GRACE_SECONDS: f64 = 30.0;
/// `BOT_LEADER_GRACE_SECONDS` の上限（長すぎると、担当が落ちたときに Bot の止まっている時間が延びるだけ）。
pub const MAX_GRACE_SECONDS: f64 = 600.0;
/// 担当が確かめる間隔（待っている間の見張りも同じ）。
pub const CHECK_INTERVAL: Duration = Duration::from_secs(10);
/// 担当を取れなかったとき（ほかの Bot が持っている・DB に届かない）、取り直すまでの間隔。
pub const RETRY_INTERVAL: Duration = Duration::from_secs(5);
/// 担当が確かめられなくなってから抜け終わるまでに使える時間（シャードを閉じる・プロセスを終える）。担当は
/// `grace` からこれを引いた時間で諦める。
pub const SHUTDOWN_MARGIN: Duration = Duration::from_secs(10);
/// 担当を確かめられなくなって止まるときの終了コード（ログと合わせて、理由が分かるように）。
pub const LOST_EXIT_CODE: u8 = 3;

/// 前の担当の記録（1 行だけ）。無ければ作る（担当のロックを取ったプロセスだけが作るので、作るのが重ならない）。
pub const DDL: &str = "CREATE TABLE IF NOT EXISTS bot_leader (\
    id smallint PRIMARY KEY CHECK (id = 1), \
    holder text NOT NULL, \
    renewed_at timestamptz NOT NULL DEFAULT now(), \
    released boolean NOT NULL DEFAULT false)";
/// 前の担当（持ち主・下りたか・`renewed_at` から経った秒。時刻は DB の時計で比べる）。
const READ_SQL: &str = "SELECT holder, released, \
    GREATEST(EXTRACT(EPOCH FROM (now() - renewed_at))::float8, 0) \
    FROM bot_leader WHERE id = 1";
/// つなぐ直前に、自分を担当として書く。
const CLAIM_SQL: &str = "INSERT INTO bot_leader (id, holder, renewed_at, released) \
    VALUES (1, $1, now(), false) \
    ON CONFLICT (id) DO UPDATE SET holder = EXCLUDED.holder, renewed_at = now(), released = false";
/// 確かめが通ったら書き直す。持ち主が自分でなければ書かない（0 行）。
const RENEW_SQL: &str = "UPDATE bot_leader SET renewed_at = now() WHERE id = 1 AND holder = $1";
/// ゲートウェイを閉じたあとに「下りた」と書く。持ち主が自分でなければ書かない（次の担当の行を「下りた」に
/// すると、その次の Bot が待たずにつなぐ）。
const RELEASE_SQL: &str = "UPDATE bot_leader SET released = true, renewed_at = now() \
    WHERE id = 1 AND holder = $1 AND NOT released";

/// 待つ・確かめる長さ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// 前の担当が「下りた」と書かずに居なくなったとき、`renewed_at` からつなぐまで空ける時間。
    pub grace: Duration,
    /// 担当がこの長さ確かめられなければ、Discord から抜けて止まる（`grace` より短くすること）。
    pub give_up: Duration,
    /// 確かめる間隔。
    pub check_interval: Duration,
    /// 担当を取れなかったとき、取り直すまでの間隔。
    pub retry_interval: Duration,
}

impl Timing {
    /// 本番の長さ（`grace` は `BOT_LEADER_GRACE_SECONDS`。諦めるのは [`SHUTDOWN_MARGIN`] だけ早く）。
    pub fn from_grace(grace: Duration) -> Self {
        Self {
            grace,
            give_up: grace.saturating_sub(SHUTDOWN_MARGIN),
            check_interval: CHECK_INTERVAL,
            retry_interval: RETRY_INTERVAL,
        }
    }
}

/// 表に残っていた、前の担当。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Previous {
    /// 持ち主（ホスト名・Pod 名）。
    pub holder: String,
    /// 自分から下りたか（ゲートウェイを閉じてから書く）。
    pub released: bool,
    /// 最後に確かめが通ってから経った時間（DB の時計）。
    pub since_renewed: Duration,
}

impl Previous {
    /// 表の 1 行から作る（経った秒が数でない・負なら 0 とみなす。待つ側に倒す）。
    pub fn from_row(holder: String, released: bool, since_renewed_seconds: f64) -> Self {
        let since_renewed = if since_renewed_seconds.is_finite() && since_renewed_seconds > 0.0 {
            Duration::try_from_secs_f64(since_renewed_seconds).unwrap_or(Duration::MAX)
        } else {
            Duration::ZERO
        };
        Self {
            holder,
            released,
            since_renewed,
        }
    }
}

/// 待たずにつなぐ理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// 表に記録が無い（初めて担当を決める。いまの本番から上げた最初の起動もここ）。
    FirstTime,
    /// 前の担当が「下りた」と書いて抜けていた。
    Released,
    /// 前の担当が自分と同じホスト名（同じコンテナ・Pod の前のプロセス。もう居ない）。
    SameHolder,
    /// 前の担当の最後の確かめから `grace` 以上経っている（もう抜けている）。
    Stale,
}

/// つなぐまでの決め（[`decide`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// すぐつなぐ。
    Now(Why),
    /// まだつながない（前の担当が生きていて、ロックを取り直しに来るかもしれない）。この長さで `grace` が経つ。
    /// [`Election::try_once`] は、ロックを離して [`NotYet::PreviousMayReturn`] を返す。
    After(Duration),
}

/// 担当のロックを取ったあと、すぐつなぐか、まだつながないかを決める。`me` は自分のホスト名。
pub fn decide(previous: Option<&Previous>, me: &str, grace: Duration) -> Start {
    let Some(previous) = previous else {
        return Start::Now(Why::FirstTime);
    };
    if previous.released {
        return Start::Now(Why::Released);
    }
    if previous.holder == me {
        return Start::Now(Why::SameHolder);
    }
    match grace.checked_sub(previous.since_renewed) {
        Some(wait) if !wait.is_zero() => Start::After(wait),
        _ => Start::Now(Why::Stale),
    }
}

/// 表に書く自分の名前（`HOSTNAME`。compose はコンテナの ID、k8s は Pod 名）。無ければ `/etc/hostname`、それも
/// 無ければプロセス番号。
pub fn holder_name(env: &Env) -> String {
    env.raw("HOSTNAME")
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
        })
        .unwrap_or_else(|| format!("pid-{}", std::process::id()))
}

/// 表を（無ければ作ってから）読む。
pub async fn read_previous(pool: &PgPool) -> Result<Option<Previous>, sqlx::Error> {
    sqlx::query(DDL).execute(pool).await?;
    let row: Option<(String, bool, f64)> = sqlx::query_as(READ_SQL).fetch_optional(pool).await?;
    Ok(row.map(|(holder, released, since)| Previous::from_row(holder, released, since)))
}

/// まだつなげない理由（[`Election::try_once`]）。
#[derive(Debug)]
pub enum NotYet {
    /// ほかの Bot が担当のロックを持っている。
    Busy,
    /// `sycs_runtime` に届かない・表を読み書きできない。
    Unreachable(sqlx::Error),
    /// 前の担当（持ち主）は「下りた」と書かずに、最後の確かめからまだ `grace` 経っていない（生きていて、ロックを
    /// 取り直しに来るかもしれない）。ロックは離した。あとこの長さで `grace` が経つ。
    PreviousMayReturn {
        /// 前の担当の名前。
        holder: String,
        /// `grace` が経つまでの残り。
        remaining: Duration,
    },
    /// 表に自分を書く間に、ロックを失った。
    LostWhileWaiting,
}

/// [`NotYet`] の種類（ログを繰り返しすぎないため）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitKind {
    Busy,
    Unreachable,
    PreviousMayReturn,
    Lost,
}

impl NotYet {
    fn kind(&self) -> WaitKind {
        match self {
            NotYet::Busy => WaitKind::Busy,
            NotYet::Unreachable(_) => WaitKind::Unreachable,
            NotYet::PreviousMayReturn { .. } => WaitKind::PreviousMayReturn,
            NotYet::LostWhileWaiting => WaitKind::Lost,
        }
    }

    fn log(&self, retry: Duration) {
        match self {
            NotYet::Busy => info!(
                "ほかの Bot が Discord のゲートウェイにつないでいます（担当のロックを持っている）。このプロセスは待機して、{} 秒おきに担当を取りに行きます",
                retry.as_secs()
            ),
            NotYet::Unreachable(e) => warn!(
                "受け渡しの DB（sycs_runtime）に届かないので、Discord にはつながずに待ちます（{} 秒おきにやり直します）: {e}",
                retry.as_secs()
            ),
            NotYet::PreviousMayReturn { holder, remaining } => warn!(
                "前の担当（{holder}）は下りたと書いていません（DB の切り替えなどで接続が切れただけなら、取り直しに来ます）。担当のロックを離して、あと {} 秒は待ちます（{} 秒おきに見直します）",
                remaining.as_secs(),
                retry.as_secs()
            ),
            NotYet::LostWhileWaiting => warn!(
                "つなぐ前（表に自分を書く間）に、担当のロックを失いました。取りに行くところからやり直します"
            ),
        }
    }
}

/// 同じ種類の [`NotYet`] を、続けてログに出す間隔（変わったときは、すぐ出す）。
fn repeat_log_every(kind: WaitKind) -> Duration {
    match kind {
        WaitKind::Busy => Duration::from_secs(600),
        WaitKind::Unreachable => Duration::from_secs(60),
        WaitKind::PreviousMayReturn => Duration::from_secs(30),
        WaitKind::Lost => Duration::ZERO,
    }
}

/// ロックの見張りで起きたことを、Bot の言葉でログに出す（切れたかも控える）。
#[derive(Debug, Default)]
struct GatewayRole {
    lost: bool,
}

impl Role for GatewayRole {
    fn on_acquired(&mut self, gained: Gained) {
        match gained {
            Gained::Regained => info!("Bot の担当のロックを取り直しました（担当を続けます）"),
            Gained::TookOver => {
                info!(
                    "Bot の担当のロックを、ほかの Bot が離したあとに取り直しました（担当を続けます）"
                )
            }
        }
    }

    fn on_lost(&mut self) {
        self.lost = true;
        warn!("Bot の担当のロックを持つ DB 接続が切れていました。取り直しに行きます");
    }

    fn on_note(&mut self, note: Note<'_>) {
        match note {
            Note::AcquireFailed(e) => {
                warn!("Bot の担当のロックを取りに行けませんでした（次の見張りでまた試します）: {e}")
            }
            Note::TakenByOther => {
                warn!(
                    "Bot の担当のロックは、いまほかの Bot が持っています（控えが前の担当の記録を見るあいだ一瞬持つことがある。次の確かめでまた取り直しに行き、取り直せないまま諦める時間を過ぎたら下ります）"
                )
            }
            Note::CloseFailed(e) => {
                debug!("切れたロック用接続を捨てるときに失敗しました（もう使いません）（{e}）")
            }
            Note::CloseTimedOut => {
                debug!("切れたロック用接続を捨てるのに時間がかかりすぎました（もう使いません）")
            }
            Note::UnlockFailed(e) => {
                warn!(
                    "Bot の担当のロックを外せませんでした（接続を閉じるので、ロックはそこで外れます）（{e}）"
                )
            }
            Note::AlreadyGone(e) => info!(
                "Bot の担当のロックを持つ接続は既に切れていました（ロックは Postgres 側で外れている）。（{e}）"
            ),
        }
    }
}

/// 担当を取りに行く側（[`Election::win`] で、つないでよくなるまで待つ）。
#[derive(Debug)]
pub struct Election {
    pool: PgPool,
    key: i64,
    holder: String,
    timing: Timing,
}

impl Election {
    /// 作る（まだ取りに行かない）。`pool` は `sycs_runtime` への束、`holder` は表に書く自分の名前。
    pub fn new(pool: PgPool, key: i64, holder: String, timing: Timing) -> Self {
        Self {
            pool,
            key,
            holder,
            timing,
        }
    }

    /// 表に書く自分の名前。
    pub fn holder(&self) -> &str {
        &self.holder
    }

    /// つないでよくなるまで取りに行き続ける（モジュールの説明の 1.〜3.）。
    pub async fn win(&self) -> Leadership {
        let mut last_log: Option<(WaitKind, Instant)> = None;
        loop {
            let not_yet = match self.try_once().await {
                Ok(leadership) => return leadership,
                Err(not_yet) => not_yet,
            };
            let kind = not_yet.kind();
            let due = last_log.is_none_or(|(logged, at)| {
                logged != kind || at.elapsed() >= repeat_log_every(kind)
            });
            if due {
                not_yet.log(self.timing.retry_interval);
                last_log = Some((kind, Instant::now()));
            }
            tokio::time::sleep(self.timing.retry_interval).await;
        }
    }

    /// 1 回取りに行く。ロックを取れたら、前の担当を読み、つないでよければ表に自分を書くところまで進める。
    /// つないでよくなったら [`Leadership`]、まだなら理由（ロックは持っていない。前の担当が生きているかもしれない
    /// ときも、待たずにロックを離して返る）。
    pub async fn try_once(&self) -> Result<Leadership, NotYet> {
        let mut leader = Leader::new(self.pool.clone(), self.key);
        match leader.try_acquire().await {
            Ok(true) => {}
            Ok(false) => return Err(NotYet::Busy),
            Err(e) => return Err(NotYet::Unreachable(e)),
        }
        let mut role = GatewayRole::default();
        let previous = match read_previous(&self.pool).await {
            Ok(previous) => previous,
            Err(e) => {
                leader.release(&mut role).await;
                return Err(NotYet::Unreachable(e));
            }
        };
        let start = decide(previous.as_ref(), &self.holder, self.timing.grace);
        if let Start::After(remaining) = start {
            // 前の担当が取り直しに来られるよう、持ったまま待たずに離す（モジュールの説明の 2.）。
            leader.release(&mut role).await;
            let holder = previous.map(|p| p.holder).unwrap_or_default();
            return Err(NotYet::PreviousMayReturn { holder, remaining });
        }
        log_start(start, previous.as_ref());
        // 確かめの始まり（ここから give_up で諦める）は、表に書く前にとる（表の renewed_at より前になる）。
        let confirmed_at = Instant::now();
        if let Err(e) = sqlx::query(CLAIM_SQL)
            .bind(self.holder.as_str())
            .execute(&self.pool)
            .await
        {
            leader.release(&mut role).await;
            return Err(NotYet::Unreachable(e));
        }
        // 書いたあとも、取ったときの接続がまだ生きている（＝取ってから今まで、ずっと持っていた）ことを確かめる。
        // 間で切れていたら、ほかの Bot が取り、前の担当の記録（「下りた」など）を見て、もうつないでいるかもしれない。
        leader.check(&mut role).await;
        if role.lost || !leader.holds() {
            leader.release(&mut role).await;
            return Err(NotYet::LostWhileWaiting);
        }
        info!(
            holder = %self.holder,
            "Bot の担当になりました。Discord のゲートウェイにつなぎます"
        );
        Ok(Leadership {
            pool: self.pool.clone(),
            leader,
            holder: self.holder.clone(),
            timing: self.timing,
            last_ok: confirmed_at,
        })
    }
}

/// 待たずにつなぐ理由を、ログに残す。
fn log_start(start: Start, previous: Option<&Previous>) {
    let holder = previous.map_or("", |p| p.holder.as_str());
    match start {
        Start::Now(Why::FirstTime) => {
            info!("前の担当の記録がありません（初めて担当を決める）。待たずに Discord へつなぎます")
        }
        Start::Now(Why::Released) => {
            info!("前の担当（{holder}）は自分から下りていました。待たずに Discord へつなぎます")
        }
        Start::Now(Why::SameHolder) => info!(
            "前の担当は同じホスト名（{holder}。このコンテナ・Pod の前のプロセス）でした。待たずに Discord へつなぎます"
        ),
        Start::Now(Why::Stale) => info!(
            "前の担当（{holder}）は {} 秒前から確かめを書いていません（もう抜けている）。待たずに Discord へつなぎます",
            previous.map_or(0, |p| p.since_renewed.as_secs())
        ),
        // 待つときはロックを離して返る（NotYet::PreviousMayReturn がログに出す）。
        Start::After(_) => {}
    }
}

/// 担当でいられなくなった理由（[`Leadership::watch`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lost {
    /// この長さ確かめられなかった（`sycs_runtime` に届かない・ロックを失って取り直せない）。
    Unconfirmed(Duration),
    /// 表の持ち主が、自分ではなくなっていた（ほかの Bot が担当になった）。
    Replaced,
}

impl std::fmt::Display for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Lost::Unconfirmed(elapsed) => write!(
                f,
                "Bot の担当（Discord のゲートウェイにつなぐ役）を {} 秒のあいだ確かめられませんでした（受け渡しの DB〔sycs_runtime〕に届かないか、担当のロックを失って取り直せない）",
                elapsed.as_secs()
            ),
            Lost::Replaced => write!(
                f,
                "Bot の担当の表（bot_leader）の持ち主が、このプロセスではなくなっていました（ほかの Bot が担当になった）"
            ),
        }
    }
}

/// 担当（ゲートウェイにつないでよい）。持っている間は [`Leadership::watch`] で確かめ続ける。
#[derive(Debug)]
pub struct Leadership {
    pool: PgPool,
    leader: Leader,
    holder: String,
    timing: Timing,
    /// 最後に確かめが通った、その確かめの始まり。
    last_ok: Instant,
}

/// 1 回の確かめ（[`Leadership::confirm`]）の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirmed {
    /// ロックを持っていて、表の `renewed_at` を書き直せた。
    Yes,
    /// 確かめられなかった（次の確かめでまた試す）。
    No,
    /// 表の持ち主が自分ではなかった。
    Replaced,
}

impl Leadership {
    /// 表に書いた自分の名前。
    pub fn holder(&self) -> &str {
        &self.holder
    }

    /// 担当のロックを持っているか。
    pub fn holds_lock(&self) -> bool {
        self.leader.holds()
    }

    /// 1 回確かめる。ロックの接続が切れていたら取り直しに行き（取り直せれば続ける）、持っていれば表の
    /// `renewed_at` を書き直す。通ったら、この確かめの始まりから [`Timing::give_up`] まで担当でいられる。
    pub async fn confirm(&mut self) -> Confirmed {
        let started = Instant::now();
        let mut role = GatewayRole::default();
        self.leader.check(&mut role).await;
        if !self.leader.holds() {
            return Confirmed::No;
        }
        match sqlx::query(RENEW_SQL)
            .bind(self.holder.as_str())
            .execute(&self.pool)
            .await
        {
            Ok(done) if done.rows_affected() > 0 => {
                self.last_ok = started;
                Confirmed::Yes
            }
            Ok(_) => Confirmed::Replaced,
            Err(e) => {
                warn!(
                    "Bot の担当の表（bot_leader）を書き直せませんでした（この確かめは通らなかったことにします）: {e}"
                );
                Confirmed::No
            }
        }
    }

    /// 確かめ続け、担当でいられなくなったら返る（ずっと担当なら返らない）。[`Timing::give_up`] のあいだ確かめが
    /// 通らなければ [`Lost::Unconfirmed`]。1 回の確かめが長引いても、諦める時刻で打ち切る。
    pub async fn watch(&mut self) -> Lost {
        loop {
            let deadline = self.last_ok + self.timing.give_up;
            let now = Instant::now();
            if now >= deadline {
                return Lost::Unconfirmed(now - self.last_ok);
            }
            tokio::time::sleep((deadline - now).min(self.timing.check_interval)).await;
            let started = Instant::now();
            if started >= deadline {
                continue;
            }
            // 通れば confirm が last_ok を進める。
            if let Ok(Confirmed::Replaced) =
                tokio::time::timeout(deadline - started, self.confirm()).await
            {
                return Lost::Replaced;
            }
        }
    }

    /// 下りる（**ゲートウェイを閉じてから呼ぶこと**）。表に「下りた」と書いてから、ロックを外す。
    pub async fn release(mut self) {
        match sqlx::query(RELEASE_SQL)
            .bind(self.holder.as_str())
            .execute(&self.pool)
            .await
        {
            Ok(done) if done.rows_affected() > 0 => {
                info!("Bot の担当を下りました（次の Bot は待たずにつなげます）")
            }
            Ok(_) => warn!(
                "Bot の担当の表（bot_leader）の持ち主が、このプロセスではありませんでした。下りたとは書きません"
            ),
            Err(e) => warn!(
                "Bot の担当の表（bot_leader）に下りたと書けませんでした（次の Bot は少し待ってからつなぎます）: {e}"
            ),
        }
        let mut role = GatewayRole::default();
        self.leader.release(&mut role).await;
    }
}

#[cfg(test)]
mod tests {
    use sqlx::postgres::PgPoolOptions;

    use super::*;

    const GRACE: Duration = Duration::from_secs(45);

    fn previous(holder: &str, released: bool, since: u64) -> Previous {
        Previous {
            holder: holder.to_string(),
            released,
            since_renewed: Duration::from_secs(since),
        }
    }

    /// 鍵が、ほかの担当の鍵（Web の定期の仕事）と重ならず、決めた値から変わらないこと。
    #[test]
    fn the_lock_key_is_fixed_and_distinct() {
        assert_eq!(BOT_GATEWAY_LOCK_KEY, 721_045_701);
        assert_ne!(BOT_GATEWAY_LOCK_KEY, 721_045_501);
        assert_ne!(BOT_GATEWAY_LOCK_KEY, 721_045_601);
        assert_ne!(BOT_GATEWAY_LOCK_KEY, 721_045_602);
        assert_ne!(BOT_GATEWAY_LOCK_KEY, 731_000_001);
        assert_ne!(BOT_GATEWAY_LOCK_KEY, 731_000_002);
    }

    /// 記録が無い・下りていた・同じホスト名・古いは待たずに、それ以外は「grace − 経った時間」だけ待つ。
    #[test]
    fn decide_waits_only_for_a_holder_that_may_still_be_connected() {
        assert_eq!(decide(None, "me", GRACE), Start::Now(Why::FirstTime));
        assert_eq!(
            decide(Some(&previous("other", true, 0)), "me", GRACE),
            Start::Now(Why::Released)
        );
        // 下りていれば、同じホスト名でも理由は「下りた」。
        assert_eq!(
            decide(Some(&previous("me", true, 0)), "me", GRACE),
            Start::Now(Why::Released)
        );
        assert_eq!(
            decide(Some(&previous("me", false, 0)), "me", GRACE),
            Start::Now(Why::SameHolder)
        );
        assert_eq!(
            decide(Some(&previous("other", false, 0)), "me", GRACE),
            Start::After(GRACE)
        );
        assert_eq!(
            decide(Some(&previous("other", false, 15)), "me", GRACE),
            Start::After(Duration::from_secs(30))
        );
        for since in [45, 46, 3600] {
            assert_eq!(
                decide(Some(&previous("other", false, since)), "me", GRACE),
                Start::Now(Why::Stale),
                "{since}"
            );
        }
        // 名前は完全に一致したときだけ「同じ」。
        assert_eq!(
            decide(Some(&previous("me-2", false, 0)), "me", GRACE),
            Start::After(GRACE)
        );
    }

    /// 経った秒が数でない・負なら 0（待つ側）、大きすぎれば最大（古い）とみなす。
    #[test]
    fn odd_elapsed_seconds_lean_towards_waiting() {
        for odd in [f64::NAN, -1.0, f64::NEG_INFINITY, 0.0] {
            assert_eq!(
                Previous::from_row("x".into(), false, odd).since_renewed,
                Duration::ZERO
            );
        }
        assert_eq!(
            Previous::from_row("x".into(), false, 1.5).since_renewed,
            Duration::from_millis(1500)
        );
        assert_eq!(
            Previous::from_row("x".into(), false, f64::INFINITY).since_renewed,
            Duration::ZERO
        );
        assert_eq!(
            Previous::from_row("x".into(), false, 1e300).since_renewed,
            Duration::MAX
        );
    }

    /// 担当は、次の担当が待つ時間（grace）より SHUTDOWN_MARGIN だけ早く諦める。
    #[test]
    fn the_holder_gives_up_before_the_next_one_connects() {
        let timing = Timing::from_grace(Duration::from_secs(45));
        assert_eq!(timing.give_up, Duration::from_secs(35));
        assert_eq!(timing.check_interval, Duration::from_secs(10));
        assert_eq!(timing.retry_interval, Duration::from_secs(5));
        let shortest = Timing::from_grace(Duration::from_secs_f64(MIN_GRACE_SECONDS));
        assert!(shortest.give_up >= shortest.check_interval * 2);
        assert!(shortest.give_up + SHUTDOWN_MARGIN <= shortest.grace);
    }

    /// 表に書く名前は HOSTNAME（無ければ、空でない何か）。
    #[test]
    fn the_holder_is_the_host_name() {
        let env = Env::from_fn(|key| (key == "HOSTNAME").then(|| " bot-7d9f ".to_string()));
        assert_eq!(holder_name(&env), "bot-7d9f");
        assert!(!holder_name(&Env::from_fn(|_| None)).is_empty());
    }

    /// 止まる理由の文に、何秒確かめられなかったかが入ること。
    #[test]
    fn the_lost_message_says_how_long() {
        let text = Lost::Unconfirmed(Duration::from_secs(35)).to_string();
        assert!(text.contains("35 秒"), "{text}");
        assert!(Lost::Replaced.to_string().contains("bot_leader"));
    }

    /// sycs_runtime に届かなければ、つなげない（届かないことを返す。ロックは持たない）。
    #[tokio::test]
    async fn an_unreachable_database_never_lets_the_bot_connect() {
        let pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(500))
            .connect_lazy("postgresql://fixture:fixture@127.0.0.1:9/fixture")
            .unwrap();
        let election = Election::new(
            pool,
            BOT_GATEWAY_LOCK_KEY,
            "me".to_string(),
            Timing::from_grace(GRACE),
        );
        assert_eq!(election.holder(), "me");
        assert!(matches!(
            election.try_once().await,
            Err(NotYet::Unreachable(_))
        ));
    }
}
