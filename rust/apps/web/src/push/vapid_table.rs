//! VAPID の鍵を `metal_prices` の表（`web_vapid_key`）に置く決め方。Web を何台並べても（ノードが分かれても）同じ鍵で
//! 送れるようにする（鍵のファイルのボリュームを、台のあいだで分け合わなくてよい）。
//!
//! # 決める順（[`load_shared_vapid_config`]）
//!
//! 1. subject・環境変数の鍵・`VAPID_AUTO_GENERATE` は [`super::vapid::load_vapid_config`] と同じ（環境変数の鍵が両方
//!    あればそれ、自動で作らないなら無効。どちらも表には触らない）
//! 2. 表の鍵
//! 3. 表が空で、`VAPID_KEYS_DIR` に鍵のファイル（`private_key.pem`）があれば、それを表へ置いて（`INSERT … ON CONFLICT
//!    DO NOTHING`）読み直す。配る公開鍵は `public_key.txt` の中身のまま（無い・空なら秘密鍵から作ったもの）。
//!    **本番の既存の鍵を引き継ぐ**（変わると、登録済みの全端末に通知が届かなくなる）
//! 4. どちらも無ければ作って表へ置き、読み直す（何台が同時に起きても、表の 1 行に決まる）
//!
//! 表の鍵に決まったとき、秘密鍵のファイルが無ければ、同じ鍵でファイルも作る（古い版へ戻したとき、古い版はファイルを
//! 読むので、同じ鍵のまま戻せる）。あるファイルは書き換えない。書けなくても続ける。
//!
//! 秘密鍵のファイルが読めない（PEM でない）ときは、表に触る前に起動を止める（前と同じ）。表の秘密鍵が読めないときも
//! 起動を止める。
//!
//! # 表に届かないとき
//!
//! [`Retry::STARTUP`] の回数やり直しても届かなければ、**新しい鍵を作って使い始めない**（あとで表の鍵と食い違い、その間に
//! 登録した端末に届かなくなる）: 鍵のファイルがあればそれで動き（前と同じ）、無ければ通知を無効のまま起動する
//! （`/api/push/public-key` は `enabled: false` と無効の理由を返す。ほかの API は止めない）。どちらも警告を出す。表に
//! 届くようになってから Web を起こし直せば、表の鍵になる。
//!
//! # 表の置き方
//!
//! 表は Alembic の外の表で、無ければ作る（[`CREATE_TABLE_SQL`]。`IF NOT EXISTS`）。版の確かめ（[`crate::schema`]）が
//! 数えるのは Alembic の表の名前だけなので、この表があっても「空の DB」「表が一部だけ」の見分けは変わらない。
//! Python（Alembic）へ戻しても、知らない表は読まれずに残るだけ。

use std::fs;
use std::path::Path;
use std::time::Duration;

use p256::SecretKey;
use sqlx::PgPool;
use sycs_web::proxy::python_strip;
use tracing::{debug, error, info, warn};

use super::pybase64::urlsafe_b64encode_unpadded;
use super::vapid::{
    DEFAULT_VAPID_SUBJECT, PRIVATE_KEY_FILE, PUBLIC_KEY_FILE, PUBLIC_KEY_MODE, VapidConfig,
    VapidError, io_error, keys_dir, load_private_key_file, normalize_vapid_subject,
    parse_private_key_pem, private_key_pem, public_key_b64url, python_env_bool, read_text,
    set_mode, write_new_private_key,
};

/// 鍵の表を作る文（`metal_prices` の DB。1 行だけ〔`id` は 1 に決まっている〕。`origin` は最初に置いた鍵の出どころ
/// 〔[`ORIGIN_FILE`] か [`ORIGIN_GENERATED`]〕）。
pub const CREATE_TABLE_SQL: &str = "CREATE TABLE IF NOT EXISTS web_vapid_key (\
    id smallint PRIMARY KEY DEFAULT 1 CHECK (id = 1), private_key_pem text NOT NULL, \
    public_key text NOT NULL, origin text NOT NULL, created_at timestamptz NOT NULL DEFAULT now())";

/// 表の鍵を読む文（秘密鍵の PEM・配る公開鍵）。
pub const SELECT_SQL: &str = "SELECT private_key_pem, public_key FROM web_vapid_key WHERE id = 1";

