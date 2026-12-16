//! 輸入習慣（profile）：完整、不可變的規則快照。
//!
//! 對照前身 `internal/settings/profiles.go`。內建目錄更新不會改動已選用的風格
//! 或使用者的複本。這裡只管資料與驗證；設定程式的說明文字與頁面不在本 crate。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ht_core::inputstyle::{self, Preset, Rules};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::profile_rules::lookup_rule;
use crate::settings::{on_off, SetError, Settings, SettingsError};

/// 由輸入習慣管理的設定鍵。
///
/// `mixed-input`、`caps-lock-english` 與 `english-autocomplete` 已從 JSON
/// 契約移除：舊檔的 `input_profile.values` 若還有它們，讀取時直接丟棄，不進
/// 快照也不寫回。`advance-after-select`、`candidate-cursor`、
/// `candidate-layout`、`emoji-equals-first` 與 `space-selects` 這一輪也退休，
/// 舊風格同樣只丟棄。`toneless` 已隨旗標移除（`653538e`）從 `PROFILE_KEYS`
/// 退休，舊快照的 `values.toneless` 走同一條丟棄路徑，不得鎖成唯讀。引擎一律對中文使用者用混打模式；Caps Lock 只改字面大小寫，
/// 不切換模式；英文 run 的 Tab 一律出拼字建議。
pub(crate) const PROFILE_KEYS: [&str; 5] = [
    "toggle-key",
    "esc-clear",
    "selection-keys",
    "emoji-shortcut",
    "ctrl-punctuation",
];

/// 一個完整的設定快照。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    /// 風格代號。
    #[serde(default)]
    pub id: String,
    /// 顯示名稱。
    #[serde(default)]
    pub name: String,
    /// 是否為內建風格。
    #[serde(default)]
    pub builtin: bool,
    /// 來源代號。
    #[serde(default)]
    pub source: String,
    /// 快照的規則版本。
    #[serde(default)]
    pub version: i32,
    /// 風格管理的設定值。
    #[serde(default)]
    pub values: BTreeMap<String, String>,
    /// 輸入習慣規則。
    #[serde(default)]
    pub rules: Rules,
}

/// 設定檔 `input_profile` 的內容。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct ProfileStore {
    /// 目前選用的風格代號。
    #[serde(default)]
    pub(crate) active: String,
    /// 已保存的風格。
    #[serde(default)]
    pub(crate) items: Vec<Profile>,
}

/// 輸入習慣的操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileAction {
    /// 選用既有風格。
    Select,
    /// 複製成自訂風格。
    Copy,
    /// 改名；只接受自訂風格。
    Rename,
    /// 刪除；只接受非使用中的自訂風格。
    Delete,
}

impl ProfileAction {
    /// 由命令列字串解析。
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "select" => Some(ProfileAction::Select),
            "copy" => Some(ProfileAction::Copy),
            "rename" => Some(ProfileAction::Rename),
            "delete" => Some(ProfileAction::Delete),
            _ => None,
        }
    }
}

fn profile_error(message: impl Into<String>) -> SetError {
    SetError::Message(message.into())
}

/// 內建目錄裡有這個代號嗎。
fn reserved(id: &str) -> bool {
    inputstyle::get(id).is_some()
}

fn valid_profile_name(name: &str) -> bool {
    let count = name.chars().count();
    name == name.trim() && (1..=80).contains(&count) && !name.chars().any(char::is_control)
}

fn valid_profile_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn managed_key(key: &str) -> bool {
    // 舊檔的 mixed-input 與 english-autocomplete 視為已退休鍵：接受它們、
    // 但讀取時丟棄其值。
    key == "mixed-input"
        || key == "english-autocomplete"
        || lookup_rule(key).is_some()
        || key == "left-shift"
        || PROFILE_KEYS.contains(&key)
}

fn inputstyle_default_rules() -> Rules {
    inputstyle::get(inputstyle::BUILTIN_ID)
        .map(|preset| preset.rules)
        .unwrap_or_default()
}

/// 舊風格快照裡已退休的 `values` 鍵；讀取與存檔都丟棄。
const RETIRED_PROFILE_VALUES: [&str; 9] = [
    "mixed-input",
    "caps-lock-english",
    "english-autocomplete",
    "advance-after-select",
    "candidate-cursor",
    "candidate-layout",
    "emoji-equals-first",
    "space-selects",
    // `653538e` 從 `PROFILE_KEYS` 移除；舊快照的 `toneless` 只能被忽略，
    // 不能因為不認得就鎖成唯讀。
    "toneless",
];

