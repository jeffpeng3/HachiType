//! debug 錄製器的 replay trace：`HostEvent` 序列＋每一則的預期／錄製 frame。
//!
//! 格式代號 [`TRACE_FORMAT`]、版本 [`TRACE_VERSION`]。兩種檔案形狀都收：
//!
//! - **JSON**（單一物件）：
//!
//! ```json
//! {
//!   "format": "hachitype-replay-trace",
//!   "format_version": 1,
//!   "name": "zh-ji3",
//!   "settings": { "learning": false },
//!   "events": [
//!     { "event": { "kind": "key", "text": "j" }, "frame": { "route": "key", "action": "consume", "state": { "op": "state", ... } } }
//!   ]
//! }
//! ```
//!
//! - **JSONL**（一行一則，debug recorder 直接 append；第一行是 header）：
//!
//! ```text
//! {"kind":"header","format":"hachitype-replay-trace","format_version":1,"name":"zh-ji3","settings":{}}
//! {"kind":"event","event":{"kind":"key","text":"j"},"frame":{"route":"key","action":"consume","state":{...}}}
//! ```
//!
//! `frame` 是錄製當時引擎回的完整 [`HostFrame`]；重播時逐欄比對
//! route／action／preedit／candidates／highlighted／navigating／composing／
//! committed／english／handled／revision。也可以用 `expect`（[`Expect`]）只斷言
//! 部分欄位。兩者都省略就只跑不比。`time_ms` 是錄製當時的宿主時間戳，只做
//! 紀錄，不影響重播（重播用 raw driver，`HostEvent` 原樣送出）。
//!
//! # 系統側旁註（optional extension，向後相容）
//!
//! TSF recorder 除了 `HostEvent`／`HostFrame` 還會觀察系統側的東西（vk／scan／
//! 修飾鍵、焦點欄位類別、候選點選、hotkey、IMM32／CUAS 等）。這些放進兩個
//! **可選**欄位，重播器不解讀：
//!
//! - [`TraceEvent::system`]：附在那一則事件上的系統側上下文。
//! - [`SystemRecord`]：沒有對應 `HostEvent` 的旁註，JSONL 是 `kind: "system"` 一行。
//!
//! 兩個欄位都省略時檔案與舊 v1 trace 逐位元組相同；舊 trace 沒有它們照樣解析。
//! JSONL 的旁註順序是：header → events（各自帶 `system`）→ standalone system 行，
//! 所以 standalone 旁註與事件的相對順序在 JSONL 重新輸出後不保證保留。

use std::path::Path;

use ht_proto::{HostEvent, HostFrame};
use serde::{Deserialize, Serialize};

use crate::driver::Observation;
use crate::fixture::{Expect, FixtureSettings};
use crate::runner::{CaseReport, StepReport};
use crate::token::Action;
use crate::transport::{Backend, EngineSession};

/// trace 的 `format` 值。
pub const TRACE_FORMAT: &str = "hachitype-replay-trace";

/// trace 格式版本。
pub const TRACE_VERSION: u32 = 1;

/// 一則錄到的 host 事件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceEvent {
    /// 送給引擎的事件（[`HostEvent`] 的 serde 形狀）。
    pub event: HostEvent,
    /// 錄製當時引擎回的完整 frame；重播時逐欄比對。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<HostFrame>,
    /// 部分欄位的預期（沒有錄到 frame、或只想守幾個欄位時用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<Expect>,
    /// 錄製當時的宿主時間戳（毫秒）；重播不看它。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<u64>,
    /// 備註。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// 系統側旁註（TSF recorder 的額外觀察）；重播不看。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<serde_json::Value>,
}