/// 表が空のときだけ鍵を置く文（`private_key_pem`・`public_key`・`origin` の順。先に誰かが置いていれば何もしない）。
pub const INSERT_SQL: &str = "INSERT INTO web_vapid_key (id, private_key_pem, public_key, origin) \
    VALUES (1, $1, $2, $3) ON CONFLICT (id) DO NOTHING";

/// 表の名前。
pub const TABLE: &str = "web_vapid_key";

/// 表の `origin`: 鍵のファイルを取り込んだ。
pub const ORIGIN_FILE: &str = "file";
/// 表の `origin`: 作って置いた。
pub const ORIGIN_GENERATED: &str = "generated";

/// 表に届かないときのやり直し方（起動を長く止めない）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retry {
    /// 試す回数（0 は 1 とみなす）。
    pub attempts: u32,
    /// 1 回の上限（届かない口では、接続の束が `acquire_timeout` まで待ち続けるので、ここで切る）。
    pub timeout: Duration,
    /// 次に試すまでの間。
    pub interval: Duration,
}

impl Retry {
    /// 起動のとき: 3 回・1 回 3 秒まで・2 秒おき（届かなければ 13 秒ほどで諦めて、ファイルか無効で動く）。
    pub const STARTUP: Self = Self {
        attempts: 3,
        timeout: Duration::from_secs(3),
        interval: Duration::from_secs(2),
    };
}

/// 鍵の出どころ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyOrigin {
    /// 環境変数（表には触っていない）。
    Env,
    /// `VAPID_AUTO_GENERATE` が偽で、環境変数の鍵もそろっていない（無効。表には触っていない）。
    Off,
    /// 表にあった。
    Table,
    /// 表が空だったので、鍵のファイルを表へ置いた。
    ImportedFiles,
    /// 表もファイルも空だったので、作って表へ置いた。
    Generated,
    /// 表に届かず、鍵のファイルで動く。
    FilesOnly,
    /// 表に届かず、鍵のファイルも無い（無効）。
    Unavailable,
}

/// 決めた設定と、鍵の出どころ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedVapid {
    /// 設定（表の鍵なら、`private_key` は生の 32 バイトの base64url。送るときの読み方は前と同じ）。
    pub config: VapidConfig,
    /// 鍵の出どころ。
    pub origin: KeyOrigin,
}

/// 表の 1 行（秘密鍵の PEM・配る公開鍵）。
struct Stored {
    private_key_pem: String,
    public_key: String,
}

/// 表へ置く候補。
struct Candidate {
    private_key_pem: String,
    public_key: String,
    origin: &'static str,
}

/// 置き場にあった鍵のファイル。
struct FileKeys {
    /// 配る公開鍵（`public_key.txt` の中身。無い・空なら秘密鍵から作ったもの）。
    public_key: String,
    /// 秘密鍵。
    secret: SecretKey,
    /// 秘密鍵のファイルのパスの文字（表に届かないとき、前と同じくこれを `private_key` にする）。
    private_path: String,
}

/// 置き場の鍵のファイルを読む（作らない・書かない）。秘密鍵のファイルが無ければ `None`。読めなければ誤り（起動を
/// 止める。前と同じ）。
fn read_key_files(dir: &Path) -> Result<Option<FileKeys>, VapidError> {
    let private_file = dir.join(PRIVATE_KEY_FILE);
    if !private_file.exists() {
        return Ok(None);
    }
    let secret = load_private_key_file(&private_file)?;
    let public_file = dir.join(PUBLIC_KEY_FILE);
    let mut public_key = None;
    if public_file.exists() {
        let text = read_text(&public_file)?;
        let stripped = python_strip(&text);
        if !stripped.is_empty() {
            public_key = Some(stripped.to_string());
        }
    }
    Ok(Some(FileKeys {
        public_key: public_key.unwrap_or_else(|| public_key_b64url(&secret)),
        secret,
        private_path: private_file.to_string_lossy().into_owned(),
    }))
}

/// 秘密鍵を表へ置く PEM に。
fn pem_of(secret: &SecretKey) -> Result<String, VapidError> {
    private_key_pem(secret).map_err(|reason| VapidError::Stored {
        reason: format!("PKCS#8 の PEM にできません: {reason}"),
    })
}