/// 舊風格 `rules` 裡已退休的欄位；存檔不寫回，讀取時補回預設。
const RETIRED_RULE_FIELDS: [&str; 7] = [
    "candidate_navigation",
    "shift_delete",
    "up",
    "candidate_tab",
    "candidate_page_size",
    "tab",
    "candidate_space",
];

/// 把退休的規則欄位補回內建預設，讓 `Rules::validate` 不會因為缺欄位而失敗。
fn restore_retired_rules(rules: &mut Rules) {
    let defaults = inputstyle_default_rules();
    rules.candidate_navigation = defaults.candidate_navigation;
    rules.shift_delete = defaults.shift_delete;
    rules.up = defaults.up;
    rules.candidate_tab = defaults.candidate_tab;
    rules.candidate_page_size = defaults.candidate_page_size;
    rules.tab = defaults.tab;
    rules.candidate_space = defaults.candidate_space;
}

/// 舊快照的規則值可能沿用快照的來源代號（已退休的內建風格代號）。來源已不在
/// 目錄時把這種值映射到現行內建代號：`Rules::validate` 不認得舊值，不映射就
/// 會把整份設定鎖成唯讀。其餘欄位（`candidate_navigation`、`shift_delete`、
/// `up`、`tab`）都已退休，由 [`restore_retired_rules`] 補回預設。
fn migrate_retired_rule_values(rules: &mut Rules, source: &str) {
    if reserved(source) {
        return;
    }
    if rules.punctuation == source {
        rules.punctuation = inputstyle::BUILTIN_ID.to_string();
    }
}

/// 這筆內建快照是不是「已退休」：`id` 與 `source` 都不在現行目錄，而且內容
/// 完全讀得懂（`values` 只有現行或已退休的鍵、規則正規化後合法）。
///
/// 內容讀不懂（例如較新格式的新鍵或新規則值）就不算已退休，維持交給
/// validation 判唯讀，不會因為丟掉而失去「不認得」的訊號。
fn is_retired_builtin_snapshot(profile: &Profile) -> bool {
    if !profile.builtin || reserved(&profile.id) || reserved(&profile.source) {
        return false;
    }
    if profile
        .values
        .keys()
        .any(|key| !managed_key(key) && !RETIRED_PROFILE_VALUES.contains(&key.as_str()))
    {
        return false;
    }
    let mut rules = profile.rules.clone();
    migrate_retired_rule_values(&mut rules, &profile.source);
    restore_retired_rules(&mut rules);
    rules.validate().is_ok()
}

/// 從序列化後的 `input_profile` 移除退休規則欄位。
fn strip_retired_rule_fields(value: &mut Value) {
    let Some(items) = value.get_mut("items").and_then(Value::as_array_mut) else {
        return;
    };
    for item in items {
        let Some(rules) = item.get_mut("rules").and_then(Value::as_object_mut) else {
            continue;
        };
        for key in RETIRED_RULE_FIELDS {
            rules.remove(key);
        }
    }
}

fn builtin_profile(preset: &Preset) -> Profile {
    let behavior = &preset.behavior;
    let values = BTreeMap::from([
        ("toggle-key", behavior.toggle_key.clone()),
        ("esc-clear", on_off(behavior.esc_clear)),
        ("selection-keys", behavior.selection_keys.clone()),
        ("emoji-shortcut", behavior.emoji_shortcut.clone()),
        ("ctrl-punctuation", on_off(behavior.ctrl_punctuation)),
    ])
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect();
    Profile {
        id: preset.id.clone(),
        name: preset.name.clone(),
        builtin: true,
        source: preset.id.clone(),
        version: inputstyle::VERSION,
        values,
        rules: preset.rules.clone(),
    }
}

