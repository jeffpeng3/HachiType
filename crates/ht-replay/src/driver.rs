//! 把 fixture 的動作送進引擎，維持虛擬文件與候選窗狀態。
//!
//! 預設的 adapter driver 模擬 TSF 的三個回呼，決策全部來自引擎的
//! [`HostFrame`]（這裡不重做任何路由）：
//!
//! 1. `OnTestKeyDown` → `HostEvent::Probe`。引擎回 `consume` 就吃掉；回
//!    `pass` 且 `commit_first` 時先送同一個 `Key` 把組字送出（引擎的 Key
//!    事件自己會 commit 再 pass），再把這一鍵交還宿主。
//! 2. `OnKeyDown` → `HostEvent::Key`。`consume` 吃掉；`pass` 交還宿主（宿主
//!    自己把字打進虛擬文件：字面、Enter 換行、Backspace 刪一字）。
//! 3. `OnKeyUp`：只有 Shift 的放開需要送引擎（單按切換中英）；其他鍵沿用
//!    `OnKeyDown` 的結果配對，不送。
//!
//! raw driver 直接把動作變成 `HostEvent` 送出（`key` → `Key`、`key_up` →
//! `KeyUp`、`probe` → `Probe`），沒有 Probe 模擬、沒有 commit_first、宿主
//! 型的鍵也不寫虛擬文件——這是給「引擎到底回什麼 frame」用的逃生口。
//!
//! 假時鐘：adapter driver 每個送出的按鍵事件 `time_ms` 加 20ms（單按 Shift
//! 的時限判斷用），不看 wall clock。raw 事件保留 fixture 寫的 `time_ms`。

use ht_proto::{HostAction, HostEvent, HostFrame, HostKey, NamedKey, Request};

use crate::token::{Action, KeyToken};
use crate::transport::EngineSession;

/// 一次候選選取的紀錄（候選不是首選時，corpus 會用它）。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Selection {
    /// 選了第幾個候選。
    #[serde(default)]
    pub index: usize,
    /// 選取時候選清單長度。
    #[serde(default)]
    pub candidate_count: usize,
    /// 選取時候選清單第一項（首選）；清單是空的就省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_choice: Option<String>,
    /// 選取到的候選文字（索引越界或清單空時省略）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
}

/// 一步之後觀察到的狀態：斷言與報表都看這一份。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Observation {
    /// 路由種類。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub route: String,
    /// `pass` 或 `consume`。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub action: String,
    /// 組字字串。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preedit: String,
    /// 候選清單。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
    /// 候選是否全部來自字面。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub candidates_all_literal: bool,
    /// 高亮候選索引。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub highlighted: usize,
    /// 是否在候選選取模式。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub navigating: bool,
    /// 是否在組字。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub composing: bool,
    /// 這一步送出的文字。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed: Option<String>,
    /// 中英模式。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub english: bool,
    /// 引擎是否處理了這一鍵。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handled: Option<bool>,
    /// 畫面 revision。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub revision: u32,
    /// 虛擬文件全文。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub document: String,
    /// 候選選取紀錄（只有 `select` 步驟有）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<Selection>,
}

/// serde 預設值省略：0。
fn is_zero(value: &usize) -> bool {
    *value == 0
}

/// serde 預設值省略：0。
fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

impl Observation {
    /// 從一則 host frame 建觀察值（不含虛擬文件與選取紀錄）。
    pub fn from_frame(frame: &HostFrame) -> Self {
        Observation {
            route: frame.route.clone(),
            action: action_name(frame.action).to_string(),
            preedit: frame.preedit().to_string(),
            candidates: frame.candidates().to_vec(),
            candidates_all_literal: frame.candidates_all_literal(),
            highlighted: frame.highlighted(),
            navigating: frame.navigating(),
            composing: frame.composing(),
            committed: frame.committed().map(str::to_string),
            english: frame.english,
            handled: frame.handled(),
            revision: frame.revision,
            document: String::new(),
            selection: None,
        }
    }

    /// 一行可讀的摘要（報表與 repl 用）。
    pub fn summary(&self) -> String {
        let committed = match &self.committed {
            Some(text) => format!("{text:?}"),
            None => "-".to_string(),
        };
        let mut line = format!(
            "route={} action={} preedit={:?} candidates={} highlighted={} navigating={} composing={} committed={} english={} handled={} revision={} document={:?}",
            self.route,
            self.action,
            self.preedit,
            format_candidates(&self.candidates),
            self.highlighted,
            self.navigating,
            self.composing,
            committed,
            self.english,
            match self.handled {
                Some(value) => format!("{value}"),
                None => "-".to_string(),
            },
            self.revision,
            self.document,
        );
        if let Some(selection) = &self.selection {
            line.push_str(&format!(
                " select(index={} count={} first={:?} selected={:?})",
                selection.index,
                selection.candidate_count,
                selection.first_choice,
                selection.selected
            ));
        }
        line
    }
}

