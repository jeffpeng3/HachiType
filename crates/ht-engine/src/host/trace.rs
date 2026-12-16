//! 文字 trace 的測試骨架：一連串 host 事件加每一步的預期決策／畫面。
//!
//! 使用者實機回報 bug 時，先寫一個 trace 讓它在 Linux 變紅，再改引擎。檔案
//! 放在 repo 的 `testdata/host/traces/*.json`（不動外部資料根），格式：
//!
//! ```json
//! {
//!   "name": "zh-two-stage-enter",
//!   "description": "候選窗開著時的兩段式 Enter",
//!   "english": false,
//!   "config": { "idle_keys": "`abcdefghijklmnopqrstuvwxyz1234567890,./;" },
//!   "steps": [
//!     { "event": { "kind": "key", "text": "j" }, "expect": { "route": "key", "preedit": "ㄐ" } },
//!     { "event": { "kind": "key", "named": "down" }, "expect": { "navigating": true } }
//!   ]
//! }
//! ```
//!
//! `expect` 的欄位都可以省略；省略的欄位不檢查。`event` 就是
//! [`HostEvent`] 的 serde 形狀（`kind` 標籤）。
//!
//! 跑法：`cargo nextest run -p ht-engine --test host_trace`。harness 會載入
//! 整個目錄，每一步都印出實際值，失敗訊息直接指出第幾步、哪一個欄位。

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use ht_proto::HostFrame;

use super::event::HostEvent;
use super::frame::{Frame, HostAction};
use super::route::ShiftConfig;
use super::session::HostSession;

/// 一個 trace 案例。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceCase {
    /// 案例名稱（失敗訊息用）。
    pub name: String,
    /// 這個案例守的是什麼行為。
    #[serde(default)]
    pub description: String,
    /// 起始中英模式。
    #[serde(default)]
    pub english: bool,
    /// 設定覆寫；沒寫的欄位沿用核心 session 的設定。
    #[serde(default)]
    pub config: TraceConfig,
    /// 依序送出的事件。
    pub steps: Vec<TraceStep>,
}

/// trace 的設定覆寫。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TraceConfig {
    /// 沒在組字時先送引擎的鍵。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_keys: Option<String>,
    /// Shift＋空白打全形。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shift_space: bool,
    /// Ctrl＋標點。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ctrl_punct: bool,
    /// #123 的新鍵名。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub vocab_keys: bool,
    /// 日文變換鍵；沒寫時沿用核心設定（開）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub convert_keys: Option<bool>,
    /// 中英切換鍵。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shift: Option<ShiftWire>,
    /// 快捷鍵：action → chord。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keybinds: BTreeMap<String, String>,
}

/// 單按 Shift 的預設時限。
fn default_tap_ms() -> u64 {
    ShiftConfig::DEFAULT_TAP_MS
}

/// trace 裡的中英切換鍵設定。
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ShiftWire {
    /// 左 Shift。
    #[serde(default)]
    pub left: bool,
    /// 右 Shift。
    #[serde(default)]
    pub right: bool,
    /// 單按時限（毫秒）。
    #[serde(default = "default_tap_ms")]
    pub tap_ms: u64,
}

impl ShiftWire {
    fn to_config(self) -> ShiftConfig {
        ShiftConfig {
            left: self.left,
            right: self.right,
            tap_ms: self.tap_ms,
        }
    }
}

/// 一步：一個事件加它的預期。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceStep {
    /// 送出的事件。
    pub event: HostEvent,
    /// 這一步的預期；全空表示只跑不檢查。
    #[serde(default)]
    pub expect: Expect,
}

/// 一步的預期；沒寫的欄位不檢查。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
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
    /// 這次送出的文字。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed: Option<String>,
    /// 中英模式。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub english: Option<bool>,
    /// 引擎是否處理了這一鍵。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handled: Option<bool>,
}

impl TraceCase {
    /// 從 JSON 字串解析。
    pub fn parse(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|err| format!("trace 格式錯誤：{err}"))
    }

    /// 讀一個檔案。
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|err| format!("讀不到 {}：{err}", path.display()))?;
        Self::parse(&text).map_err(|err| format!("{}：{err}", path.display()))
    }

    /// 依案例設定調整 host frontend。
    pub fn apply(&self, host: &mut HostSession) {
        let mut config = host.config().clone();
        if let Some(keys) = &self.config.idle_keys {
            config.idle_keys = Some(keys.clone());
        }
        config.shift_space = self.config.shift_space;
        config.ctrl_punct = self.config.ctrl_punct;
        config.vocab_keys = self.config.vocab_keys;
        if let Some(convert) = self.config.convert_keys {
            config.convert_keys = convert;
        }
        if let Some(shift) = self.config.shift {
            config.shift = shift.to_config();
        }
        if !self.config.keybinds.is_empty() {
            config.keybinds = self.config.keybinds.clone();
        }
        host.set_config(config);
        host.set_english(self.english);
    }
}

