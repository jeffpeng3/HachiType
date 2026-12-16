//! interactive repl 的核心：吃一行輸入、送一步給引擎、印出觀察值。
//!
//! 輸入語法：
//!
//! - 按鍵 token：`h`、`Enter`、`Down`、`ShiftLeft`、`Shift+a`、`Ctrl+;`（同
//!   [`crate::token`]）。照 [`crate::fixture::DriverMode`] 走 adapter 流程。
//! - 非按鍵 token：`idle`、`toggle`、`focus`、`blur`、`composition_terminated`、
//!   `composition_changed`、`key_up:<token>`、`probe:<token>`、`select:<index>`、
//!   `event:<HostEvent JSON>`。
//! - 指令：`:help`、`:quit`／`:q`、`:save <path>`、`:type <text>`（每個字元一個
//!   key 步驟）、`:key <token>`（送任意按鍵，包括 `Escape`）、`:raw <json>`、
//!   `:select <index>`、`:doc`、`:state`、`:record on|off`。
//! - 單獨一行 `Esc`／`Escape` 結束 repl（要送 Escape 鍵用 `:key Escape`）。
//!
//! 不做 sleep：`Idle` 由明確的 `idle` token 觸發。

use std::path::Path;

use ht_proto::HostEvent;

use crate::driver::{Driver, StepRun};
use crate::fixture::{DriverMode, Fixture, FixtureSettings, Source, Step};
use crate::token::{parse_action, KeyToken};

/// repl 的設定。
#[derive(Debug, Clone)]
pub struct ReplOptions {
    /// `:save` 時的 fixture 名稱；空字串就用檔名。
    pub name: String,
    /// 寫進 fixture 的設定。
    pub settings: FixtureSettings,
    /// driver 模式。
    pub driver: DriverMode,
    /// 錄製每步 observed 值。
    pub record: bool,
}

impl Default for ReplOptions {
    fn default() -> Self {
        Self {
            name: String::new(),
            settings: FixtureSettings::default(),
            driver: DriverMode::Adapter,
            record: false,
        }
    }
}

/// 一次 `feed` 的結果。
#[derive(Debug, Clone, Default)]
pub struct ReplOutput {
    /// 要印出的行。
    pub lines: Vec<String>,
    /// 是否結束。
    pub quit: bool,
}

/// interactive repl。
pub struct Repl {
    driver: Driver,
    options: ReplOptions,
    steps: Vec<Step>,
    last_observation: Option<crate::driver::Observation>,
}

impl Repl {
    /// 開一個 repl；`settings.english` 為 true 時先送一個 toggle。
    pub fn new(mut driver: Driver, options: ReplOptions) -> Result<Self, String> {
        if options.settings.english {
            driver.toggle()?;
        }
        Ok(Self {
            driver,
            options,
            steps: Vec::new(),
            last_observation: None,
        })
    }

    /// 已錄下的步驟。
    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    /// 目前虛擬文件。
    pub fn document(&self) -> &str {
        self.driver.document()
    }

    /// 目前是否在錄製 observed。
    pub fn recording(&self) -> bool {
        self.options.record
    }

