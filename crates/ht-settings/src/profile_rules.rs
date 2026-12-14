//! 輸入習慣的規則項目：鍵、允許值與讀寫。
//!
//! 對照前身 `internal/settings/profile_rules.go`。規則本身是
//! [`ht_core::inputstyle::Rules`]，這裡只補上設定檔用的鍵與顯示名稱。

use ht_core::inputstyle::Rules;

use crate::settings::{SetError, Settings, SettingsError};

/// 一條規則項目的定義。
#[derive(Clone, Copy)]
pub(crate) struct RuleSpec {
    /// 設定鍵。
    pub(crate) key: &'static str,
    /// 允許值。
    pub(crate) values: &'static [&'static str],
    /// 讀取規則目前的值。
    pub(crate) get: fn(&Rules) -> String,
    /// 寫入規則。
    pub(crate) set: fn(&mut Rules, &str),
}

pub(crate) fn rule_specs() -> Vec<RuleSpec> {
    vec![
        RuleSpec {
            key: "style-shift-space",
            values: &["disabled", "fullwidth", "space", "single"],
            get: |rules| rules.shift_space.clone(),
            set: |rules, value| rules.shift_space = value.to_string(),
        },
        RuleSpec {
            key: "style-punctuation",
            values: &["hachitype", "microsoft", "standard", "chewing"],
            get: |rules| rules.punctuation.clone(),
            set: |rules, value| rules.punctuation = value.to_string(),
        },
        RuleSpec {
            key: "style-shift-letter",
            values: &["inline", "commit", "lower"],
            get: |rules| rules.shift_letter.clone(),
            set: |rules, value| rules.shift_letter = value.to_string(),
        },
    ]
}

pub(crate) fn lookup_rule(key: &str) -> Option<RuleSpec> {
    rule_specs().into_iter().find(|spec| spec.key == key)
}

impl Settings {
    /// 修改目前輸入習慣的一條規則；不是規則鍵時回傳 `false`。
    pub(crate) fn set_rule(&mut self, key: &str, value: &str) -> Result<bool, SettingsError> {
        let Some(spec) = lookup_rule(key) else {
            return Ok(false);
        };
        let mut store = self.profile_store();
        for profile in &mut store.items {
            if profile.id == store.active {
                (spec.set)(&mut profile.rules, value);
                profile
                    .rules
                    .validate()
                    .map_err(|err| SetError::Message(err.to_string()))?;
            }
        }
        self.put_profile_store(store);
        Ok(true)
    }
}
