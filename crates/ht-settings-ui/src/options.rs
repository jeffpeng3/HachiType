//! 設定項目的顯示資料：標題、一行說明、控制項種類與預設值標記。
//!
//! 值本身一律經由 [`ht_settings::Settings::set`] 讀寫，這裡只放 UI 需要的
//! 中文標籤。預設值由 `Settings::default_for_platform` 取得，不另外複製一份。
//!
//! 原則：設定檔裡有 runtime 讀者的值都要看得到；只有舊欄位 alias 才隱藏。
//! `selection`、`ja-live-conversion` 這類 alias 由 `ht-settings` 保留給舊檔，
//! 不再放進 UI；`space-selects` 已退休，也不再顯示。

use ht_settings::{
    Settings, JA_CONVERSION_LIVE, JA_CONVERSION_SENTENCE, JA_NEURAL_AUTO, JA_NEURAL_OFF,
    JA_NEURAL_QUALITY, LANGUAGE_JA, LANGUAGE_ZH, SELECT_DIGITS, SELECT_HOME, SELECT_QWER,
    START_ENGLISH, START_ZHUYIN, TOGGLE_BOTH, TOGGLE_LEFT, TOGGLE_NONE, TOGGLE_RIGHT,
    VARIANT_SIMPLIFIED, VARIANT_TRADITIONAL,
};

/// 下拉選項：設定檔內的值與畫面文字。
#[derive(Clone, Copy)]
pub struct Choice {
    /// 寫進 `settings.json` 的值。
    pub value: &'static str,
    /// 畫面文字。
    pub label: &'static str,
}