    /// 吃一行輸入。
    pub fn feed(&mut self, line: &str) -> ReplOutput {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return ReplOutput::default();
        }
        if let Some(command) = trimmed.strip_prefix(':') {
            return self.command(command.trim());
        }
        // 單獨的 Esc 結束 repl（要送 Escape 鍵請用 `:key Escape`）。
        if trimmed.eq_ignore_ascii_case("esc") || trimmed.eq_ignore_ascii_case("escape") {
            return ReplOutput {
                lines: vec!["（Esc 結束 repl）".to_string()],
                quit: true,
            };
        }
        match parse_action(trimmed) {
            Ok(action) => {
                let step = step_for_action(&action, trimmed);
                self.apply(&action, step)
            }
            Err(err) => ReplOutput {
                lines: vec![format!("錯誤：{err}")],
                quit: false,
            },
        }
    }

    fn command(&mut self, command: &str) -> ReplOutput {
        let (name, rest) = match command.split_once(char::is_whitespace) {
            Some((name, rest)) => (name, rest.trim()),
            None => (command, ""),
        };
        match name {
            "q" | "quit" | "exit" => ReplOutput {
                lines: vec!["bye".to_string()],
                quit: true,
            },
            "help" | "h" | "?" => ReplOutput {
                lines: help_lines(),
                quit: false,
            },
            "doc" => ReplOutput {
                lines: vec![format!("document={:?}", self.driver.document())],
                quit: false,
            },
            "state" => ReplOutput {
                lines: match &self.last_observation {
                    Some(observation) => vec![observation.summary()],
                    None => vec!["（還沒有步驟）".to_string()],
                },
                quit: false,
            },
            "record" => {
                let mut lines = Vec::new();
                match rest {
                    "on" => {
                        self.options.record = true;
                        lines.push("record：on（之後的步驟會記下 observed）".to_string());
                    }
                    "off" => {
                        self.options.record = false;
                        lines.push("record：off".to_string());
                    }
                    "" => lines.push(format!(
                        "record：{}（用 :record on 或 :record off）",
                        if self.options.record { "on" } else { "off" }
                    )),
                    other => lines.push(format!("錯誤：:record 只接受 on／off，收到 {other:?}")),
                }
                ReplOutput { lines, quit: false }
            }
            "save" => self.save(rest),
            "type" => {
                if rest.is_empty() {
                    return ReplOutput {
                        lines: vec!["用法：:type <text>（每個字元換成一個按鍵）".to_string()],
                        quit: false,
                    };
                }
                let mut lines = Vec::new();
                for ch in rest.chars() {
                    let token = KeyToken::token_for_char(ch);
                    match parse_action(&token) {
                        Ok(action) => {
                            let output = self.apply(
                                &action,
                                Step {
                                    key: Some(token.clone()),
                                    ..Step::default()
                                },
                            );
                            lines.extend(output.lines);
                            if output.quit {
                                return ReplOutput { lines, quit: true };
                            }
                        }
                        Err(err) => lines.push(format!("錯誤：{token:?}：{err}")),
                    }
                }
                ReplOutput { lines, quit: false }
            }
            "key" => self.feed_key(rest),
            "raw" => match serde_json::from_str::<HostEvent>(rest) {
                Ok(event) => self.apply(
                    &crate::token::Action::Event(event),
                    Step {
                        event: Some(event),
                        ..Step::default()
                    },
                ),
                Err(err) => ReplOutput {
                    lines: vec![format!("錯誤：HostEvent JSON 解析失敗：{err}")],
                    quit: false,
                },
            },
            "select" => match rest.parse::<usize>() {
                Ok(index) => self.apply(
                    &crate::token::Action::Select(index),
                    Step {
                        select: Some(index),
                        ..Step::default()
                    },
                ),
                Err(_) => ReplOutput {
                    lines: vec![format!("錯誤：:select 需要非負整數索引，收到 {rest:?}")],
                    quit: false,
                },
            },
            other => ReplOutput {
                lines: vec![format!("錯誤：不認識的指令 :{other}（:help 看指令）")],
                quit: false,
            },
        }
    }

    /// `:key <token>`：送任意按鍵 token（包括 `Escape`）。
    fn feed_key(&mut self, token: &str) -> ReplOutput {
        if token.is_empty() {
            return ReplOutput {
                lines: vec!["用法：:key <token>（例如 :key Escape、:key ShiftLeft）".to_string()],
                quit: false,
            };
        }
        match parse_action(token) {
            Ok(crate::token::Action::Key(key)) => self.apply(
                &crate::token::Action::Key(key),
                Step {
                    key: Some(token.to_string()),
                    ..Step::default()
                },
            ),
            Ok(action) => {
                let step = step_for_action(&action, token);
                self.apply(&action, step)
            }
            Err(err) => ReplOutput {
                lines: vec![format!("錯誤：{err}")],
                quit: false,
            },
        }
    }

    fn save(&mut self, path: &str) -> ReplOutput {
        if path.is_empty() {
            return ReplOutput {
                lines: vec!["用法：:save <path>".to_string()],
                quit: false,
            };
        }
        let path = Path::new(path);
        let name = if self.options.name.is_empty() {
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("repl")
                .to_string()
        } else {
            self.options.name.clone()
        };
        let mut fixture = Fixture::new(
            name,
            self.steps.clone(),
            self.options.settings.clone(),
            self.options.driver,
        );
        fixture.description = "ht-replay repl 錄製".to_string();
        fixture.source = Some(Source {
            kind: "repl".to_string(),
            url: None,
            retrieved: None,
            note: None,
        });
        fixture.expect_document = Some(self.driver.document().to_string());
        match fixture.save(path) {
            Ok(()) => ReplOutput {
                lines: vec![
                    format!("已存 {}（{} 步）", path.display(), self.steps.len()),
                    format!("expect_document={:?}", self.driver.document()),
                ],
                quit: false,
            },
            Err(err) => ReplOutput {
                lines: vec![format!("錯誤：{err}")],
                quit: false,
            },
        }
    }

    fn apply(&mut self, action: &crate::token::Action, mut step: Step) -> ReplOutput {
        let index = self.steps.len() + 1;
        let label = step.label();
        match self.driver.apply(action) {
            Ok(run) => {
                let lines = vec![format_step(index, &label, &run)];
                if self.options.record {
                    step.observed = Some(run.observation.clone());
                }
                self.steps.push(step);
                self.last_observation = Some(run.observation);
                ReplOutput { lines, quit: false }
            }
            Err(err) => ReplOutput {
                lines: vec![format!("錯誤（第 {index} 步 {label}）：{err}")],
                quit: false,
            },
        }
    }
}