/// 候選清單的一行摘要：超過 [`SUMMARY_CANDIDATES`] 項就只印前幾項（斷言
/// 失敗訊息仍印完整清單）。
fn format_candidates(candidates: &[String]) -> String {
    const SUMMARY_CANDIDATES: usize = 8;
    if candidates.len() <= SUMMARY_CANDIDATES {
        return format!("{candidates:?}");
    }
    let head = candidates[..SUMMARY_CANDIDATES].join(", ");
    format!("[{head}, …共 {} 項]", candidates.len())
}

/// 一步的結果。
#[derive(Debug, Clone, PartialEq)]
pub struct StepRun {
    /// 這一步之後的觀察值。
    pub observation: Observation,
    /// 這一步送出的請求（JSON 字串，失敗訊息用）。
    pub sent: Vec<String>,
    /// 這一步之前的畫面 revision（`revision_unchanged`／`revision_increased` 的基準）。
    pub revision_before: u32,
}

/// 一步執行器。持有引擎 session 與虛擬狀態。
pub struct Driver {
    session: EngineSession,
    mode: crate::fixture::DriverMode,
    doc: String,
    revision: u32,
    english: bool,
    /// 上一個 `Key` 是否被吃掉（`OnKeyUp` 配對；不送引擎）。
    eaten: bool,
    /// 假時鐘（毫秒）。
    now_ms: u64,
    last_frame: Option<HostFrame>,
    last_selection: Option<Selection>,
    sent: Vec<String>,
}

impl Driver {
    /// 用已握手的 session 建 driver。
    pub fn new(session: EngineSession, mode: crate::fixture::DriverMode) -> Self {
        Self {
            session,
            mode,
            doc: String::new(),
            revision: 0,
            english: false,
            eaten: false,
            now_ms: 0,
            last_frame: None,
            last_selection: None,
            sent: Vec::new(),
        }
    }

    /// driver 模式。
    pub fn mode(&self) -> crate::fixture::DriverMode {
        self.mode
    }

    /// 目前虛擬文件。
    pub fn document(&self) -> &str {
        &self.doc
    }

    /// 目前畫面 revision。
    pub fn revision(&self) -> u32 {
        self.revision
    }

    /// 送一個 `Toggle`（fixture `settings.english` 的起始模式）。
    pub fn toggle(&mut self) -> Result<(), String> {
        let event = HostEvent::Toggle;
        self.send(event)?;
        Ok(())
    }

    /// 執行一步。
    pub fn apply(&mut self, action: &Action) -> Result<StepRun, String> {
        self.sent.clear();
        self.last_selection = None;
        let revision_before = self.revision;
        match self.mode {
            crate::fixture::DriverMode::Adapter => self.adapter_step(action)?,
            crate::fixture::DriverMode::Raw => self.raw_step(action)?,
        }
        Ok(StepRun {
            observation: self.observation(),
            sent: std::mem::take(&mut self.sent),
            revision_before,
        })
    }

    /// 目前觀察值（不送事件）。
    pub fn observation(&self) -> Observation {
        let mut observation = match &self.last_frame {
            Some(frame) => Observation::from_frame(frame),
            None => Observation::default(),
        };
        observation.english = self.english;
        observation.revision = self.revision;
        observation.document = self.doc.clone();
        observation.selection = self.last_selection.clone();
        observation
    }

    fn tick(&mut self) -> u64 {
        self.now_ms += 20;
        self.now_ms
    }

    /// 送一個 host 事件，記錄請求並更新畫面。
    fn send(&mut self, event: HostEvent) -> Result<HostFrame, String> {
        let request = Request::Host { event };
        let text = serde_json::to_string(&request)
            .unwrap_or_else(|_| format!("Request::Host {{ event: {event:?} }}"));
        self.sent.push(text);
        let frame = self.session.host(event)?;
        self.present(&frame);
        Ok(frame)
    }

    /// 把一則 frame 套進虛擬文件與畫面狀態。
    fn present(&mut self, frame: &HostFrame) {
        if let Some(text) = frame.committed() {
            self.doc.push_str(text);
        }
        self.revision = frame.revision;
        self.english = frame.english;
        self.last_frame = Some(frame.clone());
    }

