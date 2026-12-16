//! fixture JSON：一份可讀的「按鍵序列＋預期」。
//!
//! 格式代號 [`FIXTURE_FORMAT`]、版本 [`FIXTURE_VERSION`]。檔案形狀（完整說明
//! 見 `docs/port/replay.md`）：
//!
//! ```json
//! {
//!   "format": "hachitype-replay-fixture",
//!   "format_version": 1,
//!   "name": "zh-hachi",
//!   "description": "日文 lane：hachi → ↓ → 兩段式 Enter",
//!   "source": { "kind": "manual", "note": "從 testdata/host/traces 移植" },
//!   "driver": "adapter",
//!   "settings": { "learning": false },
//!   "steps": [
//!     { "key": "h", "expect": { "route": "key", "action": "consume", "preedit": "ㄘ" } },
//!     { "key": "Down", "expect": { "navigating": true } },
//!     { "select": 1, "expect": { "selected_index": 1, "candidate_count": 5 } },
//!     { "event": { "kind": "idle" } },
//!     { "key_up": "ShiftLeft", "expect": { "english": true } }
//!   ],
//!   "expect_document": "8"
//! }
//! ```
//!
//! 不認識的欄位一律是錯誤（`deny_unknown_fields`）：v1 嚴格，欄位要加就升版本。
//! 這裡不跑引擎，也不碰網路——只是格式、解析與驗證。

use std::path::{Path, PathBuf};

use ht_proto::HostEvent;
use serde::{Deserialize, Serialize};

use crate::driver::Observation;
use crate::token::{Action, KeyToken};

/// fixture 的 `format` 值。
pub const FIXTURE_FORMAT: &str = "hachitype-replay-fixture";

/// fixture 格式版本。
pub const FIXTURE_VERSION: u32 = 1;

/// serde 預設值省略：`false`。
fn is_false(value: &bool) -> bool {
    !*value
}

/// fixture 的來源說明（可選）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    /// 種類：`manual`、`wiki`、`trace`、`recorder`、`corpus`、`repl`。
    pub kind: String,
    /// 文字來源網址（`wiki`／`corpus` 用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// 取得日期（`YYYY-MM-DD`，字串，不做時間解析）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retrieved: Option<String>,
    /// 備註。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// runner 支援的設定選項；兩種後端（子行程與 in-process）都照這一份。
///
/// 未寫的欄位用預設值。`neural = null` 是「不指定」＝引擎預設（`auto`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixtureSettings {
    /// 日文神經轉換：`true` → `--neural on`；`false` → `--neural off`；省略 →
    /// 引擎預設。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub neural: Option<bool>,
    /// 個人化學習（`ja_learning`／`SessionConfig::learning`）。預設關閉：fixture
    /// 要可重現，不讓學習改動候選順序。
    #[serde(default, skip_serializing_if = "is_false")]
    pub learning: bool,
    /// 起始英文模式。開啟時 runner 在 steps 之前先送一個 `toggle`。
    #[serde(default, skip_serializing_if = "is_false")]
    pub english: bool,
    /// 初始個人學習資料：相對 fixture 目錄的路徑，內容複製進隔離的暫存
    /// 目錄。省略＝空白的個人資料。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal_seed: Option<String>,
    /// 每個 case 開始前送 `ResetPersonal`（清空學習資料）。
    ///
    /// 省略時：沒有 `personal_seed` 就送（保證從空白開始）；給了 seed 就不送
    /// （不然剛複製進去的初始資料會被清掉）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_personal: Option<bool>,
}

impl FixtureSettings {
    /// 這個 case 開始前要不要送 `ResetPersonal`。
    pub fn reset_personal(&self) -> bool {
        self.reset_personal.unwrap_or(self.personal_seed.is_none())
    }

    /// 起始個人資料的來源目錄（`personal_seed` 相對 fixture 目錄解析）。
    pub fn seed_dir(&self, base_dir: &Path) -> Result<Option<PathBuf>, String> {
        let Some(seed) = &self.personal_seed else {
            return Ok(None);
        };
        let path = base_dir.join(seed);
        if !path.is_dir() {
            return Err(format!(
                "settings.personal_seed 指向的目錄不存在：{}",
                path.display()
            ));
        }
        Ok(Some(path))
    }
}

