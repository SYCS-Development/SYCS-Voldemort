//! Python の例外（型の名前と `str(exc)`）。Python と同じところで同じ例外になることを基準で突き合わせる写しが、
//! 失敗をこの形で返す。
//!
//! もとは管理画面の中にあった（`sycs_admin::errors::Crash`。管理画面は同じ名前のまま使う）。ホストの読み方
//! （[`crate::host`]）と Python の小数の扱い（[`crate::pyfloat`]）が失敗をこの形で返すので、それらと一緒に共有の土台へ
//! 移した（B12。Bot のステータス欄が、CPU とメモリの使用率を管理画面と同じ読み方で測る）。

/// 拾えなかった例外（Python の例外の型の名前と `str(exc)`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crash {
    /// 型の名前（`RuntimeError` など。管理画面では `exceptions_total{type}` とインシデントの見出しになる）。
    pub kind: String,
    /// `str(exc)`。
    pub message: String,
}

impl Crash {
    /// 作る。
    pub fn new(kind: &str, message: impl Into<String>) -> Self {
        Self {
            kind: kind.to_string(),
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 型の名前と文をそのまま持つこと（管理画面の答え・インシデントの見出しに出る）。
    #[test]
    fn keeps_the_kind_and_the_message() {
        let crash = Crash::new("FileNotFoundError", "no such file: '/proc/stat'");
        assert_eq!(crash.kind, "FileNotFoundError");
        assert_eq!(crash.message, "no such file: '/proc/stat'");
    }
}