/// 控制項種類。
pub enum Kind {
    /// 開／關。
    Switch,
    /// 固定選項。
    Choice(&'static [Choice]),
    /// 文字輸入；值由 `Settings::set` 驗證。
    Text,
}

/// 一個可編輯的設定項目。
pub struct Opt {
    /// `ht-settings` 的設定鍵。
    pub key: &'static str,
    /// 項目標題。
    pub title: &'static str,
    /// 一行說明。
    pub help: &'static str,
    /// 控制項種類。
    pub kind: Kind,
    /// 所屬群組標題；陣列內相鄰且同群組的項目會放在同一個 `SettingGroup`。
    pub group: &'static str,
}

const LANGUAGE_CHOICES: &[Choice] = &[
    Choice {
        value: LANGUAGE_ZH,
        label: "中文",
    },
    Choice {
        value: LANGUAGE_JA,
        label: "日文",
    },
];

const TOGGLE_CHOICES: &[Choice] = &[
    Choice {
        value: TOGGLE_RIGHT,
        label: "右 Shift",
    },
    Choice {
        value: TOGGLE_BOTH,
        label: "左右 Shift",
    },
    Choice {
        value: TOGGLE_LEFT,
        label: "左 Shift",
    },
    Choice {
        value: TOGGLE_NONE,
        label: "不使用",
    },
];

const START_CHOICES: &[Choice] = &[
    Choice {
        value: START_ZHUYIN,
        label: "注音",
    },
    Choice {
        value: START_ENGLISH,
        label: "英文",
    },
];

const JA_NEURAL_CHOICES: &[Choice] = &[
    Choice {
        value: JA_NEURAL_AUTO,
        label: "自動",
    },
    Choice {
        value: JA_NEURAL_QUALITY,
        label: "品質優先",
    },
    Choice {
        value: JA_NEURAL_OFF,
        label: "關閉",
    },
];

const JA_CONVERSION_CHOICES: &[Choice] = &[
    Choice {
        value: JA_CONVERSION_LIVE,
        label: "逐字",
    },
    Choice {
        value: JA_CONVERSION_SENTENCE,
        label: "整句",
    },
];

const EMOJI_CHOICES: &[Choice] = &[
    Choice {
        value: "equals",
        label: "按 = 開啟",
    },
    Choice {
        value: "off",
        label: "關閉",
    },
];

const SELECTION_KEY_CHOICES: &[Choice] = &[
    Choice {
        value: SELECT_DIGITS,
        label: "數字排",
    },
    Choice {
        value: SELECT_QWER,
        label: "QWER 排",
    },
    Choice {
        value: SELECT_HOME,
        label: "ASDF 排",
    },
];

const SHIFT_SYMBOL_CHOICES: &[Choice] = &[
    Choice {
        value: "off",
        label: "全形",
    },
    Choice {
        value: "on",
        label: "半形",
    },
];

const OUTPUT_VARIANT_CHOICES: &[Choice] = &[
    Choice {
        value: VARIANT_TRADITIONAL,
        label: "繁體",
    },
    Choice {
        value: VARIANT_SIMPLIFIED,
        label: "簡體",
    },
];

const STYLE_SHIFT_SPACE_CHOICES: &[Choice] = &[
    Choice {
        value: "disabled",
        label: "不使用",
    },
    Choice {
        value: "fullwidth",
        label: "切換全半形",
    },
    Choice {
        value: "space",
        label: "插入空白",
    },
    Choice {
        value: "single",
        label: "開單字候選",
    },
];

const STYLE_PUNCTUATION_CHOICES: &[Choice] = &[
    Choice {
        value: "0c",
        label: "靈犀",
    },
    Choice {
        value: "microsoft",
        label: "微軟參考",
    },
    Choice {
        value: "standard",
        label: "小麥參考",
    },
    Choice {
        value: "chewing",
        label: "新酷音參考",
    },
];

const STYLE_SHIFT_LETTER_CHOICES: &[Choice] = &[
    Choice {
        value: "inline",
        label: "留在組字內",
    },
    Choice {
        value: "commit",
        label: "送出組字並輸入英文",
    },
    Choice {
        value: "lower",
        label: "打小寫字母",
    },
];

/// 注音分頁：學習、注音規則與輸出。
pub const ZH: [Opt; 9] = [
    Opt {
        key: "document-context",
        title: "學習",
        help: "依剛提交的文字調整後續選字。",
        kind: Kind::Switch,
        group: "學習與選字",
    },
    Opt {
        key: "punctuation",
        title: "提交時補標點",
        help: "送出注音後自動補上全形逗號；不需要時可關閉。",
        kind: Kind::Switch,
        group: "注音規則",
    },
    Opt {
        key: "ctrl-punctuation",
        title: "Ctrl＋標點打全形",
        help: "按住 Ctrl 再按 , . ; 等鍵時直接送出全形標點。",
        kind: Kind::Switch,
        group: "注音規則",
    },
    Opt {
        key: "toneless",
        title: "一聲跨聲調比對",
        help: "已完成的一聲音節會跨聲調比對，選成本最便宜的字；未打聲調鍵的音節不選字。",
        kind: Kind::Switch,
        group: "注音規則",
    },
    Opt {
        key: "zhuyin-error-hint",
        title: "注音錯誤提示",
        help: "打錯注音時在組字中提示，不會送出錯誤音節。",
        kind: Kind::Switch,
        group: "注音規則",
    },
    Opt {
        key: "cjk-latin-space",
        title: "漢字與英文間補空格",
        help: "送出時在漢字與英文字母相連處插入半形空格。",
        kind: Kind::Switch,
        group: "注音規則",
    },
    Opt {
        key: "shift-symbol-halfwidth",
        title: "Shift＋符號打半形",
        help: "按 Shift 打符號時使用半形；關閉時維持全形。",
        kind: Kind::Choice(SHIFT_SYMBOL_CHOICES),
        group: "注音規則",
    },
    Opt {
        key: "selection-keys",
        title: "候選選字鍵",
        help: "候選窗使用的選字鍵排列。",
        kind: Kind::Choice(SELECTION_KEY_CHOICES),
        group: "注音規則",
    },
    Opt {
        key: "output-variant",
        title: "輸出字形",
        help: "繁體或簡體輸出；簡體需要 OpenCC 轉換器。",
        kind: Kind::Choice(OUTPUT_VARIANT_CHOICES),
        group: "輸出",
    },
];

/// 日文分頁。
///
/// `ja-live-conversion` 是 `ja-conversion` 的舊 alias，保留給舊檔但不顯示；
/// `ja-model` 與 `ja-ambiguous` 沒有可用的 runtime 效果或已退休。
pub const JA: [Opt; 3] = [
    Opt {
        key: "ja-neural-mode",
        title: "神經轉換模式",
        help: "自動：差距小才呼叫模型；品質優先：放寬呼叫門檻；關閉：只走統計。",
        kind: Kind::Choice(JA_NEURAL_CHOICES),
        group: "轉換",
    },
    Opt {
        key: "ja-conversion",
        title: "変換方式",
        help: "逐字：邊打邊轉換；整句：打完才轉。",
        kind: Kind::Choice(JA_CONVERSION_CHOICES),
        group: "轉換",
    },
    Opt {
        key: "ja-learning",
        title: "寫入日文個人詞庫",
        help: "選字結果記進個人詞庫，下次優先出現。",
        kind: Kind::Switch,
        group: "候選與詞庫",
    },
];

/// 輸入分頁：快捷鍵、主要語言與中英切換。
pub const INPUT: [Opt; 6] = [
    Opt {
        key: "keybind-symbol-menu",
        title: "符號選單快捷鍵",
        help: "例如 ctrl+alt+;；必須有 Ctrl 或 Alt，儲存後引擎會熱重載。",
        kind: Kind::Text,
        group: "快捷鍵",
    },
    Opt {
        key: "keybind-emoji-palette",
        title: "表情選單快捷鍵",
        help: "例如 ctrl+alt+'；兩個動作不能綁同一個組合。",
        kind: Kind::Text,
        group: "快捷鍵",
    },
    Opt {
        key: "primary-language",
        title: "主要語言",
        help: "選日文時走日文轉換 lane；中文一律混打。",
        kind: Kind::Choice(LANGUAGE_CHOICES),
        group: "語言",
    },
    Opt {
        key: "toggle-key",
        title: "中英切換鍵",
        help: "單按哪一側 Shift 切換中英；不使用時在不支援其他切法的平台會固定從注音開始。",
        kind: Kind::Choice(TOGGLE_CHOICES),
        group: "鍵位與模式",
    },
    Opt {
        key: "start-mode",
        title: "啟動模式",
        help: "引擎啟動時先進入注音或英文。",
        kind: Kind::Choice(START_CHOICES),
        group: "鍵位與模式",
    },
    Opt {
        key: "emoji-shortcut",
        title: "Emoji 選單",
        help: "按 = 開啟 Emoji 選單，或完全關閉。",
        kind: Kind::Choice(EMOJI_CHOICES),
        group: "鍵位與模式",
    },
];

/// 輸入習慣分頁：Shift 組合與標點對照表。
pub const STYLE: [Opt; 3] = [
    Opt {
        key: "style-shift-space",
        title: "Shift＋空白",
        help: "Shift 加空白鍵要切換全半形、插入空白或開單字候選。",
        kind: Kind::Choice(STYLE_SHIFT_SPACE_CHOICES),
        group: "Shift 組合",
    },
    Opt {
        key: "style-shift-letter",
        title: "Shift＋字母",
        help: "Shift 加字母要留在組字內、送出組字，或直接打小寫。",
        kind: Kind::Choice(STYLE_SHIFT_LETTER_CHOICES),
        group: "Shift 組合",
    },
    Opt {
        key: "style-punctuation",
        title: "標點風格",
        help: "Ctrl 加標點時採用的標點對照表。",
        kind: Kind::Choice(STYLE_PUNCTUATION_CHOICES),
        group: "標點",
    },
];

/// 把預設值翻成畫面文字。
pub fn default_label(opt: &Opt, defaults: &Settings) -> String {
    let value = defaults.value(opt.key).unwrap_or_default();
    match &opt.kind {
        Kind::Switch => switch_label(&value).to_string(),
        Kind::Choice(choices) => choices
            .iter()
            .find(|choice| choice.value == value)
            .map(|choice| choice.label.to_string())
            .unwrap_or(value),
        Kind::Text => value,
    }
}

/// 開／關的畫面文字。
pub fn switch_label(value: &str) -> &'static str {
    if value == "on" {
        "開"
    } else {
        "關"
    }
}