/// 沒有對應 `HostEvent` 的系統側旁註（TSF recorder 用）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemRecord {
    /// 系統側觀察（形狀由錄製端定義；重播不看）。
    pub system: serde_json::Value,
    /// 錄製當時的宿主時間戳（毫秒）；只做紀錄。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<u64>,
    /// 備註。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 一份 trace（JSON 或 JSONL 讀進來都變成這個）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trace {
    /// 格式代號。
    pub format: String,
    /// 格式版本。
    pub format_version: u32,
    /// 名稱。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// 這個 trace 守什麼。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// 錄製端（例如 `ht-tsf debug recorder v1`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_by: Option<String>,
    /// 這段錄製當時的設定。
    #[serde(default)]
    pub settings: FixtureSettings,
    /// 補充說明。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// 依序錄到的事件。
    pub events: Vec<TraceEvent>,
    /// 沒有對應事件的系統側旁註；重播不看。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub system: Vec<SystemRecord>,
}

/// JSONL 的一行。
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Line {
    Header {
        format: String,
        format_version: u32,
        #[serde(default)]
        name: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        recorded_by: Option<String>,
        #[serde(default)]
        settings: FixtureSettings,
        #[serde(default)]
        notes: Vec<String>,
    },
    Event {
        event: HostEvent,
        // Box 只是為了縮小 enum（`HostFrame` 很大）；JSON 形狀不變。
        #[serde(default)]
        frame: Option<Box<HostFrame>>,
        #[serde(default)]
        expect: Option<Box<Expect>>,
        #[serde(default)]
        time_ms: Option<u64>,
        #[serde(default)]
        note: Option<String>,
        #[serde(default)]
        system: Option<Box<serde_json::Value>>,
    },
    System {
        system: serde_json::Value,
        #[serde(default)]
        time_ms: Option<u64>,
        #[serde(default)]
        note: Option<String>,
    },
}