    /// 按鍵交還宿主時，宿主自己把鍵打進文件。
    fn host_types(&mut self, key: &HostKey) {
        if let Some(text) = key.literal() {
            self.doc.push_str(&text);
            return;
        }
        match key.named {
            Some(NamedKey::Enter) => self.doc.push('\n'),
            Some(NamedKey::Backspace) => {
                self.doc.pop();
            }
            _ => {}
        }
    }

    fn raw_step(&mut self, action: &Action) -> Result<(), String> {
        match action {
            Action::Key(token) => {
                let key = token.to_host_key().at(self.tick());
                self.send(HostEvent::Key(key))?;
            }
            Action::KeyUp(token) => {
                let key = token.to_host_key().at(self.tick());
                self.send(HostEvent::KeyUp(key))?;
            }
            Action::Probe(token) => {
                let key = token.to_host_key().at(self.tick());
                self.send(HostEvent::Probe(key))?;
            }
            Action::Event(event) => {
                self.send(*event)?;
            }
            Action::Select(index) => self.select(*index)?,
        }
        Ok(())
    }

    fn adapter_step(&mut self, action: &Action) -> Result<(), String> {
        match action {
            Action::Key(token) => {
                self.press(*token)?;
            }
            Action::KeyUp(token) => {
                let key = token.to_host_key().at(self.tick());
                self.send(HostEvent::KeyUp(key))?;
            }
            Action::Probe(token) => {
                let key = token.to_host_key().at(self.tick());
                self.send(HostEvent::Probe(key))?;
            }
            Action::Event(event) => {
                self.send(*event)?;
            }
            Action::Select(index) => {
                self.select(*index)?;
            }
        }
        Ok(())
    }

    /// 一次完整按鍵：`OnTestKeyDown` → `OnKeyDown` → `OnKeyUp`。
    fn press(&mut self, token: KeyToken) -> Result<(), String> {
        let key = token.to_host_key().at(self.tick());
        // 純修飾鍵（Ctrl／Alt／Win／Caps Lock）不送 IPC：引擎沒有可做的決定。
        if key.is_modifier() && key.shift_side().is_none() {
            self.eaten = false;
            return Ok(());
        }
        // OnTestKeyDown：只問引擎吃不吃。
        let probe = self.send(HostEvent::Probe(key))?;
        let wants = probe.action == HostAction::Consume;
        let commit_first = probe.commit_first;
        if !wants && commit_first {
            // 交還宿主之前先送出組字：引擎的 Key 事件自己會 commit 再 pass。
            self.send(HostEvent::Key(key))?;
            self.eaten = false;
            return self.key_up(key);
        }
        if !wants && key.shift_side().is_none() {
            // Probe 說不吃：按鍵直接交還宿主，不再送引擎。
            self.host_types(&key);
            self.eaten = false;
            return Ok(());
        }
        // OnKeyDown。
        let frame = self.send(HostEvent::Key(key))?;
        let consumed = frame.action == HostAction::Consume;
        if !consumed {
            self.host_types(&key);
        }
        self.eaten = consumed;
        self.key_up(key)
    }

    /// `OnKeyUp`：只有 Shift 的放開送引擎（單按切換中英）。
    fn key_up(&mut self, down: HostKey) -> Result<(), String> {
        if down.shift_side().is_some() {
            let up = HostKey {
                time_ms: self.tick(),
                ..down
            };
            self.send(HostEvent::KeyUp(up))?;
        } else {
            self.eaten = false;
        }
        Ok(())
    }

    /// 候選選取：帶回畫面上看到的 revision 與候選索引（id）。
    fn select(&mut self, index: usize) -> Result<(), String> {
        let window = self
            .last_frame
            .as_ref()
            .map(|frame| frame.candidates().to_vec())
            .unwrap_or_default();
        let selection = Selection {
            index,
            candidate_count: window.len(),
            first_choice: window.first().cloned(),
            selected: window.get(index).cloned(),
        };
        let revision = self.revision;
        let event = HostEvent::Select {
            revision,
            id: index as i64,
        };
        self.last_selection = Some(selection);
        self.send(event)?;
        Ok(())
    }
}

/// 動作名稱（序列化／報表用）。
pub fn action_name(action: HostAction) -> &'static str {
    match action {
        HostAction::Pass => "pass",
        HostAction::Consume => "consume",
    }
}