/// 位元組的 SHA-256，小寫十六進位。
///
/// sha2 0.11 的輸出型別不再實作 `LowerHex`，整數格式化字串要自己轉。
fn sha256_hex(data: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(data) {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn new_profile_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let mut seed = Vec::with_capacity(28);
    seed.extend_from_slice(&std::process::id().to_le_bytes());
    seed.extend_from_slice(&nanos.to_le_bytes());
    seed.extend_from_slice(&COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    let digest = sha256_hex(&seed);
    format!("custom-{}", &digest[..24])
}

/// 嚴格解析 `input_profile`：有不認得的成員就視為較新格式。
fn parse_store(raw: &Value) -> Option<ProfileStore> {
    let object = raw.as_object()?;
    if !only_keys(object, &["active", "items"]) {
        return None;
    }
    let items = object.get("items")?.as_array()?;
    for item in items {
        let profile = item.as_object()?;
        if !only_keys(
            profile,
            &[
                "id", "name", "builtin", "source", "version", "values", "rules",
            ],
        ) {
            return None;
        }
        let values = profile.get("values")?.as_object()?;
        if values.values().any(|value| !value.is_string()) {
            return None;
        }
        let rules = profile.get("rules")?.as_object()?;
        if !only_keys(
            rules,
            &[
                // 已退休欄位：舊 store 一定含它，讀取時忽略，不能因此把使用者的
                // 風格判成無效並鎖成唯讀。candidate_enter 已移除，Enter 一律走
                // 兩段式選字。
                "caps_letter",
                "candidate_enter",
                "candidate_navigation",
                "shift_delete",
                "up",
                "candidate_tab",
                "candidate_page_size",
                "version",
                "punctuation",
                "shift_space",
                "tab",
                "candidate_space",
                "shift_letter",
            ],
        ) {
            return None;
        }
    }
    serde_json::from_value(raw.clone()).ok()
}

fn only_keys(object: &serde_json::Map<String, Value>, allowed: &[&str]) -> bool {
    object.keys().all(|key| allowed.contains(&key.as_str()))
}

impl Settings {
    /// 已退休的內建風格快照：`id` 與 `source` 都已不在現行目錄。改名前的內建
    /// 風格就是這個形狀；舊代號不再特別處理，整筆視為已退休值忽略（丟棄），
    /// 不改名遷移。`active` 指到它時退回預設內建風格，快照值沿用目前設定
    /// （扁平欄位），不得因此把設定鎖成唯讀。
    ///
    /// `source` 仍在目錄、只有 `id` 不在的情形不是已退休快照，而是本版不認得
    /// 的較新格式，維持交給 validation 判唯讀。
    fn retire_retired_builtin_snapshots(&self, store: &mut ProfileStore) {
        let active = store.active.clone();
        let mut active_retired = false;
        store.items.retain(|profile| {
            let retired = is_retired_builtin_snapshot(profile);
            if retired && profile.id == active {
                active_retired = true;
            }
            !retired
        });
        if !active_retired {
            return;
        }
        store.active = inputstyle::BUILTIN_ID.to_string();
        if store.items.iter().any(|profile| profile.id == store.active) {
            return;
        }
        store.items.push(Profile {
            id: inputstyle::BUILTIN_ID.to_string(),
            name: inputstyle::BUILTIN_NAME.to_string(),
            builtin: true,
            source: inputstyle::BUILTIN_ID.to_string(),
            version: inputstyle::VERSION,
            values: self.profile_values(),
            rules: inputstyle_default_rules(),
        });
    }

    /// 丟掉舊快照的退休值、把退休的規則欄位正規化，並忽略已退休的內建快照。
    fn normalize_store(&self, store: &mut ProfileStore) {
        self.retire_retired_builtin_snapshots(store);
        for profile in &mut store.items {
            profile
                .values
                .retain(|key, _| !RETIRED_PROFILE_VALUES.contains(&key.as_str()));
            migrate_retired_rule_values(&mut profile.rules, &profile.source);
            restore_retired_rules(&mut profile.rules);
        }
    }

    /// 風格管理的設定值快照。
    pub(crate) fn profile_values(&self) -> BTreeMap<String, String> {
        let mut values = BTreeMap::new();
        for key in PROFILE_KEYS {
            if let Some(value) = self.value(key) {
                values.insert(key.to_string(), value);
            }
        }
        values
    }

    /// 設定檔中的風格清單；沒有或讀不懂時用「我的原有設定」。
    pub(crate) fn profile_store(&self) -> ProfileStore {
        if let Some(raw) = self.profiles.as_ref() {
            if let Ok(mut store) = serde_json::from_value::<ProfileStore>(raw.clone()) {
                self.normalize_store(&mut store);
                return store;
            }
        }
        ProfileStore {
            active: "legacy".to_string(),
            items: vec![Profile {
                id: "legacy".to_string(),
                name: "我的原有設定".to_string(),
                builtin: false,
                source: "legacy".to_string(),
                version: inputstyle::VERSION,
                values: self.profile_values(),
                rules: inputstyle_default_rules(),
            }],
        }
    }

    pub(crate) fn put_profile_store(&mut self, mut store: ProfileStore) {
        self.normalize_store(&mut store);
        let mut value = serde_json::to_value(store).ok();
        if let Some(raw) = value.as_mut() {
            strip_retired_rule_fields(raw);
        }
        self.profiles = value;
    }

    /// 目前選用的風格。
    pub fn active_profile(&self, goos: &str) -> Profile {
        let store = self.profile_store();
        if let Some(profile) = store.items.iter().find(|p| p.id == store.active) {
            return profile.clone();
        }
        match inputstyle::get_for_platform(inputstyle::BUILTIN_ID, goos) {
            Some(preset) => builtin_profile(&preset),
            None => Profile::default(),
        }
    }

    /// 目前風格實際生效的規則。
    pub fn profile_rules(&self, goos: &str) -> Rules {
        if self.profile_invalid {
            return inputstyle_default_rules();
        }
        self.active_profile(goos).rules
    }

    /// 目前風格的指紋；改名不會改變它。
    pub fn profile_fingerprint(&self, goos: &str) -> String {
        let profile = self.active_profile(goos);
        let payload = serde_json::json!({
            "ID": profile.id,
            "Values": self.profile_values(),
            "Rules": profile.rules,
        });
        let bytes = serde_json::to_vec(&payload).unwrap_or_default();
        sha256_hex(&bytes)
    }

    /// 這一項是否由選用的風格固定。
    pub fn profile_locked(&self, key: &str, goos: &str) -> bool {
        managed_key(key) && self.active_profile(goos).builtin
    }

    pub(crate) fn sync_profile(&mut self) {
        if self.profiles.is_none() {
            let store = self.profile_store();
            self.put_profile_store(store);
            return;
        }
        let mut store = self.profile_store();
        for profile in &mut store.items {
            if profile.id == store.active && !profile.builtin {
                profile.values = self.profile_values();
            }
        }
        self.put_profile_store(store);
    }

    pub(crate) fn apply_profile(
        &mut self,
        profile: &Profile,
        goos: &str,
    ) -> Result<(), SettingsError> {
        profile
            .rules
            .validate()
            .map_err(|err| profile_error(err.to_string()))?;
        let mut next = self.clone();
        next.profiles = None;
        for key in PROFILE_KEYS {
            let Some(value) = profile.values.get(key) else {
                return Err(profile_error(format!("風格缺少設定：{key}")).into());
            };
            next.apply_set(key, value, goos)?;
        }
        next.profiles = self.profiles.clone();
        *self = next;
        Ok(())
    }

    /// 這個風格能不能套用在目前的鍵盤排列上。
    ///
    /// 注音鍵盤固定標準大千，所有風格都可套用。
    pub fn profile_availability(&self, _profile: &Profile) -> Result<(), String> {
        Ok(())
    }

    /// 列出內建目錄與已保存的自訂風格。
    pub fn profiles(&self, goos: &str) -> Vec<Profile> {
        let store = self.profile_store();
        let mut out = Vec::new();
        for preset in inputstyle::presets_for_platform(goos) {
            let mut profile = builtin_profile(&preset);
            if let Some(saved) = store.items.iter().find(|saved| saved.id == profile.id) {
                profile = saved.clone();
            }
            out.push(profile);
        }
        out.extend(store.items.iter().filter(|p| !p.builtin).cloned());
        out
    }

    /// 選用、複製、改名或刪除輸入習慣。
    ///
    /// 失敗時不改動目前的設定。
    pub fn profile_action(
        &mut self,
        action: ProfileAction,
        id: &str,
        name: &str,
        goos: &str,
    ) -> Result<(), SettingsError> {
        if self.read_only {
            return Err(SettingsError::ReadOnly);
        }
        let mut next = self.clone();
        let mut store = next.profile_store();
        let idx = store.items.iter().position(|p| p.id == id);
        let mut profile = match idx {
            Some(index) => store.items[index].clone(),
            None => match inputstyle::get_for_platform(id, goos) {
                Some(preset) => builtin_profile(&preset),
                None => return Err(profile_error("找不到指定的輸入習慣").into()),
            },
        };
        let mut append = false;
        match action {
            ProfileAction::Select | ProfileAction::Copy => {
                next.profile_availability(&profile).map_err(profile_error)?;
                if action == ProfileAction::Copy {
                    let name = name.trim();
                    if !valid_profile_name(name) {
                        return Err(profile_error("名稱須為 1～80 字，不能包含控制字元").into());
                    }
                    if store.items.len() >= 64 {
                        return Err(profile_error("自訂風格已達上限，請先刪除不使用的風格").into());
                    }
                    profile.id = new_profile_id();
                    profile.name = name.to_string();
                    profile.builtin = false;
                    append = true;
                }
                next.apply_profile(&profile, goos)?;
                // 選用目錄裡的內建風格時也保存快照，之後目錄更新不會改動已選用的風格。
                if append || idx.is_none() {
                    store.items.push(profile.clone());
                }
                store.active = profile.id.clone();
            }
            ProfileAction::Rename => {
                if profile.builtin {
                    return Err(profile_error("內建風格不能改名；請先複製成自訂").into());
                }
                let name = name.trim();
                if !valid_profile_name(name) {
                    return Err(profile_error("名稱須為 1～80 字，不能包含控制字元").into());
                }
                if let Some(index) = idx {
                    store.items[index].name = name.to_string();
                }
            }
            ProfileAction::Delete => {
                if profile.builtin {
                    return Err(profile_error("內建風格不能刪除").into());
                }
                if store.active == id {
                    return Err(profile_error("請先切換至其他風格，再刪除目前的風格").into());
                }
                if let Some(index) = idx {
                    store.items.remove(index);
                }
            }
        }
        next.put_profile_store(store);
        next.validate_profile_combination(goos)?;
        *self = next;
        Ok(())
    }

    /// 讀取 `input_profile`：不認得的格式只讀，但仍可用扁平欄位讀取。
    pub(crate) fn load_profiles(&mut self, raw: Value) {
        self.profiles = Some(raw.clone());
        self.profile_invalid = true;
        let Some(mut store) = parse_store(&raw) else {
            self.read_only = true;
            return;
        };
        // mixed_input、caps-lock-english 與 english-autocomplete 已從契約移除；
        // 舊快照的值直接丟棄，不進記憶體也不寫回，更不能因此把風格判成無效。
        // 這一輪退休的 candidate／emoji／space 鍵也走同一條路。已退休的內建
        // 風格快照同樣在這裡丟棄，active 退回預設內建風格。
        self.normalize_store(&mut store);
        if store.active.is_empty() || store.items.is_empty() || store.items.len() > 64 {
            self.read_only = true;
            return;
        }
        let mut seen = BTreeSet::new();
        let mut found = false;
        for profile in &store.items {
            if !valid_profile_id(&profile.id)
                || !seen.insert(profile.id.clone())
                || !valid_profile_name(&profile.name)
                || profile.version != inputstyle::VERSION
                || profile.rules.version != inputstyle::VERSION
                || profile.rules.validate().is_err()
            {
                self.read_only = true;
                return;
            }
            if reserved(&profile.id) != profile.builtin
                || (!reserved(&profile.id)
                    && profile.id != "legacy"
                    && !profile.id.starts_with("custom-"))
            {
                self.read_only = true;
                return;
            }
            for key in profile.values.keys() {
                if !managed_key(key) || key == "left-shift" {
                    self.read_only = true;
                    return;
                }
            }
            if profile.builtin && !reserved(&profile.id) {
                self.read_only = true;
                return;
            }
            let mut check = self.clone();
            if check.apply_profile(profile, "linux").is_err() {
                self.read_only = true;
                return;
            }
            if profile.id == store.active {
                found = true;
            }
        }
        if !found {
            self.read_only = true;
            return;
        }
        self.profile_invalid = false;
        let active = self.active_profile("linux");
        if self.apply_profile(&active, "linux").is_err() {
            self.read_only = true;
            self.profile_invalid = true;
        }
        self.put_profile_store(store);
        if self.validate_profile_combination("linux").is_err() {
            self.read_only = true;
            self.profile_invalid = true;
        }
    }

    /// 目前設定組合是否可用；衝突時回傳給人讀的原因。
    pub(crate) fn validate_profile_combination(&self, goos: &str) -> Result<(), SettingsError> {
        let profile = self.active_profile(goos);
        self.profile_availability(&profile).map_err(profile_error)?;
        Ok(())
    }
}

/// 全新安裝的設定：選用內建「HachiType」，只留這一個風格。
pub(crate) fn fresh_settings(goos: &str) -> Settings {
    let mut settings = Settings::default_for_platform(goos);
    settings
        .profile_action(ProfileAction::Select, inputstyle::BUILTIN_ID, "", goos)
        .expect("內建輸入習慣必須合法");
    let mut store = settings.profile_store();
    if !store.items.is_empty() {
        store.items.remove(0);
    }
    settings.put_profile_store(store);
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    /// sha2 0.11 的輸出型別不再實作 `LowerHex`，指紋與自訂 id 的十六進位要
    /// 自己轉；內容必須仍是標準的 SHA-256 小寫十六進位。
    #[test]
    fn sha256_hex_matches_known_vectors() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    /// 舊版 store 的 `values` 一定有 `caps-lock-english`；欄位已退休，讀取時
    /// 丟棄，不能讓整個風格變成 invalid／唯讀。
    #[test]
    fn old_store_with_caps_lock_english_stays_readable() {
        let mut settings = fresh_settings("linux");
        let mut raw = serde_json::to_value(settings.profile_store()).expect("序列化風格");
        let items = raw["items"].as_array_mut().expect("items 陣列");
        assert!(!items.is_empty(), "預設 store 要有風格");
        for item in items {
            item["values"]["caps-lock-english"] = serde_json::json!("on");
        }
        settings.load_profiles(raw);
        assert!(
            !settings.read_only(),
            "舊 store 的 caps-lock-english 只能被忽略，不能鎖成唯讀"
        );
        assert!(
            !settings.profile_invalid,
            "讀得懂舊 store 時不能標成 invalid"
        );
        for profile in settings.profile_store().items {
            assert!(
                !profile.values.contains_key("caps-lock-english"),
                "退休欄位不能留在風格快照"
            );
        }
    }

    /// 舊 `values` 的 `caps-lock-english` 只能被忽略：不留在快照、也不產生
    /// 「本版不認得」之類的警示。
    #[test]
    fn old_store_caps_lock_english_value_is_dropped_without_notes() {
        let mut settings = fresh_settings("linux");
        let mut raw = serde_json::to_value(settings.profile_store()).expect("序列化風格");
        let items = raw["items"].as_array_mut().expect("items 陣列");
        for item in items {
            item["values"]["caps-lock-english"] = serde_json::json!("on");
        }
        settings.load_profiles(raw);
        assert!(!settings.read_only());
        assert!(!settings.profile_invalid);
        assert!(
            !settings
                .notes()
                .iter()
                .any(|note| note.contains("caps-lock-english")),
            "退休欄位不該產生警示：{:?}",
            settings.notes()
        );
        let saved = serde_json::to_string(&settings.profile_store()).expect("序列化風格");
        assert!(
            !saved.contains("caps-lock-english"),
            "退休欄位不該寫回：{saved}"
        );
    }

    /// 舊版 store 的 `values` 一定有 `english-autocomplete`；欄位已退休，
    /// 讀取時丟棄，不能讓整個風格變成 invalid／唯讀，也不能寫回。
    #[test]
    fn old_store_with_english_autocomplete_stays_readable() {
        let mut settings = fresh_settings("linux");
        let mut raw = serde_json::to_value(settings.profile_store()).expect("序列化風格");
        let items = raw["items"].as_array_mut().expect("items 陣列");
        assert!(!items.is_empty(), "預設 store 要有風格");
        for item in items {
            item["values"]["english-autocomplete"] = serde_json::json!("off");
        }
        settings.load_profiles(raw);
        assert!(
            !settings.read_only(),
            "舊 store 的 english-autocomplete 只能被忽略，不能鎖成唯讀"
        );
        assert!(
            !settings.profile_invalid,
            "讀得懂舊 store 時不能標成 invalid"
        );
        for profile in settings.profile_store().items {
            assert!(
                !profile.values.contains_key("english-autocomplete"),
                "退休欄位不能留在風格快照"
            );
        }
        assert!(
            !settings
                .notes()
                .iter()
                .any(|note| note.contains("english-autocomplete")),
            "退休欄位不該產生警示：{:?}",
            settings.notes()
        );
        let saved = serde_json::to_string(&settings.profile_store()).expect("序列化風格");
        assert!(
            !saved.contains("english-autocomplete"),
            "退休欄位不該寫回：{saved}"
        );
    }

    /// 舊版 store 的 rules 一定有 `caps_letter`；欄位已退休，但不能讓整個
    /// 風格變成 invalid／唯讀。
    #[test]
    fn old_store_with_caps_letter_stays_readable() {
        let mut settings = fresh_settings("linux");
        let mut raw = serde_json::to_value(settings.profile_store()).expect("序列化風格");
        let items = raw["items"].as_array_mut().expect("items 陣列");
        assert!(!items.is_empty(), "預設 store 要有風格");
        for item in items {
            item["rules"]["caps_letter"] = serde_json::json!("platform");
        }
        settings.load_profiles(raw);
        assert!(
            !settings.read_only(),
            "舊 store 的 caps_letter 只能被忽略，不能鎖成唯讀"
        );
        assert!(
            !settings.profile_invalid,
            "讀得懂舊 store 時不能標成 invalid"
        );
    }

    /// 舊版內建風格代號的佔位字串。實際代號不留在程式與測試裡（品牌字串
    /// gate）；載入時只看「`id` 與 `source` 都不在現行目錄」就當成已退休的
    /// 內建快照，不認得是哪一代。
    const RETIRED_BUILTIN_ID: &str = "retired-builtin";

    /// 已退休的內建風格快照（`id` 與 `source` 都不在現行目錄）不再改名遷移：
    /// 整筆視為已退休值丟棄，active 指到它時退回預設內建風格，不得鎖成唯讀。
    #[test]
    fn old_store_retired_builtin_snapshot_is_ignored_and_active_falls_back() {
        let mut settings = fresh_settings("linux");
        let mut raw = serde_json::to_value(settings.profile_store()).expect("序列化風格");
        let items = raw["items"].as_array_mut().expect("items 陣列");
        assert!(!items.is_empty(), "預設 store 要有風格");
        for item in items {
            item["id"] = serde_json::json!(RETIRED_BUILTIN_ID);
            item["source"] = serde_json::json!(RETIRED_BUILTIN_ID);
        }
        raw["active"] = serde_json::json!(RETIRED_BUILTIN_ID);
        settings.load_profiles(raw);
        assert!(!settings.read_only(), "已退休的內建風格快照不得鎖成唯讀");
        assert!(
            !settings.profile_invalid,
            "已退休的內建風格快照不得標成 invalid"
        );
        let active = settings.active_profile("linux");
        assert_eq!(active.id, "hachitype", "active 要退回預設內建風格");
        assert_eq!(active.name, "HachiType");
        assert!(active.builtin);
        assert!(
            !settings
                .profile_store()
                .items
                .iter()
                .any(|profile| profile.id == RETIRED_BUILTIN_ID),
            "已退休的快照不得留在 store"
        );
        assert!(
            settings.profile_locked("toggle-key", "linux"),
            "退回預設內建風格後設定仍由風格鎖住"
        );
    }

    /// 已退休形狀的內建快照若內容讀不懂（新的 `values` 鍵、新的規則值），不能
    /// 當已退休丟掉：維持唯讀，免得把不認得的設定吞掉。
    #[test]
    fn unrecognized_builtin_snapshot_stays_read_only() {
        for case in ["values-key", "rule-value"] {
            let mut settings = fresh_settings("linux");
            let mut raw = serde_json::to_value(settings.profile_store()).expect("序列化風格");
            for item in raw["items"].as_array_mut().expect("items 陣列") {
                item["id"] = serde_json::json!(RETIRED_BUILTIN_ID);
                item["source"] = serde_json::json!(RETIRED_BUILTIN_ID);
                if case == "values-key" {
                    item["values"]["future-key"] = serde_json::json!("on");
                } else {
                    item["rules"]["punctuation"] = serde_json::json!("future");
                }
            }
            raw["active"] = serde_json::json!(RETIRED_BUILTIN_ID);
            settings.load_profiles(raw);
            assert!(settings.read_only(), "{case} 讀不懂時要維持唯讀");
        }
    }

    /// 自訂風格的 id 不改：active 指到自訂時載入後仍有效；已退休的內建快照
    /// 丟棄，`profiles()` 仍由目錄提供預設內建風格。
    #[test]
    fn old_store_retired_builtin_is_dropped_and_custom_active_survives() {
        let mut settings = fresh_settings("linux");
        settings
            .profile_action(ProfileAction::Copy, "hachitype", "我的自訂", "linux")
            .expect("複製");
        let custom_id = settings.active_profile("linux").id;
        assert!(
            custom_id.starts_with("custom-"),
            "自訂 id 前綴：{custom_id}"
        );
        let mut raw = serde_json::to_value(settings.profile_store()).expect("序列化風格");
        for item in raw["items"].as_array_mut().expect("items 陣列") {
            if item["builtin"] == serde_json::json!(true) {
                item["id"] = serde_json::json!(RETIRED_BUILTIN_ID);
                item["source"] = serde_json::json!(RETIRED_BUILTIN_ID);
            }
        }
        settings.load_profiles(raw);
        assert!(!settings.read_only(), "舊檔仍要可讀");
        let active = settings.active_profile("linux");
        assert_eq!(active.id, custom_id, "active 要仍指到自訂風格");
        assert_eq!(active.name, "我的自訂");
        let store = settings.profile_store();
        assert!(
            !store.items.iter().any(|p| p.id == RETIRED_BUILTIN_ID),
            "已退休的內建快照要丟棄：{:?}",
            store.items
        );
        let builtin = settings
            .profiles("linux")
            .into_iter()
            .find(|profile| profile.builtin && profile.id == "hachitype")
            .expect("目錄仍要有預設內建風格");
        assert_eq!(builtin.name, "HachiType");
    }

    /// 舊快照的規則值沿用已退休的來源代號時映射到現行內建代號：
    /// `Rules::validate` 不認得舊值，不映射會把整份設定鎖成唯讀。
    #[test]
    fn old_store_retired_rule_values_map_to_current_builtin() {
        let mut settings = fresh_settings("linux");
        settings
            .profile_action(ProfileAction::Copy, "hachitype", "我的自訂", "linux")
            .expect("複製");
        let mut raw = serde_json::to_value(settings.profile_store()).expect("序列化風格");
        for item in raw["items"].as_array_mut().expect("items 陣列") {
            item["source"] = serde_json::json!(RETIRED_BUILTIN_ID);
            item["rules"]["punctuation"] = serde_json::json!(RETIRED_BUILTIN_ID);
        }
        settings.load_profiles(raw);
        assert!(!settings.read_only(), "舊規則值不得鎖成唯讀");
        assert!(!settings.profile_invalid, "舊規則值不得標成 invalid");
        let rules = settings.profile_rules("linux");
        assert_eq!(rules.punctuation, "hachitype");
        let saved = serde_json::to_string(&settings.profile_store()).expect("序列化風格");
        assert!(
            saved.contains("\"punctuation\":\"hachitype\""),
            "已退休的規則值要正規化後才寫回：{saved}"
        );
    }

    /// 舊版 store 的 rules 一定有 `candidate_enter`；欄位已移除，但讀取時要
    /// 忽略它，不能讓整個風格變成 invalid／唯讀，也不能寫回。
    #[test]
    fn old_store_with_candidate_enter_stays_readable() {
        let mut settings = fresh_settings("linux");
        let mut raw = serde_json::to_value(settings.profile_store()).expect("序列化風格");
        let items = raw["items"].as_array_mut().expect("items 陣列");
        assert!(!items.is_empty(), "預設 store 要有風格");
        for item in items {
            item["rules"]["candidate_enter"] = serde_json::json!("select");
        }
        settings.load_profiles(raw);
        assert!(
            !settings.read_only(),
            "舊 store 的 candidate_enter 只能被忽略，不能鎖成唯讀"
        );
        assert!(
            !settings.profile_invalid,
            "讀得懂舊 store 時不能標成 invalid"
        );
        assert_eq!(
            settings.profile_rules("linux").candidate_space,
            "page",
            "其他規則要保留"
        );
        let saved = serde_json::to_string(&settings.profile_store()).expect("序列化風格");
        assert!(
            !saved.contains("candidate_enter"),
            "退休欄位不能寫回：{saved}"
        );
    }
}