impl Trace {
    /// 解析 JSON 或 JSONL 文字。
    ///
    /// 先試整份 JSON 物件；失敗就逐行當 JSONL 讀（第一行必須是 `header`）。
    pub fn parse(text: &str) -> Result<Self, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err("trace 是空的".to_string());
        }
        // 先看是不是「整份一個 JSON 物件」：是就照 JSON 形式解析，錯誤直接
        // 回報（不要掉進 JSONL 路徑說缺 `kind`）。JSONL 的第一行一定有
        // `kind`，所以有 `kind` 的單行物件不算。
        let single_object = serde_json::from_str::<serde_json::Value>(trimmed)
            .ok()
            .and_then(|value| {
                value.as_object().map(|object| {
                    !object.contains_key("kind")
                        && (object.contains_key("events") || object.contains_key("format"))
                })
            })
            .unwrap_or(false);
        if single_object {
            let trace: Trace =
                serde_json::from_str(trimmed).map_err(|err| format!("trace 格式錯誤：{err}"))?;
            trace
                .check_header()
                .map_err(|err| format!("trace 格式錯誤：{err}"))?;
            return Ok(trace);
        }
        let mut header: Option<Trace> = None;
        let mut events = Vec::new();
        let mut system: Vec<SystemRecord> = Vec::new();
        for (index, line) in trimmed.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let parsed: Line = serde_json::from_str(line)
                .map_err(|err| format!("trace 格式錯誤（第 {} 行）：{err}", index + 1))?;
            match parsed {
                Line::Header {
                    format,
                    format_version,
                    name,
                    description,
                    recorded_by,
                    settings,
                    notes,
                } => {
                    if header.is_some() {
                        return Err(format!(
                            "trace JSONL 有第二個 header（第 {} 行）",
                            index + 1
                        ));
                    }
                    header = Some(Trace {
                        format,
                        format_version,
                        name,
                        description,
                        recorded_by,
                        settings,
                        notes,
                        events: Vec::new(),
                        system: Vec::new(),
                    });
                }
                Line::Event {
                    event,
                    frame,
                    expect,
                    time_ms,
                    note,
                    system,
                } => events.push(TraceEvent {
                    event,
                    frame: frame.map(|frame| *frame),
                    expect: expect.map(|expect| *expect),
                    time_ms,
                    note,
                    system: system.map(|system| *system),
                }),
                Line::System {
                    system: record,
                    time_ms,
                    note,
                } => system.push(SystemRecord {
                    system: record,
                    time_ms,
                    note,
                }),
            }
        }
        let Some(mut trace) = header else {
            return Err("trace JSONL 缺少第一行 header".to_string());
        };
        trace.events = events;
        trace.system = system;
        trace.check_header()?;
        Ok(trace)
    }

    fn check_header(&self) -> Result<(), String> {
        if self.format != TRACE_FORMAT {
            return Err(format!(
                "format 應為 {TRACE_FORMAT:?}，實際 {:?}",
                self.format
            ));
        }
        if self.format_version != TRACE_VERSION {
            return Err(format!(
                "format_version 應為 {TRACE_VERSION}，實際 {}",
                self.format_version
            ));
        }
        if self.events.is_empty() {
            return Err("trace 的 events 至少要有一項".to_string());
        }
        Ok(())
    }

    /// 讀一個檔案（`.json` 或 `.jsonl` 都走 [`Trace::parse`]）。
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|err| format!("讀不到 {}：{err}", path.display()))?;
        Self::parse(&text).map_err(|err| format!("{}：{err}", path.display()))
    }

    /// 穩定的 JSON 輸出（pretty JSON + 換行）。
    pub fn to_json(&self) -> Result<String, String> {
        let mut text =
            serde_json::to_string_pretty(self).map_err(|err| format!("trace 序列化失敗：{err}"))?;
        text.push('\n');
        Ok(text)
    }

    /// 轉成 JSONL 文字（header 一行 + 每則事件一行）。
    pub fn to_jsonl(&self) -> Result<String, String> {
        let header = serde_json::json!({
            "kind": "header",
            "format": self.format,
            "format_version": self.format_version,
            "name": self.name,
            "description": self.description,
            "recorded_by": self.recorded_by,
            "settings": self.settings,
            "notes": self.notes,
        });
        let mut out = serde_json::to_string(&header)
            .map_err(|err| format!("trace JSONL 序列化失敗：{err}"))?;
        out.push('\n');
        for event in &self.events {
            let line = serde_json::json!({
                "kind": "event",
                "event": event.event,
                "frame": event.frame,
                "expect": event.expect,
                "time_ms": event.time_ms,
                "note": event.note,
                "system": event.system,
            });
            out.push_str(
                &serde_json::to_string(&line)
                    .map_err(|err| format!("trace JSONL 序列化失敗：{err}"))?,
            );
            out.push('\n');
        }
        for record in &self.system {
            let line = serde_json::json!({
                "kind": "system",
                "system": record.system,
                "time_ms": record.time_ms,
                "note": record.note,
            });
            out.push_str(
                &serde_json::to_string(&line)
                    .map_err(|err| format!("trace JSONL 序列化失敗：{err}"))?,
            );
            out.push('\n');
        }
        Ok(out)
    }
}

