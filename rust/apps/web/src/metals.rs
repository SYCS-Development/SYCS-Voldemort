//! 金属と純度の表。Python の `config.METAL_COMMANDS`（Web が使うのは鍵・表示名・純度だけ）。
//!
//! 並び（gold・silver・platinum）は Python の dict の順と同じ。最新の値段（`_get_latest_prices`）の鍵の順、純度の一覧
//! （`/api/purity/options`）の順、計算の `by_purity` の順がこれで決まる。純度の割合は Python では float で、計算では
//! `Decimal(str(ratio))`（repr。`0.9167`）、一覧では JSON の小数（`1.0`）として出る。
//!
//! Bot（`apps/bot` の `commands::metal`）にも同じ表がある（Embed の色などを足したもの）。値段を取る道を共有の crate へ
//! 移す塊（W3-5）で、表も 1 つにする候補。ここでは Python の config.py と食い違っていないことをテストで確かめる。

/// 金属 1 種の決まりごと（Python の `MetalSpec` の、Web が使うところ）。
#[derive(Debug, PartialEq)]
pub struct Metal {
    /// 鍵（`gold` など。API の `metal` と、最新の値段の鍵）。
    pub key: &'static str,
    /// 表示の名前。
    pub display_name: &'static str,
    /// 純度の名前と割合（並べた順に出る）。
    pub purity: &'static [(&'static str, f64)],
}

/// 金（純度は `CARAT_PURITY`）。
pub const GOLD: Metal = Metal {
    key: "gold",
    display_name: "金",
    purity: &[
        ("24K", 1.0),
        ("22K", 0.9167),
        ("18K", 0.75),
        ("14K", 0.5833),
    ],
};

/// 銀（純度は `SILVER_PURITY`）。
pub const SILVER: Metal = Metal {
    key: "silver",
    display_name: "銀",
    purity: &[
        ("Sv1000", 1.0),
        ("Sv950", 0.95),
        ("Sv925", 0.925),
        ("Sv900", 0.9),
        ("Sv850", 0.85),
        ("Sv800", 0.8),
    ],
};

/// プラチナ（純度は `PLATINUM_PURITY`）。
pub const PLATINUM: Metal = Metal {
    key: "platinum",
    display_name: "プラチナ",
    purity: &[
        ("Pt1000", 1.0),
        ("Pt950", 0.95),
        ("Pt925", 0.925),
        ("Pt900", 0.9),
        ("Pt850", 0.85),
    ],
};

/// Python の `METAL_COMMANDS.values()` の並び。
pub const METALS: [&Metal; 3] = [&GOLD, &SILVER, &PLATINUM];

/// 鍵から引く（Python の `METAL_COMMANDS.get(key)`。大文字小文字はそのまま比べる）。
pub fn find(key: &str) -> Option<&'static Metal> {
    METALS.iter().copied().find(|metal| metal.key == key)
}

#[cfg(test)]
mod tests {
    use sycs_core::python_repr::repr_float;

    use super::*;

    /// 表が Python の config.py と同じこと（純度の名前・割合の repr・並び、表示名）。
    ///
    /// ずれると、計算の答え・純度の一覧・by_purity の並びが Python と食い違う（基準の例はどれも config.py の表で作る）。
    #[test]
    fn the_table_matches_config_py() {
        let config = include_str!("../../../../config.py");
        for metal in METALS {
            assert!(
                config.contains(&format!("display_name=\"{}\",", metal.display_name)),
                "{}",
                metal.key
            );
            assert!(config.contains(&format!("    \"{}\": MetalSpec(", metal.key)));
            let mut last = 0;
            for (grade, ratio) in metal.purity {
                let line = format!("    \"{grade}\": {},\n", repr_float(*ratio));
                let at = config
                    .find(&line)
                    .unwrap_or_else(|| panic!("{line:?} が無い"));
                assert!(at > last, "{grade} の並びが config.py と違う");
                last = at;
            }
        }
        assert_eq!(find("gold").map(|m| m.display_name), Some("金"));
        assert_eq!(find("Gold"), None);
        assert_eq!(find("copper"), None);
    }
}