/// 跑一個案例；失敗時回傳可讀的原因（含第幾步與實際值）。
pub fn run_case(host: &mut HostSession, case: &TraceCase) -> Result<(), String> {
    case.apply(host);
    let verbose = std::env::var_os("HT_HOST_TRACE_VERBOSE").is_some();
    for (index, step) in case.steps.iter().enumerate() {
        let frame = host.handle(step.event);
        if verbose {
            eprintln!(
                "{} #{} {:?}: route={} action={:?} preedit={:?} candidates={:?} highlighted={} navigating={} composing={} committed={:?} english={} handled={:?}",
                case.name,
                index + 1,
                step.event,
                frame.route.as_str(),
                frame.action,
                frame.preedit(),
                frame.candidates(),
                frame.highlighted(),
                frame.navigating(),
                frame.composing(),
                frame.committed(),
                frame.english,
                frame.handled(),
            );
        }
        if let Err(detail) = step.expect.check(&frame) {
            return Err(format!(
                "{} 第 {} 步（{:?}）：{detail}\n  實際：route={} action={:?} preedit={:?} candidates={:?} highlighted={} navigating={} composing={} committed={:?} english={} handled={:?}",
                case.name,
                index + 1,
                step.event,
                frame.route.as_str(),
                frame.action,
                frame.preedit(),
                frame.candidates(),
                frame.highlighted(),
                frame.navigating(),
                frame.composing(),
                frame.committed(),
                frame.english,
                frame.handled(),
            ));
        }
    }
    Ok(())
}

/// Frame 與協定 HostFrame 共用的比對視圖。
trait FrameView {
    fn route_name(&self) -> &str;
    fn action(&self) -> HostAction;
    fn preedit(&self) -> &str;
    fn candidates(&self) -> &[String];
    fn candidates_all_literal(&self) -> bool;
    fn highlighted(&self) -> usize;
    fn navigating(&self) -> bool;
    fn composing(&self) -> bool;
    fn committed(&self) -> Option<&str>;
    fn english(&self) -> bool;
    fn handled(&self) -> Option<bool>;
}

impl FrameView for Frame {
    fn route_name(&self) -> &str {
        self.route.as_str()
    }
    fn action(&self) -> HostAction {
        self.action
    }
    fn preedit(&self) -> &str {
        Frame::preedit(self)
    }
    fn candidates(&self) -> &[String] {
        Frame::candidates(self)
    }
    fn candidates_all_literal(&self) -> bool {
        Frame::candidates_all_literal(self)
    }
    fn highlighted(&self) -> usize {
        Frame::highlighted(self)
    }
    fn navigating(&self) -> bool {
        Frame::navigating(self)
    }
    fn composing(&self) -> bool {
        Frame::composing(self)
    }
    fn committed(&self) -> Option<&str> {
        Frame::committed(self)
    }
    fn english(&self) -> bool {
        self.english
    }
    fn handled(&self) -> Option<bool> {
        Frame::handled(self)
    }
}

impl FrameView for HostFrame {
    fn route_name(&self) -> &str {
        &self.route
    }
    fn action(&self) -> HostAction {
        self.action
    }
    fn preedit(&self) -> &str {
        HostFrame::preedit(self)
    }
    fn candidates(&self) -> &[String] {
        HostFrame::candidates(self)
    }
    fn candidates_all_literal(&self) -> bool {
        HostFrame::candidates_all_literal(self)
    }
    fn highlighted(&self) -> usize {
        HostFrame::highlighted(self)
    }
    fn navigating(&self) -> bool {
        HostFrame::navigating(self)
    }
    fn composing(&self) -> bool {
        HostFrame::composing(self)
    }
    fn committed(&self) -> Option<&str> {
        HostFrame::committed(self)
    }
    fn english(&self) -> bool {
        self.english
    }
    fn handled(&self) -> Option<bool> {
        HostFrame::handled(self)
    }
}

impl Expect {
    /// 比對一個 Frame；不符回傳原因。
    pub fn check(&self, frame: &Frame) -> Result<(), String> {
        self.check_view(frame)
    }

    /// 比對協定上的 HostFrame（新介面）；語意與 [`Self::check`] 相同。
    pub fn check_host(&self, frame: &HostFrame) -> Result<(), String> {
        self.check_view(frame)
    }