/// 重播一份 trace；報表沿用 [`CaseReport`]（步驟標籤是事件的 JSON）。
pub fn run_trace(backend: &mut dyn Backend, trace: &Trace, base_dir: &Path) -> CaseReport {
    let mut report = CaseReport {
        name: if trace.name.is_empty() {
            "trace".to_string()
        } else {
            trace.name.clone()
        },
        path: None,
        driver: crate::fixture::DriverMode::Raw,
        steps: Vec::new(),
        failures: Vec::new(),
        document: String::new(),
    };
    if let Err(err) = trace.check_header() {
        report.failures.push(err);
        return report;
    }
    let seed = match trace.settings.seed_dir(base_dir) {
        Ok(seed) => seed,
        Err(err) => {
            report.failures.push(err);
            return report;
        }
    };
    let transport = match backend.open(&trace.settings, seed.as_deref(), &report.name) {
        Ok(transport) => transport,
        Err(err) => {
            report.failures.push(err);
            return report;
        }
    };
    let session = match EngineSession::connect(transport, trace.settings.reset_personal()) {
        Ok(session) => session,
        Err(err) => {
            report.failures.push(err);
            return report;
        }
    };
    let mut driver = crate::driver::Driver::new(session, crate::fixture::DriverMode::Raw);
    if trace.settings.english {
        if let Err(err) = driver.toggle() {
            report
                .failures
                .push(format!("起始英文模式（toggle）失敗：{err}"));
            return report;
        }
    }
    for (index, item) in trace.events.iter().enumerate() {
        let index = index + 1;
        let label = match serde_json::to_string(&item.event) {
            Ok(json) => format!("event:{json}"),
            Err(_) => "event:?".to_string(),
        };
        let run = match driver.apply(&Action::Event(item.event)) {
            Ok(run) => run,
            Err(err) => {
                report.steps.push(StepReport {
                    index,
                    label,
                    observation: driver.observation(),
                    sent: Vec::new(),
                    failures: vec![format!("引擎請求失敗：{err}")],
                    notes: Vec::new(),
                });
                break;
            }
        };
        let mut failures = Vec::new();
        if let Some(frame) = &item.frame {
            for diff in frame_diff(frame, &run.observation) {
                failures.push(format!("frame 不同：{diff}"));
            }
        }
        if let Some(expect) = &item.expect {
            if let Err(detail) = expect.check(&run.observation, run.revision_before) {
                failures.push(detail);
            }
        }
        let failed = !failures.is_empty();
        report.steps.push(StepReport {
            index,
            label,
            observation: run.observation,
            sent: run.sent,
            failures,
            notes: Vec::new(),
        });
        if failed {
            break;
        }
    }
    report.document = driver.document().to_string();
    report
}