/// driver 模式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverMode {
    /// 預設：模擬 adapter 流程（Probe→依 action 送 Key、`commit_first` 先補送
    /// Key、KeyUp 只送需要的、交還宿主的鍵由虛擬文件處理）。
    #[default]
    Adapter,
    /// 直接送 `HostEvent::Key` 等事件，不經 adapter 流程。
    Raw,
}

/// 一步：一個動作加它的預期。
///
/// `key`／`key_up`／`probe`／`event`／`select` 五選一，其餘欄位是 `note`、
/// `expect` 與錄製時的 `observed`。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    /// 使用者按鍵 token（語法見 [`crate::token`]）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// 明確的放開事件 token。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_up: Option<String>,
    /// 明確的 Probe 事件 token（不經 adapter 流程）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<String>,
    /// 原樣送出的 [`HostEvent`]（serde 形狀，`kind` 標籤）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<HostEvent>,
    /// 選第幾個候選（0 起算；driver 帶入目前畫面 revision）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select: Option<usize>,
    /// 這一步在守什麼（給人看）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// 這一步的預期；沒寫的欄位不檢查。
    #[serde(default, skip_serializing_if = "Expect::is_empty")]
    pub expect: Expect,
    /// 錄製時實際觀察到的狀態（repl `--record`）：只印出供比對，不是斷言。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed: Option<Observation>,
}

impl Step {
    /// 一步的動作。
    pub fn action(&self) -> Result<Action, String> {
        let mut count = 0;
        for present in [
            self.key.is_some(),
            self.key_up.is_some(),
            self.probe.is_some(),
            self.event.is_some(),
            self.select.is_some(),
        ] {
            if present {
                count += 1;
            }
        }
        if count != 1 {
            return Err(format!(
                "step 必須恰好有 key／key_up／probe／event／select 其中一個（現在有 {count} 個）"
            ));
        }
        if let Some(token) = &self.key {
            return Ok(Action::Key(KeyToken::parse(token)?));
        }
        if let Some(token) = &self.key_up {
            return Ok(Action::KeyUp(KeyToken::parse(token)?));
        }
        if let Some(token) = &self.probe {
            return Ok(Action::Probe(KeyToken::parse(token)?));
        }
        if let Some(event) = &self.event {
            return Ok(Action::Event(*event));
        }
        Ok(Action::Select(self.select.expect("上面已確認 select 存在")))
    }

    /// 一步的一行文字（錯誤訊息與 repl 用）。
    pub fn label(&self) -> String {
        if let Some(token) = &self.key {
            return format!("key:{token}");
        }
        if let Some(token) = &self.key_up {
            return format!("key_up:{token}");
        }
        if let Some(token) = &self.probe {
            return format!("probe:{token}");
        }
        if let Some(event) = &self.event {
            return match serde_json::to_string(event) {
                Ok(json) => format!("event:{json}"),
                Err(_) => "event:?".to_string(),
            };
        }
        if let Some(index) = self.select {
            return format!("select:{index}");
        }
        "step:?".to_string()
    }
}