    fn check_view<V: FrameView>(&self, frame: &V) -> Result<(), String> {
        if let Some(route) = &self.route {
            if frame.route_name() != route {
                return Err(format!("route 預期 {route}，實際 {}", frame.route_name()));
            }
        }
        if let Some(action) = &self.action {
            let actual = match frame.action() {
                HostAction::Pass => "pass",
                HostAction::Consume => "consume",
            };
            if actual != action {
                return Err(format!("action 預期 {action}，實際 {actual}"));
            }
        }
        if let Some(preedit) = &self.preedit {
            if frame.preedit() != preedit {
                return Err(format!(
                    "preedit 預期 {preedit:?}，實際 {:?}",
                    frame.preedit()
                ));
            }
        }
        if let Some(candidates) = &self.candidates {
            if frame.candidates() != candidates.as_slice() {
                return Err(format!(
                    "candidates 預期 {candidates:?}，實際 {:?}",
                    frame.candidates()
                ));
            }
        }
        for want in &self.candidates_contain {
            if !frame.candidates().iter().any(|item| item == want) {
                return Err(format!(
                    "candidates 缺少 {want:?}，實際 {:?}",
                    frame.candidates()
                ));
            }
        }
        for want in &self.candidates_exclude {
            if frame.candidates().iter().any(|item| item == want) {
                return Err(format!(
                    "candidates 不該含 {want:?}，實際 {:?}",
                    frame.candidates()
                ));
            }
        }
        if self.candidates_all_literal && !frame.candidates_all_literal() {
            return Err(format!(
                "candidates 必須全部是字面，實際 {:?}",
                frame.candidates()
            ));
        }
        if let Some(highlighted) = self.highlighted {
            if frame.highlighted() != highlighted {
                return Err(format!(
                    "highlighted 預期 {highlighted}，實際 {}",
                    frame.highlighted()
                ));
            }
        }
        if let Some(navigating) = self.navigating {
            if frame.navigating() != navigating {
                return Err(format!(
                    "navigating 預期 {navigating}，實際 {}",
                    frame.navigating()
                ));
            }
        }
        if let Some(composing) = self.composing {
            if frame.composing() != composing {
                return Err(format!(
                    "composing 預期 {composing}，實際 {}",
                    frame.composing()
                ));
            }
        }
        if let Some(committed) = &self.committed {
            if frame.committed() != Some(committed.as_str()) {
                return Err(format!(
                    "committed 預期 {committed:?}，實際 {:?}",
                    frame.committed()
                ));
            }
        }
        if let Some(english) = self.english {
            if frame.english() != english {
                return Err(format!("english 預期 {english}，實際 {}", frame.english()));
            }
        }
        if let Some(handled) = self.handled {
            if frame.handled() != Some(handled) {
                return Err(format!(
                    "handled 預期 {handled}，實際 {:?}",
                    frame.handled()
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::HostConfig;
    use ht_core::session::{Session, SessionConfig};

    fn host() -> HostSession {
        let config = SessionConfig {
            learning: false,
            ..SessionConfig::default()
        };
        let host_config = HostConfig::from_session_config(&config);
        HostSession::new(Session::new(config), host_config)
    }

    #[test]
    fn a_case_runs_events_in_order() {
        let case = TraceCase::parse(
            r#"{
                "name": "english-passthrough",
                "english": true,
                "config": { "idle_keys": "abcdef" },
                "steps": [
                    { "event": { "kind": "key", "text": "a" },
                      "expect": { "route": "pass", "action": "pass", "preedit": "" } },
                    { "event": { "kind": "key", "named": "enter" },
                      "expect": { "route": "pass", "action": "pass" } },
                    { "event": { "kind": "toggle" },
                      "expect": { "route": "none", "action": "consume", "english": false } },
                    { "event": { "kind": "key", "text": "a" },
                      "expect": { "route": "key", "action": "consume" } }
                ]
            }"#,
        )
        .expect("解析");
        run_case(&mut host(), &case).expect("trace 要通過");
    }

    #[test]
    fn a_mismatch_names_the_step_and_the_actual_value() {
        let case = TraceCase::parse(
            r#"{
                "name": "wrong-expectation",
                "steps": [
                    { "event": { "kind": "key", "text": "a" },
                      "expect": { "preedit": "ㄅ" } }
                ]
            }"#,
        )
        .expect("解析");
        let error = run_case(&mut host(), &case).expect_err("預期不符要失敗");
        assert!(error.contains("wrong-expectation"), "{error}");
        assert!(error.contains("第 1 步"), "{error}");
        assert!(error.contains("preedit 預期"), "{error}");
    }

    #[test]
    fn every_trace_file_parses() {
        let dir = ht_testdata::repo_testdata().join("host").join("traces");
        let mut seen = 0;
        for entry in std::fs::read_dir(&dir).expect("traces 目錄") {
            let path = entry.expect("目錄項目").path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            TraceCase::load(&path).unwrap_or_else(|err| panic!("{err}"));
            seen += 1;
        }
        assert!(seen > 0, "{} 沒有任何 trace", dir.display());
    }
}