/// 錄製的 frame 與現在觀察值不同的欄位（一行一條）。
///
/// 只比 frame 本身的欄位：虛擬文件與選取紀錄不在錄製的 frame 裡。
pub fn frame_diff(recorded: &HostFrame, actual: &Observation) -> Vec<String> {
    let expected = Observation::from_frame(recorded);
    let mut diffs = Vec::new();
    let mut push = |name: &str, left: String, right: String| {
        if left != right {
            diffs.push(format!("{name} 錄製 {left}，實際 {right}"));
        }
    };
    push(
        "route",
        format!("{:?}", expected.route),
        format!("{:?}", actual.route),
    );
    push(
        "action",
        format!("{:?}", expected.action),
        format!("{:?}", actual.action),
    );
    push(
        "preedit",
        format!("{:?}", expected.preedit),
        format!("{:?}", actual.preedit),
    );
    push(
        "candidates",
        format!("{:?}", expected.candidates),
        format!("{:?}", actual.candidates),
    );
    push(
        "candidates_all_literal",
        expected.candidates_all_literal.to_string(),
        actual.candidates_all_literal.to_string(),
    );
    push(
        "highlighted",
        expected.highlighted.to_string(),
        actual.highlighted.to_string(),
    );
    push(
        "navigating",
        expected.navigating.to_string(),
        actual.navigating.to_string(),
    );
    push(
        "composing",
        expected.composing.to_string(),
        actual.composing.to_string(),
    );
    push(
        "committed",
        format!("{:?}", expected.committed),
        format!("{:?}", actual.committed),
    );
    push(
        "english",
        expected.english.to_string(),
        actual.english.to_string(),
    );
    push(
        "handled",
        format!("{:?}", expected.handled),
        format!("{:?}", actual.handled),
    );
    push(
        "revision",
        expected.revision.to_string(),
        actual.revision.to_string(),
    );
    diffs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_json() -> &'static str {
        r#"{
            "format": "hachitype-replay-trace",
            "format_version": 1,
            "name": "sample",
            "events": [
                { "event": { "kind": "key", "text": "j" }, "time_ms": 5 },
                { "event": { "kind": "toggle" }, "expect": { "english": false } }
            ]
        }"#
    }

    #[test]
    fn json_traces_parse() {
        let trace = Trace::parse(sample_json()).expect("解析");
        assert_eq!(trace.name, "sample");
        assert_eq!(trace.events.len(), 2);
        assert_eq!(
            trace.events[0].event,
            HostEvent::Key(ht_proto::HostKey::char('j'))
        );
        assert_eq!(trace.events[0].time_ms, Some(5));
        assert!(trace.events[1].frame.is_none());
    }

    #[test]
    fn jsonl_round_trips_through_jsonl_text() {
        let trace = Trace::parse(sample_json()).expect("解析");
        let text = trace.to_jsonl().expect("序列化");
        assert!(text.starts_with("{\"description\"") || text.starts_with('{'));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "header + 2 事件");
        let again = Trace::parse(&text).expect("再解析");
        assert_eq!(again.name, trace.name);
        assert_eq!(again.events.len(), 2);
        assert_eq!(again.events[0].event, trace.events[0].event);
        assert_eq!(again.events[1].expect, trace.events[1].expect);
    }

    #[test]
    fn missing_header_and_wrong_version_are_errors() {
        let err = Trace::parse(r#"{"format": "hachitype-replay-trace", "format_version": 2, "events": [{"event": {"kind": "idle"}}]}"#)
            .expect_err("版本錯");
        assert!(err.contains("format_version 應為"), "{err}");
        let err = Trace::parse(
            r#"{"format": "hachitype-replay-trace", "format_version": 1, "events": []}"#,
        )
        .expect_err("沒有事件");
        assert!(err.contains("events"), "{err}");
        let err =
            Trace::parse(r#"{"kind":"event","event":{"kind":"idle"}}"#).expect_err("沒 header");
        assert!(err.contains("header"), "{err}");
    }

    #[test]
    fn extra_fields_on_the_wire_still_parse_but_unknown_top_level_is_rejected() {
        let trace = Trace::parse(
            r#"{"format": "hachitype-replay-trace", "format_version": 1, "bogus": 1, "events": [{"event": {"kind": "idle"}}]}"#,
        )
        .expect_err("未知欄位");
        assert!(trace.contains("bogus"), "{trace}");
    }

    #[test]
    fn system_notes_parse_without_breaking_v1_traces() {
        // JSONL：事件上的 system 上下文 + 沒有事件的 standalone system 行。
        let text = concat!(
            r#"{"kind":"header","format":"hachitype-replay-trace","format_version":1,"name":"tsf"}"#,
            "\n",
            r#"{"kind":"event","event":{"kind":"key","text":"j"},"time_ms":4,"system":{"kind":"raw_key","vk":74,"scan":36}}"#,
            "\n",
            r#"{"kind":"system","system":{"kind":"blocked_key","note":"blocked key withheld"},"time_ms":9}"#,
            "\n",
            r#"{"kind":"event","event":{"kind":"toggle"},"frame":{"route":"none","action":"consume","state":{"op":"state","preedit":"","cursor":0,"candidates":[]},"revision":2}}"#,
            "\n",
        );
        let trace = Trace::parse(text).expect("解析");
        assert_eq!(trace.events.len(), 2);
        assert_eq!(
            trace.events[0].system.as_ref().and_then(|v| v.get("vk")),
            Some(&serde_json::json!(74))
        );
        assert!(trace.events[1].system.is_none());
        assert_eq!(trace.system.len(), 1);
        assert_eq!(trace.system[0].time_ms, Some(9));

        // 重新輸出 JSONL 仍讀得回來，事件與系統旁註都在。
        let again = Trace::parse(&trace.to_jsonl().expect("序列化")).expect("再解析");
        assert_eq!(again.events.len(), 2);
        assert_eq!(again.events[0].system, trace.events[0].system);
        assert_eq!(again.system, trace.system);

        // JSON 形式同樣帶得動（舊檔沒有欄位時是空）。
        let json = trace.to_json().expect("JSON 序列化");
        assert!(json.contains("\"system\""), "{json}");
        let parsed = Trace::parse(&json).expect("JSON 再解析");
        assert_eq!(parsed.events[0].system, trace.events[0].system);
        assert_eq!(parsed.system, trace.system);

        // 舊 v1 trace（完全沒有 system 欄位）照樣解析，system 為空。
        let legacy = Trace::parse(sample_json()).expect("舊 trace");
        assert!(legacy.system.is_empty());
        assert!(legacy.events.iter().all(|event| event.system.is_none()));
    }
}