/// やり直しつきで 1 回ぶんを回す（どれも届かなければ、最後の理由の文）。
async fn with_retry<T, F, Fut>(retry: Retry, mut attempt: F) -> Result<T, String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, sqlx::Error>>,
{
    let attempts = retry.attempts.max(1);
    let mut last = String::new();
    for round in 1..=attempts {
        last = match tokio::time::timeout(retry.timeout, attempt()).await {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(e)) => e.to_string(),
            Err(_) => format!("{:?} のうちに答えがありません", retry.timeout),
        };
        if round < attempts {
            warn!(
                "VAPID の鍵の表に届きません（{round}/{attempts} 回目。{:?} 後にやり直します）: {last}",
                retry.interval
            );
            tokio::time::sleep(retry.interval).await;
        }
    }
    Err(last)
}

/// 表の 1 行を読む。
async fn fetch(pool: &PgPool) -> Result<Option<Stored>, sqlx::Error> {
    let row: Option<(String, String)> = sqlx::query_as(SELECT_SQL).fetch_optional(pool).await?;
    Ok(row.map(|(private_key_pem, public_key)| Stored {
        private_key_pem,
        public_key,
    }))
}

/// 表を作り、あれば 1 行を読む（置かない）。
async fn existing(pool: &PgPool) -> Result<Option<Stored>, sqlx::Error> {
    sqlx::query(CREATE_TABLE_SQL).execute(pool).await?;
    fetch(pool).await
}

/// 表での決め方の 1 回ぶん（表を作り、あれば読む。無ければ `candidate` を置いて読み直す）。答えは（表の鍵, この回に
/// 置いたか）。
async fn settle(pool: &PgPool, candidate: &Candidate) -> Result<(Stored, bool), sqlx::Error> {
    sqlx::query(CREATE_TABLE_SQL).execute(pool).await?;
    if let Some(stored) = fetch(pool).await? {
        return Ok((stored, false));
    }
    let inserted = sqlx::query(INSERT_SQL)
        .bind(candidate.private_key_pem.as_str())
        .bind(candidate.public_key.as_str())
        .bind(candidate.origin)
        .execute(pool)
        .await?;
    let stored = fetch(pool).await?.ok_or(sqlx::Error::RowNotFound)?;
    Ok((stored, inserted.rows_affected() > 0))
}

/// 表の鍵をファイルにも置く（秘密鍵のファイルが無かったときだけ呼ぶ。古い版へ戻したときに同じ鍵を読めるように）。
/// 秘密鍵は O_EXCL（0600）で作り、先に誰かが違う鍵を作っていたら公開鍵は書かない。公開鍵のファイルがあれば書き換えない。
fn mirror_to_files(dir: &Path, secret: &SecretKey, public_key: &str) -> Result<bool, VapidError> {
    fs::create_dir_all(dir).map_err(|source| io_error("鍵の置き場を作る", dir, source))?;
    let placed = write_new_private_key(&dir.join(PRIVATE_KEY_FILE), secret)?;
    if placed != *secret {
        return Ok(false);
    }
    let public_file = dir.join(PUBLIC_KEY_FILE);
    if !public_file.exists() {
        fs::write(&public_file, format!("{public_key}\n"))
            .map_err(|source| io_error("公開鍵を書く", &public_file, source))?;
        set_mode(&public_file, PUBLIC_KEY_MODE)?;
    }
    Ok(true)
}