/// 一步的預期；沒寫的欄位不檢查。
///
/// 前半是 host frame 的呈現欄位（與 `ht-engine` 的 host trace 同名同義），
/// 後半是 replay 多出來的：虛擬文件、revision 的變化與候選選取紀錄。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expect {
    /// 路由種類：`pass`、`key`、`literal`、`chord`、`convert`、`ctrl_punct`、`none`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// adapter 要做的事：`pass` 或 `consume`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// 組字字串。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preedit: Option<String>,
    /// 候選清單（完整比對）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidates: Option<Vec<String>>,
    /// 候選清單至少要含這些（順序不拘）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates_contain: Vec<String>,
    /// 候選清單不得含這些。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates_exclude: Vec<String>,
    /// 候選必須全部來自字面（未完成注音不得解成漢字）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub candidates_all_literal: bool,
    /// 高亮候選索引。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlighted: Option<usize>,
    /// 候選選取模式。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub navigating: Option<bool>,
    /// 是否在組字。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composing: Option<bool>,
    /// 這次送出的文字；`""` 表示這一步沒有送出任何文字。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed: Option<String>,
    /// 中英模式。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub english: Option<bool>,
    /// 引擎是否處理了這一鍵。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handled: Option<bool>,
    /// 這一步的畫面 revision 與上一步相同（`true`）或不同（`false`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_unchanged: Option<bool>,
    /// 這一步的畫面 revision 比上一步大（`true`）或沒有（`false`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_increased: Option<bool>,
    /// 這一步之後的完整虛擬文件。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<String>,
    /// 選取到的候選索引（`select` 步驟用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_index: Option<usize>,
    /// 選取時候選清單的長度。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_count: Option<usize>,
    /// 選取時候選清單的第一項（首選）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_choice: Option<String>,
    /// 選取到的候選文字。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
}

impl Expect {
    /// 沒有任何欄位（序列化時省略整個物件）。
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// 比對一個觀察值；不符回傳原因。
    ///
    /// `revision_before` 是這一步之前的畫面 revision（`revision_unchanged`／
    /// `revision_increased` 的基準）。
    pub fn check(&self, obs: &Observation, revision_before: u32) -> Result<(), String> {
        if let Some(route) = &self.route {
            if &obs.route != route {
                return Err(format!("route 預期 {route}，實際 {}", obs.route));
            }
        }
        if let Some(action) = &self.action {
            if &obs.action != action {
                return Err(format!("action 預期 {action}，實際 {}", obs.action));
            }
        }
        if let Some(preedit) = &self.preedit {
            if &obs.preedit != preedit {
                return Err(format!("preedit 預期 {preedit:?}，實際 {:?}", obs.preedit));
            }
        }
        if let Some(candidates) = &self.candidates {
            if &obs.candidates != candidates {
                return Err(format!(
                    "candidates 預期 {candidates:?}，實際 {:?}",
                    obs.candidates
                ));
            }
        }
        for want in &self.candidates_contain {
            if !obs.candidates.iter().any(|item| item == want) {
                return Err(format!(
                    "candidates 缺少 {want:?}，實際 {:?}",
                    obs.candidates
                ));
            }
        }
        for want in &self.candidates_exclude {
            if obs.candidates.iter().any(|item| item == want) {
                return Err(format!(
                    "candidates 不該含 {want:?}，實際 {:?}",
                    obs.candidates
                ));
            }
        }
        if self.candidates_all_literal && !obs.candidates_all_literal {
            return Err(format!(
                "candidates 必須全部是字面，實際 {:?}",
                obs.candidates
            ));
        }
        if let Some(highlighted) = self.highlighted {
            if obs.highlighted != highlighted {
                return Err(format!(
                    "highlighted 預期 {highlighted}，實際 {}",
                    obs.highlighted
                ));
            }
        }
        if let Some(navigating) = self.navigating {
            if obs.navigating != navigating {
                return Err(format!(
                    "navigating 預期 {navigating}，實際 {}",
                    obs.navigating
                ));
            }
        }
        if let Some(composing) = self.composing {
            if obs.composing != composing {
                return Err(format!(
                    "composing 預期 {composing}，實際 {}",
                    obs.composing
                ));
            }
        }
        if let Some(committed) = &self.committed {
            let actual = obs.committed.as_deref().unwrap_or("");
            if actual != committed {
                return Err(format!(
                    "committed 預期 {committed:?}，實際 {:?}",
                    obs.committed
                ));
            }
        }
        if let Some(english) = self.english {
            if obs.english != english {
                return Err(format!("english 預期 {english}，實際 {}", obs.english));
            }
        }
        if let Some(handled) = self.handled {
            if obs.handled != Some(handled) {
                return Err(format!("handled 預期 {handled}，實際 {:?}", obs.handled));
            }
        }
        if let Some(unchanged) = self.revision_unchanged {
            let actual = obs.revision == revision_before;
            if actual != unchanged {
                return Err(format!(
                    "revision 預期{}，實際 {} → {}（revision_unchanged={unchanged}）",
                    if unchanged { "不變" } else { "改變" },
                    revision_before,
                    obs.revision
                ));
            }
        }
        if let Some(increased) = self.revision_increased {
            let actual = obs.revision > revision_before;
            if actual != increased {
                return Err(format!(
                    "revision 預期{}，實際 {} → {}（revision_increased={increased}）",
                    if increased { "增加" } else { "沒有增加" },
                    revision_before,
                    obs.revision
                ));
            }
        }
        if let Some(document) = &self.document {
            if &obs.document != document {
                return Err(format!(
                    "document 預期 {document:?}，實際 {:?}",
                    obs.document
                ));
            }
        }
        if let Some(index) = self.selected_index {
            match &obs.selection {
                Some(selection) if selection.index == index => {}
                Some(selection) => {
                    return Err(format!(
                        "selected_index 預期 {index}，實際 {}",
                        selection.index
                    ));
                }
                None => return Err("selected_index 預期有選取，實際這一步沒有 select".into()),
            }
        }
        if let Some(count) = self.candidate_count {
            match &obs.selection {
                Some(selection) if selection.candidate_count == count => {}
                Some(selection) => {
                    return Err(format!(
                        "candidate_count 預期 {count}，實際 {}",
                        selection.candidate_count
                    ));
                }
                None => return Err("candidate_count 預期有選取，實際這一步沒有 select".into()),
            }
        }
        if let Some(first) = &self.first_choice {
            match &obs.selection {
                Some(selection) if selection.first_choice.as_deref() == Some(first.as_str()) => {}
                Some(selection) => {
                    return Err(format!(
                        "first_choice 預期 {first:?}，實際 {:?}",
                        selection.first_choice
                    ));
                }
                None => return Err("first_choice 預期有選取，實際這一步沒有 select".into()),
            }
        }
        if let Some(selected) = &self.selected {
            match &obs.selection {
                Some(selection) if selection.selected.as_deref() == Some(selected.as_str()) => {}
                Some(selection) => {
                    return Err(format!(
                        "selected 預期 {selected:?}，實際 {:?}",
                        selection.selected
                    ));
                }
                None => return Err("selected 預期有選取，實際這一步沒有 select".into()),
            }
        }
        Ok(())
    }
}