/// 說明加上預設值標記；「預設值：」放在獨立一行。
///
/// `SettingItem::description` 收的是 GPUI `Text`，`Text` 的排版會把 `\n` 當成
/// 換行，因此不需要另外拆成兩個元件。
pub fn description(opt: &Opt, defaults: &Settings) -> String {
    format!("{}\n預設值：{}", opt.help, default_label(opt, defaults))
}

/// chord 語法說明，順序固定：格式、修飾鍵、可用按鍵。
pub struct ChordHelp {
    /// 「格式：…」；使用該欄位的平台預設值。
    pub format: String,
    /// 修飾鍵規則。
    pub modifiers: &'static str,
    /// 可用按鍵清單。
    pub keys: &'static str,
}

/// 文字快捷鍵欄位要顯示的 chord 語法說明。
pub fn chord_help(opt: &Opt, defaults: &Settings) -> ChordHelp {
    ChordHelp {
        format: format!("格式：{}", default_label(opt, defaults)),
        modifiers: "可用修飾鍵：ctrl、alt、shift；至少要有一個 ctrl 或 alt",
        keys: "按鍵：單一字元（字母、數字、標點，例如 , . ; /）、f1–f12，或具名鍵\n      \
               enter／escape／backspace／space／tab／delete／home／end／\n      \
               pageup／pagedown／up／down／left／right",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ht_settings::Settings;

    fn all_options() -> impl Iterator<Item = &'static Opt> {
        ZH.iter()
            .chain(JA.iter())
            .chain(INPUT.iter())
            .chain(STYLE.iter())
    }

    #[test]
    fn test_every_option_exists_in_ht_settings() {
        let keys = ht_settings::keys();
        for opt in all_options() {
            assert!(
                keys.contains_key(opt.key),
                "{} 不是 ht-settings 認得的設定鍵",
                opt.key
            );
        }
    }

    #[test]
    fn test_mixed_input_is_not_exposed_in_input_page() {
        assert!(
            INPUT.iter().all(|opt| opt.key != "mixed-input"),
            "混打已移除開關，輸入頁不能再出現 mixed-input"
        );
    }

    #[test]
    fn test_default_label_is_never_empty() {
        let defaults = Settings::default_for_platform("linux");
        for opt in all_options() {
            assert!(
                !default_label(opt, &defaults).is_empty(),
                "{} 沒有預設值標記",
                opt.key
            );
            assert!(description(opt, &defaults).contains("預設值："));
        }
    }

    #[test]
    fn test_description_puts_default_on_its_own_line() {
        let defaults = Settings::default_for_platform("linux");
        for opt in all_options() {
            let description = description(opt, &defaults);
            let expected = format!("{}\n預設值：{}", opt.help, default_label(opt, &defaults));
            assert_eq!(description, expected, "{} 的說明排版不符合預期", opt.key);
            assert!(
                !description.contains('　'),
                "{} 仍用全形空格接同一行",
                opt.key
            );
        }
    }

    #[test]
    fn test_keybind_help_uses_each_fields_default_chord() {
        let defaults = Settings::default_for_platform("linux");
        let symbol = INPUT
            .iter()
            .find(|opt| opt.key == "keybind-symbol-menu")
            .expect("符號選單欄位");
        let help = chord_help(symbol, &defaults);
        assert_eq!(help.format, "格式：ctrl+alt+;");
        assert_eq!(
            help.modifiers,
            "可用修飾鍵：ctrl、alt、shift；至少要有一個 ctrl 或 alt"
        );
        assert!(help
            .keys
            .starts_with("按鍵：單一字元（字母、數字、標點，例如 , . ; /）、f1–f12，或具名鍵"));
        assert!(help.keys.contains("backspace"));
        assert!(help
            .keys
            .contains("pageup／pagedown／up／down／left／right"));

        let emoji = INPUT
            .iter()
            .find(|opt| opt.key == "keybind-emoji-palette")
            .expect("表情選單欄位");
        assert_eq!(chord_help(emoji, &defaults).format, "格式：ctrl+alt+'");
    }

    #[test]
    fn test_linux_defaults_are_kept_for_legacy_files() {
        let defaults = Settings::default_for_platform("linux");
        assert_eq!(
            defaults.value("toggle-key").as_deref(),
            Some("right"),
            "舊檔的 toggle-key 預設值仍可查詢"
        );
        assert_eq!(
            defaults.value("start-mode").as_deref(),
            Some("zhuyin"),
            "舊檔的 start-mode 預設值仍可查詢"
        );
    }

    #[test]
    fn test_retired_options_are_not_exposed_in_ui() {
        let retired = [
            "space-selects",
            "candidate-cursor",
            "candidate-layout",
            "advance-after-select",
            "emoji-equals-first",
            "ja-ambiguous",
            "ja-symbols",
            "ja-model",
            "model-mode",
            "model-residency-mb",
            "allow-placeholders",
            "style-tab",
            "style-up",
            "style-candidate-tab",
            "style-candidate-space",
            "style-page-size",
            "style-shift-delete",
            "style-candidate-navigation",
        ];
        for opt in all_options() {
            assert!(!retired.contains(&opt.key), "{} 已從 UI 移除", opt.key);
        }
    }

    #[test]
    fn test_alias_options_are_hidden() {
        let aliases = ["selection", "ja-live-conversion", "left-shift", "language"];
        for opt in all_options() {
            assert!(!aliases.contains(&opt.key), "{} 是 alias，不進 UI", opt.key);
        }
    }

    #[test]
    fn test_choice_values_are_accepted_by_settings() {
        let keys = ht_settings::keys();
        for opt in all_options() {
            let Kind::Choice(choices) = &opt.kind else {
                continue;
            };
            let allowed = keys.get(opt.key).cloned().unwrap_or_default();
            for choice in *choices {
                assert!(
                    allowed.split('|').any(|value| value == choice.value),
                    "{} 不接受 {}（可用：{}）",
                    opt.key,
                    choice.value,
                    allowed
                );
            }
        }
    }
}