/// 從 token 建 step（parse_action 已經成功）。
fn step_for_action(action: &crate::token::Action, token: &str) -> Step {
    match action {
        crate::token::Action::Key(_) => Step {
            key: Some(token.to_string()),
            ..Step::default()
        },
        crate::token::Action::KeyUp(_) => Step {
            key_up: Some(token.trim_start_matches("key_up:").to_string()),
            ..Step::default()
        },
        crate::token::Action::Probe(_) => Step {
            probe: Some(token.trim_start_matches("probe:").to_string()),
            ..Step::default()
        },
        crate::token::Action::Event(event) => Step {
            event: Some(*event),
            ..Step::default()
        },
        crate::token::Action::Select(index) => Step {
            select: Some(*index),
            ..Step::default()
        },
    }
}

fn format_step(index: usize, label: &str, run: &StepRun) -> String {
    format!("{index:<3} {label:<16} {}", run.observation.summary())
}

fn help_lines() -> Vec<String> {
    vec![
        "按鍵 token：h、3、Enter、Down、Space、ShiftLeft、Shift+a、Ctrl+;、KP7".to_string(),
        "其他 token：idle、toggle、focus、blur、composition_terminated、composition_changed、"
            .to_string(),
        "            key_up:ShiftLeft、probe:h、select:<index>、event:<HostEvent JSON>".to_string(),
        "指令：:type <text>（逐字元送）、:key <token>（送任意鍵，含 :key Escape）、".to_string(),
        "      :raw <HostEvent JSON>、:select <index>、:doc、:state、:record on|off、".to_string(),
        "      :save <path>（存成 fixture）、:quit（或單獨一行 Esc）".to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::Action;
    use ht_proto::{HostAction, HostFrame, HostKey, Request, Response};

    /// 假引擎：像真的 host frontend 一樣，把每個 Key 的字面接進 preedit，
    /// Enter 送出組字，Down 開候選選取模式。沒有 IME 決策，只夠驗 repl 的
    /// token → 請求 → 記錄的流程。
    struct FakeTransport {
        preedit: String,
        navigating: bool,
        revision: u32,
        sent: Vec<Request>,
    }

    impl FakeTransport {
        fn frame(
            &mut self,
            action: HostAction,
            route: &str,
            committed: String,
            english: bool,
        ) -> Response {
            self.revision += 1;
            let candidates = if self.navigating {
                vec![self.preedit.clone(), "候選二".to_string()]
            } else {
                vec![self.preedit.clone()]
            };
            let state = Response::State {
                committed: committed.clone(),
                preedit: self.preedit.clone(),
                cursor: 0,
                candidates,
                details: vec![],
                segments: vec![],
                highlighted: 0,
                cursor_rune: 0,
                suggestion: None,
                label: None,
                navigating: self.navigating,
                rows: 0,
                columns: 0,
                handled: Some(true),
                menu: None,
                output_simplified: None,
            };
            Response::Host {
                frame: Box::new(HostFrame {
                    route: route.to_string(),
                    action,
                    committed,
                    state,
                    revision: self.revision,
                    english,
                    commit_first: false,
                }),
            }
        }
    }

    impl crate::transport::Transport for FakeTransport {
        fn request(&mut self, request: Request) -> Result<Response, String> {
            self.sent.push(request.clone());
            match request {
                Request::Hello { .. } => Ok(Response::Ready {
                    protocol: ht_proto::PROTOCOL_VERSION,
                    engine: "fake".to_string(),
                    session: 1,
                    bindings: Default::default(),
                }),
                Request::ResetPersonal => Ok(Response::Acknowledged { session: 1 }),
                Request::Close { .. } => Ok(Response::Acknowledged { session: 0 }),
                Request::Host { event } => match event {
                    HostEvent::Probe(key) => {
                        let consume = !matches!(key.named, Some(ht_proto::NamedKey::Enter));
                        Ok(self.frame(
                            if consume {
                                HostAction::Consume
                            } else {
                                HostAction::Pass
                            },
                            "none",
                            String::new(),
                            false,
                        ))
                    }
                    HostEvent::Key(key) => match key.named {
                        Some(ht_proto::NamedKey::Down) => {
                            self.navigating = true;
                            Ok(self.frame(HostAction::Consume, "key", String::new(), false))
                        }
                        Some(ht_proto::NamedKey::Enter) => {
                            let text = std::mem::take(&mut self.preedit);
                            self.navigating = false;
                            Ok(self.frame(HostAction::Consume, "key", text, false))
                        }
                        _ => {
                            if let Some(text) = key.literal() {
                                self.preedit.push_str(&text);
                                Ok(self.frame(HostAction::Consume, "key", String::new(), false))
                            } else {
                                Ok(self.frame(HostAction::Pass, "pass", String::new(), false))
                            }
                        }
                    },
                    HostEvent::Select { .. } => {
                        self.navigating = false;
                        let text = self.preedit.clone();
                        self.preedit.clear();
                        Ok(self.frame(HostAction::Consume, "none", text, false))
                    }
                    _ => Ok(self.frame(HostAction::Pass, "none", String::new(), false)),
                },
                other => Err(format!("fake 不認識 {other:?}")),
            }
        }
    }

    fn repl(record: bool) -> Repl {
        let transport = Box::new(FakeTransport {
            preedit: String::new(),
            navigating: false,
            revision: 0,
            sent: Vec::new(),
        });
        let session = crate::transport::EngineSession::connect(transport, true).expect("握手");
        let driver = Driver::new(session, DriverMode::Adapter);
        Repl::new(
            driver,
            ReplOptions {
                record,
                ..ReplOptions::default()
            },
        )
        .expect("repl")
    }

    fn feed_line(repl: &mut Repl, line: &str) -> String {
        let output = repl.feed(line);
        output.lines.join("\n")
    }

    #[test]
    fn tokens_become_steps_and_print_the_state() {
        let mut repl = repl(false);
        let line = feed_line(&mut repl, "j");
        assert!(line.contains("route=key"), "{line}");
        assert!(line.contains("preedit=\"j\""), "{line}");
        assert_eq!(repl.steps().len(), 1);
        assert_eq!(repl.steps()[0].key.as_deref(), Some("j"));
    }

    #[test]
    fn type_expands_each_char_into_a_step() {
        let mut repl = repl(false);
        let output = repl.feed(":type ab");
        assert_eq!(output.lines.len(), 2, "{:?}", output.lines);
        assert_eq!(repl.steps().len(), 2);
        assert_eq!(repl.steps()[0].key.as_deref(), Some("a"));
        assert_eq!(repl.steps()[1].key.as_deref(), Some("b"));
        assert_eq!(repl.document(), "");
    }

    #[test]
    fn select_and_enter_record_the_steps_and_document() {
        let mut repl = repl(false);
        feed_line(&mut repl, "a");
        feed_line(&mut repl, "Down");
        let line = feed_line(&mut repl, "select:1");
        assert!(line.contains("select(index=1"), "{line}");
        assert!(
            line.contains("committed=\"Some(\\\"a\\\")\"") || line.contains("committed=\"a\""),
            "{line}"
        );
        assert_eq!(repl.document(), "a");
        assert_eq!(repl.steps().len(), 3);
        assert_eq!(repl.steps()[2].select, Some(1));
    }

    #[test]
    fn esc_and_quit_end_the_repl() {
        let mut repl = repl(false);
        assert!(repl.feed(":quit").quit);
        assert!(!repl.feed("j").quit);
        assert!(repl.feed("Esc").quit, "單獨一行 Esc 結束");
        // :key Escape 是送 Escape 鍵，不是結束。
        let output = repl.feed(":key Escape");
        assert!(!output.quit, "{:?}", output.lines);
        assert_eq!(
            repl.steps().last().and_then(|s| s.key.clone()),
            Some("Escape".to_string())
        );
    }

    #[test]
    fn raw_events_are_recorded_as_events() {
        let mut repl = repl(false);
        let output = repl.feed(r#"event:{"kind":"idle"}"#);
        assert!(!output.quit, "{:?}", output.lines);
        assert_eq!(repl.steps().len(), 1);
        assert!(matches!(repl.steps()[0].event, Some(HostEvent::Idle)));
        let output = repl.feed(":raw {\"kind\":\"toggle\"}");
        assert!(!output.quit, "{:?}", output.lines);
        assert!(matches!(repl.steps()[1].event, Some(HostEvent::Toggle)));
    }

    #[test]
    fn save_writes_a_replayable_fixture() {
        let dir = std::env::temp_dir().join(format!("ht-replay-repl-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("暫存目錄");
        let path = dir.join("recorded.json");
        let mut repl = repl(true);
        feed_line(&mut repl, "a");
        feed_line(&mut repl, "Down");
        feed_line(&mut repl, "select:0");
        let output = repl.feed(&format!(":save {}", path.display()));
        assert!(output.lines[0].contains("已存"), "{:?}", output.lines);
        let fixture = Fixture::load(&path).expect("fixture 讀回");
        assert_eq!(fixture.steps.len(), 3);
        assert!(
            fixture.steps[0].observed.is_some(),
            "record 開啟時記下 observed"
        );
        assert_eq!(fixture.steps[1].key.as_deref(), Some("Down"));
        assert_eq!(fixture.steps[2].select, Some(0));
        assert_eq!(fixture.expect_document.as_deref(), Some("a"));
        assert_eq!(fixture.name, "recorded");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_input_is_an_error_line_not_a_step() {
        let mut repl = repl(false);
        let line = feed_line(&mut repl, "Nope");
        assert!(line.contains("錯誤"), "{line}");
        assert_eq!(repl.steps().len(), 0);
        let line = feed_line(&mut repl, ":bogus");
        assert!(line.contains("不認識的指令"), "{line}");
        let line = feed_line(&mut repl, ":save");
        assert!(line.contains("用法"), "{line}");
    }

    #[test]
    fn unknown_select_index_records_no_selection_text() {
        let mut repl = repl(false);
        feed_line(&mut repl, "a");
        feed_line(&mut repl, "Down");
        let line = feed_line(&mut repl, "select:9");
        assert!(line.contains("select(index=9"), "{line}");
    }

    #[test]
    fn key_token_accepts_shift_chords() {
        let mut repl = repl(false);
        let output = repl.feed("Shift+a");
        assert!(!output.quit, "{:?}", output.lines);
        assert_eq!(repl.steps()[0].key.as_deref(), Some("Shift+a"));
        // FakeTransport 的 literal() 對 Shift+a（text = 'A'）是 "A"。
        assert!(
            output.lines[0].contains("preedit=\"A\""),
            "{:?}",
            output.lines
        );
    }

    #[test]
    fn probe_token_is_not_treated_as_a_key_step() {
        let mut repl = repl(false);
        let output = repl.feed("probe:a");
        assert!(!output.quit, "{:?}", output.lines);
        assert_eq!(repl.steps()[0].probe.as_deref(), Some("a"));
        assert!(matches!(
            parse_action("probe:a").expect("probe"),
            Action::Probe(_)
        ));
        let _ = HostKey::char('a');
    }
}