/// 一份 fixture。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fixture {
    /// 格式代號，必須是 [`FIXTURE_FORMAT`]。
    pub format: String,
    /// 格式版本，必須是 [`FIXTURE_VERSION`]。
    pub format_version: u32,
    /// 名稱（錯誤訊息與 `run-all` 報表用）；省略時用檔名。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// 這個案例守什麼。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// 來源說明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    /// driver 模式。
    #[serde(default)]
    pub driver: DriverMode,
    /// runner 設定。
    #[serde(default)]
    pub settings: FixtureSettings,
    /// 補充說明（一行一條）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// 依序執行的步驟。
    pub steps: Vec<Step>,
    /// 跑完所有步驟後的完整虛擬文件文字。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_document: Option<String>,
}

impl Fixture {
    /// 新的空 fixture（寫檔與 repl `:save` 用）。
    pub fn new(
        name: impl Into<String>,
        steps: Vec<Step>,
        settings: FixtureSettings,
        driver: DriverMode,
    ) -> Self {
        Self {
            format: FIXTURE_FORMAT.to_string(),
            format_version: FIXTURE_VERSION,
            name: name.into(),
            description: String::new(),
            source: None,
            driver,
            settings,
            notes: Vec::new(),
            steps,
            expect_document: None,
        }
    }

    /// 從 JSON 字串解析（先驗證 `format`／`format_version`）。
    pub fn parse(text: &str) -> Result<Self, String> {
        let fixture: Self =
            serde_json::from_str(text).map_err(|err| format!("fixture 格式錯誤：{err}"))?;
        if fixture.format != FIXTURE_FORMAT {
            return Err(format!(
                "format 應為 {FIXTURE_FORMAT:?}，實際 {:?}",
                fixture.format
            ));
        }
        if fixture.format_version != FIXTURE_VERSION {
            return Err(format!(
                "format_version 應為 {FIXTURE_VERSION}，實際 {}",
                fixture.format_version
            ));
        }
        Ok(fixture)
    }