/// VAPID の設定を決める（表を使う。モジュールの説明の順）。`generate` は秘密鍵を新しく作る関数（本番は
/// [`super::vapid::random_secret_key`]。表もファイルも空のときだけ呼ぶ）。
pub async fn load_shared_vapid_config<F, G>(
    lookup: &F,
    pool: &PgPool,
    retry: Retry,
    generate: G,
) -> Result<SharedVapid, VapidError>
where
    F: Fn(&str) -> Option<String> + ?Sized,
    G: FnOnce() -> Result<SecretKey, VapidError>,
{
    let (subject, rejected) = normalize_vapid_subject(lookup("VAPID_SUBJECT").as_deref());
    if let Some(rejected) = rejected {
        warn!(
            "VAPID_SUBJECT の形が正しくありません（{rejected}）。既定の subject（{DEFAULT_VAPID_SUBJECT}）を使います。"
        );
    }
    let stripped = |key: &str| {
        lookup(key)
            .map(|value| python_strip(&value).to_string())
            .unwrap_or_default()
    };
    let env_public = stripped("VAPID_PUBLIC_KEY");
    let env_private = stripped("VAPID_PRIVATE_KEY");
    if !env_public.is_empty() && !env_private.is_empty() {
        return Ok(SharedVapid {
            config: VapidConfig {
                public_key: Some(env_public),
                private_key: Some(env_private),
                subject,
            },
            origin: KeyOrigin::Env,
        });
    }
    if !python_env_bool(lookup("VAPID_AUTO_GENERATE"), "VAPID_AUTO_GENERATE", true) {
        return Ok(SharedVapid {
            config: VapidConfig::disabled(subject),
            origin: KeyOrigin::Off,
        });
    }
    let dir = keys_dir(lookup("VAPID_KEYS_DIR"));
    let from_files = read_key_files(&dir)?;
    // ファイルが無いときは、先に表を読む。表に鍵があれば作らない（ファイルの無い 2 台目以降が、使わない鍵を作らない）。
    // 新しく作るのは、表に届いて、表が空だったときだけ。
    let settled = match &from_files {
        Some(files) => {
            let candidate = Candidate {
                private_key_pem: pem_of(&files.secret)?,
                public_key: files.public_key.clone(),
                origin: ORIGIN_FILE,
            };
            let candidate = &candidate;
            with_retry(retry, move || settle(pool, candidate)).await
        }
        None => match with_retry(retry, || existing(pool)).await {
            Err(reason) => Err(reason),
            Ok(Some(stored)) => Ok((stored, false)),
            Ok(None) => {
                let secret = generate()?;
                let candidate = Candidate {
                    private_key_pem: pem_of(&secret)?,
                    public_key: public_key_b64url(&secret),
                    origin: ORIGIN_GENERATED,
                };
                let candidate = &candidate;
                with_retry(retry, move || settle(pool, candidate)).await
            }
        },
    };
    let (stored, placed) = match settled {
        Ok(settled) => settled,
        Err(reason) => {
            return Ok(match from_files {
                Some(files) => {
                    warn!(
                        "VAPID の鍵の表（{TABLE}）に届きません（{reason}）。鍵のファイルで動きます: {}",
                        dir.display()
                    );
                    SharedVapid {
                        config: VapidConfig {
                            public_key: Some(files.public_key),
                            private_key: Some(files.private_path),
                            subject,
                        },
                        origin: KeyOrigin::FilesOnly,
                    }
                }
                None => {
                    error!(
                        "VAPID の鍵の表（{TABLE}）に届かず（{reason}）、鍵のファイルもありません。Push 通知を無効にして\
                         起動します（新しい鍵は作りません。Postgres に届くようになったら Web を起こし直してください）。"
                    );
                    SharedVapid {
                        config: VapidConfig::disabled(subject),
                        origin: KeyOrigin::Unavailable,
                    }
                }
            });
        }
    };
    let secret = parse_private_key_pem(&stored.private_key_pem)
        .map_err(|reason| VapidError::Stored { reason })?;
    let origin = match (placed, from_files.is_some()) {
        (false, _) => KeyOrigin::Table,
        (true, true) => KeyOrigin::ImportedFiles,
        (true, false) => KeyOrigin::Generated,
    };
    match origin {
        KeyOrigin::ImportedFiles => info!(
            "VAPID の鍵をファイルから表（{TABLE}）へ取り込みました: {}",
            dir.display()
        ),
        KeyOrigin::Generated => info!("VAPID の鍵を生成して表（{TABLE}）に保存しました"),
        _ => {}
    }
    if from_files.is_none() {
        match mirror_to_files(&dir, &secret, &stored.public_key) {
            Ok(true) => info!(
                "表の VAPID の鍵をファイルにも書きました（古い版へ戻すときのため）: {}",
                dir.display()
            ),
            Ok(false) => {}
            Err(error) => {
                // 古い版へ戻すときのための写しなので、書けなくても困らない。k8s では /shared が読み取り専用で、起動の
                // たびにここへ来る（ログのレベルの決まり: 対応は要らないので DEBUG）。
                debug!(
                    "表の VAPID の鍵をファイルに写せませんでした（表の鍵で動きます。写しは古い版へ戻すときだけ使う）: {error}"
                );
            }
        }
    }
    Ok(SharedVapid {
        config: VapidConfig {
            public_key: Some(stored.public_key),
            private_key: Some(urlsafe_b64encode_unpadded(&secret.to_bytes())),
            subject,
        },
        origin,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表の文の形: 1 行だけの表で、置く文は先に置かれていたら何もしない（2 台が同時に起きても 1 つに決まる）。
    #[test]
    fn the_table_keeps_a_single_row_and_never_overwrites() {
        assert!(CREATE_TABLE_SQL.starts_with("CREATE TABLE IF NOT EXISTS web_vapid_key ("));
        assert!(CREATE_TABLE_SQL.contains("id smallint PRIMARY KEY DEFAULT 1 CHECK (id = 1)"));
        assert!(INSERT_SQL.starts_with("INSERT INTO web_vapid_key "));
        assert!(INSERT_SQL.ends_with("ON CONFLICT (id) DO NOTHING"));
        assert!(!INSERT_SQL.contains("DO UPDATE"));
        assert!(SELECT_SQL.ends_with("FROM web_vapid_key WHERE id = 1"));
    }

    /// この表は Alembic の表の名前に入らない（版の確かめの「空の DB」「表が一部だけ」の見分けを変えない）。
    #[test]
    fn the_table_is_not_an_alembic_table() {
        assert!(
            !crate::schema::alembic_tables()
                .iter()
                .any(|name| name == TABLE)
        );
    }

    /// 起動のときのやり直しは、全部届かなくても 20 秒より前に諦める（起動を長く止めない）。
    #[test]
    fn the_startup_retry_gives_up_quickly() {
        let retry = Retry::STARTUP;
        let worst = retry.timeout * retry.attempts + retry.interval * (retry.attempts - 1);
        assert!(retry.attempts >= 2, "{retry:?}");
        assert!(worst < Duration::from_secs(20), "{worst:?}");
    }

    /// 置き場のファイルを読むだけで、無ければ何も作らない。公開鍵のファイルが空なら秘密鍵から作った公開鍵。
    #[test]
    fn key_files_are_only_read() {
        let dir = tempfile::tempdir().unwrap();
        let keys = dir.path().join("vapid");
        assert!(read_key_files(&keys).unwrap().is_none());
        assert!(!keys.exists(), "無ければ置き場も作らない");
        let secret = SecretKey::from_slice(&[7u8; 32]).unwrap();
        fs::create_dir_all(&keys).unwrap();
        fs::write(
            keys.join(PRIVATE_KEY_FILE),
            private_key_pem(&secret).unwrap(),
        )
        .unwrap();
        fs::write(keys.join(PUBLIC_KEY_FILE), " \r\n").unwrap();
        let files = read_key_files(&keys).unwrap().unwrap();
        assert_eq!(files.public_key, public_key_b64url(&secret));
        assert_eq!(files.secret, secret);
        assert_eq!(
            fs::read_to_string(keys.join(PUBLIC_KEY_FILE)).unwrap(),
            " \r\n",
            "書き直さない"
        );
        fs::write(keys.join(PUBLIC_KEY_FILE), "  someone-else\n").unwrap();
        assert_eq!(
            read_key_files(&keys).unwrap().unwrap().public_key,
            "someone-else",
            "公開鍵のファイルの中身は確かめずに使う（前と同じ）"
        );
        fs::write(keys.join(PRIVATE_KEY_FILE), "not a key").unwrap();
        assert!(matches!(read_key_files(&keys), Err(VapidError::Key { .. })));
    }

    /// 表の鍵の `private_key`（生の 32 バイトの base64url）は、送るときの読み方で同じ秘密鍵に戻る。
    #[test]
    fn the_table_private_key_signs_with_the_same_key() {
        let secret = SecretKey::from_slice(&[9u8; 32]).unwrap();
        let config = VapidConfig {
            public_key: Some(public_key_b64url(&secret)),
            private_key: Some(urlsafe_b64encode_unpadded(&secret.to_bytes())),
            subject: DEFAULT_VAPID_SUBJECT.to_string(),
        };
        assert_eq!(
            config.signing_keys().unwrap().public_b64url,
            public_key_b64url(&secret)
        );
    }
}