    /// 讀一個檔案。
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|err| format!("讀不到 {}：{err}", path.display()))?;
        Self::parse(&text).map_err(|err| format!("{}：{err}", path.display()))
    }

    /// 穩定的序列化格式（pretty JSON + 結尾換行）。
    pub fn to_json(&self) -> Result<String, String> {
        let mut text = serde_json::to_string_pretty(self)
            .map_err(|err| format!("fixture 序列化失敗：{err}"))?;
        text.push('\n');
        Ok(text)
    }

    /// 寫回檔案（穩定格式）。
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let text = self.to_json()?;
        std::fs::write(path, text).map_err(|err| format!("寫不到 {}：{err}", path.display()))
    }

    /// 驗證格式與每個 step（不跑引擎）。
    ///
    /// `base_dir` 是 fixture 所在目錄，用來解析 `settings.personal_seed`；
    /// 只有 `validate`／`run` 有目錄，純字串驗證可以傳 `None`。
    pub fn validate(&self, base_dir: Option<&Path>) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if self.format != FIXTURE_FORMAT {
            errors.push(format!(
                "format 應為 {FIXTURE_FORMAT:?}，實際 {:?}",
                self.format
            ));
        }
        if self.format_version != FIXTURE_VERSION {
            errors.push(format!(
                "format_version 應為 {FIXTURE_VERSION}，實際 {}",
                self.format_version
            ));
        }
        if self.steps.is_empty() {
            errors.push("steps 至少要有一項".to_string());
        }
        for (index, step) in self.steps.iter().enumerate() {
            if let Err(err) = step.action() {
                errors.push(format!("第 {} 步（{}）：{err}", index + 1, step.label()));
            }
        }
        if let Some(dir) = base_dir {
            if let Err(err) = self.settings.seed_dir(dir) {
                errors.push(err);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> &'static str {
        r#"{
            "format": "hachitype-replay-fixture",
            "format_version": 1,
            "name": "sample",
            "steps": [
                { "key": "h", "expect": { "route": "key", "preedit": "ㄘ" } },
                { "key": "Down" },
                { "select": 1 },
                { "event": { "kind": "idle" } },
                { "key_up": "ShiftLeft" }
            ]
        }"#
    }

    #[test]
    fn a_fixture_parses_and_validates() {
        let fixture = Fixture::parse(sample()).expect("解析");
        assert_eq!(fixture.name, "sample");
        assert_eq!(fixture.driver, DriverMode::Adapter);
        assert_eq!(fixture.settings, FixtureSettings::default());
        fixture.validate(None).expect("驗證");
        assert_eq!(fixture.steps.len(), 5);
        assert!(matches!(
            fixture.steps[0].action().expect("action"),
            Action::Key(_)
        ));
        assert_eq!(
            fixture.steps[2].action().expect("select"),
            Action::Select(1)
        );
        assert!(matches!(
            fixture.steps[3].action().expect("event"),
            Action::Event(HostEvent::Idle)
        ));
        assert!(matches!(
            fixture.steps[4].action().expect("key_up"),
            Action::KeyUp(_)
        ));
    }

    #[test]
    fn round_trip_is_stable() {
        let fixture = Fixture::parse(sample()).expect("解析");
        let text = fixture.to_json().expect("序列化");
        let again = Fixture::parse(&text).expect("再解析");
        assert_eq!(fixture, again);
        assert_eq!(text, again.to_json().expect("再序列化"), "穩定格式");
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn wrong_format_and_version_are_rejected() {
        let err = Fixture::parse(r#"{"format": "other", "format_version": 1, "steps": []}"#)
            .expect_err("format 錯");
        assert!(err.contains("format 應為"), "{err}");
        let err = Fixture::parse(
            r#"{"format": "hachitype-replay-fixture", "format_version": 2, "steps": []}"#,
        )
        .expect_err("版本錯");
        assert!(err.contains("format_version 應為"), "{err}");
    }

    #[test]
    fn unknown_fields_and_empty_steps_are_errors() {
        let err = Fixture::parse(
            r#"{"format": "hachitype-replay-fixture", "format_version": 1, "steps": [{"key": "h", "bogus": 1}]}"#,
        )
        .expect_err("未知欄位");
        assert!(err.contains("bogus"), "{err}");

        let fixture = Fixture::parse(
            r#"{"format": "hachitype-replay-fixture", "format_version": 1, "steps": []}"#,
        )
        .expect("解析");
        let errors = fixture.validate(None).expect_err("空 steps 要失敗");
        assert!(errors.iter().any(|e| e.contains("steps")), "{errors:?}");
    }

    #[test]
    fn steps_need_exactly_one_action() {
        let fixture = Fixture::parse(
            r#"{"format": "hachitype-replay-fixture", "format_version": 1,
                "steps": [{"key": "h", "event": {"kind": "idle"}}]}"#,
        )
        .expect("解析");
        let err = fixture.steps[0].action().expect_err("兩個動作");
        assert!(err.contains("恰好"), "{err}");
        let fixture = Fixture::parse(
            r#"{"format": "hachitype-replay-fixture", "format_version": 1, "steps": [{}]}"#,
        )
        .expect("解析");
        let err = fixture.steps[0].action().expect_err("沒有動作");
        assert!(err.contains("恰好"), "{err}");
    }

    #[test]
    fn expect_checks_the_observation() {
        let mut obs = Observation {
            route: "key".into(),
            action: "consume".into(),
            preedit: "ㄘ".into(),
            candidates: vec!["ㄘ".into()],
            highlighted: 0,
            navigating: false,
            composing: true,
            committed: None,
            english: false,
            handled: Some(true),
            revision: 3,
            document: String::new(),
            candidates_all_literal: true,
            selection: None,
        };
        let expect = Expect {
            route: Some("key".into()),
            preedit: Some("ㄘ".into()),
            candidates_contain: vec!["ㄘ".into()],
            committed: Some(String::new()),
            handled: Some(true),
            revision_increased: Some(true),
            ..Expect::default()
        };
        expect.check(&obs, 2).expect("相符");

        let wrong = Expect {
            preedit: Some("ㄨ".into()),
            ..Expect::default()
        };
        let err = wrong.check(&obs, 2).expect_err("不符");
        assert!(err.contains("preedit 預期"), "{err}");

        let unchanged = Expect {
            revision_unchanged: Some(true),
            ..Expect::default()
        };
        assert!(unchanged.check(&obs, 2).is_err());
        unchanged.check(&obs, 3).expect("同一個 revision");

        obs.committed = Some("我".into());
        let empty_commit = Expect {
            committed: Some(String::new()),
            ..Expect::default()
        };
        assert!(empty_commit.check(&obs, 3).is_err(), "有 commit 就不能說空");
    }

    #[test]
    fn selection_expectations_need_a_select_step() {
        let obs = Observation::default();
        let expect = Expect {
            selected_index: Some(1),
            ..Expect::default()
        };
        let err = expect.check(&obs, 0).expect_err("沒有 select");
        assert!(err.contains("沒有 select"), "{err}");

        let obs = Observation {
            selection: Some(crate::driver::Selection {
                index: 1,
                candidate_count: 5,
                first_choice: Some("我".into()),
                selected: Some("ji3".into()),
            }),
            ..Observation::default()
        };
        let expect = Expect {
            selected_index: Some(1),
            candidate_count: Some(5),
            first_choice: Some("我".into()),
            selected: Some("ji3".into()),
            ..Expect::default()
        };
        expect.check(&obs, 0).expect("相符");
        let wrong = Expect {
            first_choice: Some("只".into()),
            ..Expect::default()
        };
        let err = wrong.check(&obs, 0).expect_err("不符");
        assert!(err.contains("first_choice 預期"), "{err}");
    }
}
