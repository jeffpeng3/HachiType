//! Linux 端到端：真實 `ht-tsf::session::Session` 的 adapter／IPC client 狀態機
//! ＋ 真實 `ht-engine`，中間只走 `Request`／`Response` 的 JSON wire。
//!
//! 這一層補的是既有覆蓋的空隙：
//! - `ht-engine` 的 host 測試（`host_trace`／`host_protocol_data`）直接餵
//!   `HostSession` 或 `Engine::handle`，沒有 adapter 的狀態機。
//! - `ht-tsf` 的 `session.rs` 測試用假引擎，沒有真核心與真資料。
//!
//! 這裡把兩邊接起來：`ht-tsf` 的 `Session`（Linux 可編）產生 `host` op 信封，
//! transport 把它序列化成 JSON 文字、反序列化成 `ht_proto::Request`、交給
//! `Engine::handle`，再把 `Response` 序列化成 JSON 交回 `Session::decode_reply`。
//! 沒有繞過 `Request::Host`／`Response::Host`：每一則回應都先通過
//! `Response::validate`，再經過 `response_to_reply`／`parse` 這個真實路徑。
//!
//! 上層的 [`Adapter`] 模擬 TSF 的三個回呼（`OnTestKeyDown` → `OnKeyDown` →
//! `OnKeyUp`）與虛擬文件／候選窗，照 `HostFrame` 執行；斷言看文件、
//! preedit、候選窗與 wire 上真的送了哪些事件。跑法與新增案例的步驟見
//! `docs/port/testing.md` 的「Linux 端到端 host/adapter e2e」。
//!
//! 需要 `HT_TESTDATA`；資料不存在時照既有慣例走 `report_missing` 跳過。

mod support;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ht_core::personal::PersonalStore;
use ht_core::session::Session as CoreSession;
use ht_core::zh::keyboard::Keyboard;
use ht_core::zh::syllable::parse_reading;
use ht_core::Mode;
use ht_engine::host::{
    Expect, FieldClass, FocusObs, HostEvent, HostKey, NamedKey, ShiftSide, TraceCase,
};
use ht_engine::{Engine, SessionFactory};
use ht_proto::Request;
use ht_tsf::conn_state::ConnState;
use ht_tsf::session::{HostOutcome, IdleSend, Session, Transport};
use ht_tsf::Client;
use serde_json::Value;

// ---------------------------------------------------------------------------
// wire：真實 JSON 序列化／反序列化，後面接一個真的 Engine
// ---------------------------------------------------------------------------

/// 一條連線後面的引擎與 wire 上送過的請求。
///
/// `engine` 換成新的實例就等於引擎重啟：新引擎沒有舊 session，adapter 必須
/// 重新握手、補 Toggle、重播組字。`connected` 是這條 socket 的狀態。
struct Wire {
    engine: Option<Engine>,
    connected: bool,
    /// wire 上送出的請求（JSON 反序列化後的 `Value`）；測試用它斷言 adapter
    /// 真的送了哪些 op／事件，而不是只看畫面。
    sent: Vec<Value>,
}

impl Wire {
    fn new(engine: Engine) -> Self {
        Wire {
            engine: Some(engine),
            connected: false,
            sent: Vec::new(),
        }
    }
}

/// `ht-tsf` 的 `Transport` 實作：把請求丟給真實引擎，走 JSON wire。
///
/// 正式的 `ipc::Client` 在 Windows 上把同一個 JSON 寫進 pipe；這裡只是把
/// 位元組換成 in-process 呼叫，序列化／反序列化的形狀完全相同。
struct WireTransport {
    wire: Rc<RefCell<Wire>>,
    conn: ConnState,
    generation: u32,
}

impl WireTransport {
    fn roundtrip(&mut self, request: &Value) -> Option<Value> {
        let mut wire = self.wire.borrow_mut();
        if !wire.connected {
            return None;
        }
        let text = serde_json::to_string(request).expect("請求序列化");
        wire.sent
            .push(serde_json::from_str(&text).expect("請求 JSON 形狀"));
        let engine = wire.engine.as_mut()?;
        let parsed: Request = serde_json::from_str(&text).expect("協定 Request 反序列化");
        let response = engine.handle(parsed);
        // 每一則真實回應都要通過協定不變量，否則 adapter 看到的是壞資料。
        response
            .validate()
            .unwrap_or_else(|err| panic!("回應未通過 validate：{err}"));
        let reply_text = serde_json::to_string(&response).expect("回應序列化");
        Some(serde_json::from_str(&reply_text).expect("回應 JSON 形狀"))
    }
}

impl Transport for WireTransport {
    fn request(&mut self, request: &Value) -> Option<Value> {
        self.roundtrip(request)
    }

    fn send_idle(&mut self, request: &Value) -> IdleSend {
        match self.roundtrip(request) {
            Some(reply) => IdleSend::Ready(reply),
            None => IdleSend::Failed,
        }
    }

    fn connected(&self) -> bool {
        let wire = self.wire.borrow();
        wire.connected && wire.engine.is_some()
    }

    fn connect(&mut self) -> bool {
        let mut wire = self.wire.borrow_mut();
        if wire.connected && wire.engine.is_some() {
            return true;
        }
        if wire.engine.is_none() {
            return false;
        }
        wire.connected = true;
        self.generation = self.generation.wrapping_add(1);
        true
    }

    fn close(&mut self) {
        self.wire.borrow_mut().connected = false;
    }

    fn alive(&mut self) -> bool {
        self.connected()
    }

    fn state(&self) -> &ConnState {
        &self.conn
    }

    fn state_mut(&mut self) -> &mut ConnState {
        &mut self.conn
    }

    /// 真的連線世代：每開一條新連線就 +1（`ConnState::bump_generation` 是
    /// crate 私有，transport 自己持有這條連線的世代）。
    fn generation(&self) -> u32 {
        self.generation
    }
}

/// 走真資料的引擎：工廠每次用 `EngineData::session_config(Mode::Mixed)` 建
/// 核心 Session，與 `ht-engine` 服務路徑相同。
fn new_engine(learning: bool) -> Engine {
    let factory: SessionFactory = Arc::new(move || {
        let data = support::data().expect("資料已載入");
        let mut config = data.session_config(Mode::Mixed);
        config.learning = learning;
        CoreSession::new(config)
    });
    Engine::with_factory(factory, None)
}

// ---------------------------------------------------------------------------
// 模擬 host：TSF 的三個回呼＋虛擬文件／候選窗
// ---------------------------------------------------------------------------

/// 候選窗的虛擬狀態（開關、畫面版本、highlight、候選）。
#[derive(Clone, Debug, Default, PartialEq)]
struct Window {
    open: bool,
    revision: u32,
    highlight: i64,
    candidates: Vec<String>,
}

/// 最近一次 `OnTestKeyDown` 拿到的答案（測試用它斷言 adapter 的決策）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ProbeReport {
    available: bool,
    consumed: bool,
    commit_first: bool,
}

/// TSF adapter 的 Linux 替身：呼叫真實 `Session::host`，依 `HostFrame` 執行。
struct Adapter {
    session: Session,
    wire: Rc<RefCell<Wire>>,
    /// 虛擬文件：已提交的文字。
    doc: String,
    /// 畫面上的組字（最近一次呈現的 preedit）。
    preedit: String,
    /// 虛擬候選窗。
    window: Window,
    /// `OnTestKeyDown` 記下的答案，給配對的 `OnKeyDown` 用。
    key_tested: Option<bool>,
    /// `OnTestKeyDown` 已經為了 `commit_first` 送出同一個 Key。
    pre_sent: bool,
    /// 最近一次 `OnKeyDown` 是否吃掉（`OnKeyUp` 配對）。
    eaten: bool,
    /// 最近一次 Probe 的答案。
    last_probe: ProbeReport,
    /// 假時鐘（毫秒）：單按 Shift 的時限判斷。
    now_ms: u64,
}

impl Adapter {
    fn new() -> Adapter {
        Adapter::with_learning(false)
    }

    fn with_learning(learning: bool) -> Adapter {
        let wire = Rc::new(RefCell::new(Wire::new(new_engine(learning))));
        let transport = WireTransport {
            wire: Rc::clone(&wire),
            conn: ConnState::default(),
            generation: 0,
        };
        let session = Session::with_client(Client::with_transport(Box::new(transport)));
        Adapter {
            session,
            wire,
            doc: String::new(),
            preedit: String::new(),
            window: Window::default(),
            key_tested: None,
            pre_sent: false,
            eaten: false,
            last_probe: ProbeReport::default(),
            now_ms: 0,
        }
    }

    /// 引擎消失（斷線）：這條連線打不通。
    fn engine_down(&mut self) {
        let mut wire = self.wire.borrow_mut();
        wire.connected = false;
        wire.engine = None;
    }

    /// 引擎重啟：換一個全新的引擎，連線等下一次請求自己重連。
    fn engine_restart(&mut self) {
        let mut wire = self.wire.borrow_mut();
        wire.connected = false;
        wire.engine = Some(new_engine(false));
    }

    /// wire 上送出的請求（最近的）。
    fn requests(&self) -> Vec<Value> {
        self.wire.borrow().sent.clone()
    }

    /// 清掉 wire 紀錄：之後只看到指定操作送出的事件。
    fn clear_sent(&self) {
        self.wire.borrow_mut().sent.clear();
    }

    /// 從上次 `clear_sent` 之後送出的 `host` 事件種類（`probe`／`key`／...）。
    fn host_event_kinds(&self) -> Vec<String> {
        self.requests()
            .iter()
            .filter(|request| request["op"] == "host")
            .map(|request| request["event"]["kind"].as_str().unwrap_or("?").to_string())
            .collect()
    }

    /// 目前候選窗的選字 id 對應的文字（`parse` 用順序當 id，與引擎一致）。
    fn candidate_texts(&self) -> &[String] {
        &self.window.candidates
    }

    fn tick(&mut self) -> u64 {
        self.now_ms += 20;
        self.now_ms
    }

    /// 套用一則引擎回應到虛擬文件與候選窗。
    ///
    /// 引擎沒回應時 fail-open：畫面保留現狀，`HostOutcome::unavailable` 的
    /// 預設快照不得把使用者的組字清掉。
    fn present(&mut self, outcome: &HostOutcome) {
        if !outcome.available() {
            return;
        }
        let snapshot = &outcome.snapshot;
        if !snapshot.commit.is_empty() {
            self.doc.push_str(&snapshot.commit);
        }
        self.preedit = snapshot.text();
        self.window.open = snapshot.wants_candidate_window();
        self.window.highlight = snapshot.highlight;
        self.window.candidates = snapshot
            .candidates
            .iter()
            .map(|(_, text)| text.clone())
            .collect();
        self.window.revision = outcome.revision();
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

    /// `OnTestKeyDown`：只問引擎這一鍵吃不吃；要交還且 `commit_first` 時先送
    /// 同一個 `Key` 把組字送出（#106）。
    fn test_key_down(&mut self, key: HostKey) -> bool {
        self.key_tested = None;
        // 純修飾鍵（Ctrl／Alt／Win／Caps Lock）不送 IPC：引擎沒有可做的決定。
        if key.is_modifier() && key.shift_side().is_none() {
            self.key_tested = Some(false);
            return false;
        }
        let outcome = self.session.host(HostEvent::Probe(key));
        let report = ProbeReport {
            available: outcome.available(),
            consumed: outcome.consumed(),
            commit_first: outcome.commit_first(),
        };
        self.last_probe = report;
        self.present(&outcome);
        let wants = report.consumed;
        if report.available && !wants && report.commit_first {
            // 交還宿主之前先送出組字：引擎的 Key 事件自己會 commit 再 pass。
            let commit = self.session.host(HostEvent::Key(key));
            self.present(&commit);
            self.pre_sent = true;
        }
        self.key_tested = Some(wants);
        wants
    }

    /// `OnKeyDown`：依 `HostFrame` 的 action 吃掉或交還宿主。
    fn key_down(&mut self, key: HostKey) -> bool {
        let tested = self.key_tested.take();
        if self.pre_sent {
            // TestKeyDown 已經為了 commit_first 送出同一個 Key：這一鍵交還
            // 宿主，不再送第二次，也不重複 commit。
            self.pre_sent = false;
            self.eaten = false;
            return false;
        }
        if key.is_modifier() && key.shift_side().is_none() {
            self.eaten = false;
            return false;
        }
        if tested == Some(false) && key.shift_side().is_none() {
            // TestKeyDown 的 Probe 說不吃：按鍵直接交還宿主，不再送引擎。
            self.host_types(&key);
            self.eaten = false;
            return false;
        }
        let outcome = self.session.host(HostEvent::Key(key));
        if !outcome.available() {
            // 引擎沒回應：fail-open。TestKeyDown 說要吃時字面直接打進文件，
            // 否則交還宿主。
            if tested == Some(true) {
                self.host_types(&key);
                self.eaten = true;
                return true;
            }
            self.eaten = false;
            return false;
        }
        let consumed = outcome.consumed();
        self.present(&outcome);
        if !consumed {
            self.host_types(&key);
        }
        self.eaten = consumed;
        consumed
    }

    /// `OnKeyUp`：Shift 的放開送引擎（單按切換中英）；其他鍵沿用 eaten 配對。
    fn key_up(&mut self, key: HostKey) -> bool {
        if key.shift_side().is_some() {
            let outcome = self.session.host(HostEvent::KeyUp(key));
            self.present(&outcome);
            return outcome.consumed();
        }
        std::mem::take(&mut self.eaten)
    }

    /// 一次完整按鍵：`OnTestKeyDown` → `OnKeyDown` → `OnKeyUp`。
    ///
    /// 回傳 `OnKeyDown` 的結果（是否吃掉）。
    fn press(&mut self, key: HostKey) -> bool {
        let down = HostKey {
            time_ms: self.tick(),
            ..key
        };
        let _ = self.test_key_down(down);
        let eaten = self.key_down(down);
        if key.shift_side().is_some() {
            let up = HostKey {
                time_ms: self.tick(),
                ..key
            };
            let _ = self.key_up(up);
        } else {
            let _ = self.key_up(down);
        }
        eaten
    }

    /// 依序按下一串字元鍵。
    fn type_str(&mut self, text: &str) {
        for ch in text.chars() {
            self.press(HostKey::char(ch));
        }
    }

    fn focus(&mut self, field: FieldClass, focused: bool) {
        let outcome = self.session.host(HostEvent::Focus(FocusObs {
            field,
            secure: false,
            focused,
        }));
        self.present(&outcome);
    }

    fn toggle(&mut self) {
        let outcome = self.session.host(HostEvent::Toggle);
        self.present(&outcome);
    }

    fn idle(&mut self) {
        let outcome = self.session.host(HostEvent::Idle);
        self.present(&outcome);
    }

    fn composition_terminated(&mut self) {
        let outcome = self.session.host(HostEvent::CompositionTerminated);
        self.present(&outcome);
    }

    /// 候選窗點選：帶回畫面上的 revision 與候選 id。
    fn select(&mut self, id: i64) {
        let revision = self.window.revision;
        let outcome = self.session.host(HostEvent::Select { revision, id });
        self.present(&outcome);
    }

    /// 引擎端的 session 關閉（TSF `reset`／drop 的路徑）：引擎會把這條
    /// session 的學習增量併回共用的個人資料。
    fn close_session(&mut self) {
        self.session.reset();
    }

    /// 引擎共用個人資料的目前內容（學習斷言用）。
    fn personal(&self) -> PersonalStore {
        self.wire
            .borrow()
            .engine
            .as_ref()
            .expect("引擎還在")
            .personal_store()
    }

    fn english(&self) -> bool {
        self.session.english()
    }
}

/// 需要 `HT_TESTDATA` 的測試入口；缺資料時照既有慣例跳過。
fn require_data() -> bool {
    if support::data().is_none() {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// 案例
// ---------------------------------------------------------------------------

#[test]
fn english_idle_printable_probes_then_passes_without_a_key_event() {
    if !require_data() {
        return;
    }
    let mut adapter = Adapter::new();
    adapter.toggle();
    assert!(adapter.english(), "toggle 切到英文");

    adapter.clear_sent();
    let eaten = adapter.press(HostKey::char('a'));
    assert!(!eaten, "英文 idle printable 交還宿主");
    assert_eq!(
        adapter.last_probe,
        ProbeReport {
            available: true,
            consumed: false,
            commit_first: false,
        },
        "Probe 回 Pass，沒有 commit_first"
    );
    assert_eq!(
        adapter.host_event_kinds(),
        vec!["probe"],
        "只探測，不送 Key（維持英文 raw 的既有 request 語意）"
    );
    assert_eq!(adapter.doc, "a", "字元由宿主自己的文件處理");
    assert_eq!(adapter.preedit, "");
    assert!(!adapter.window.open);

    // Shift＋字母在英文 idle 一樣交還宿主，字元保留大小寫。
    adapter.clear_sent();
    adapter.press(HostKey::char('A').with_shift());
    assert_eq!(adapter.doc, "aA");
    assert_eq!(adapter.host_event_kinds(), vec!["probe"]);

    // 具名鍵（Enter）同樣交還宿主，不送 Key。
    adapter.clear_sent();
    adapter.press(HostKey::named(NamedKey::Enter));
    assert_eq!(adapter.doc, "aA\n");
    assert_eq!(adapter.host_event_kinds(), vec!["probe"]);

    // 切回中文：組字中的字母就要進引擎了。
    adapter.toggle();
    assert!(!adapter.english());
    adapter.clear_sent();
    adapter.press(HostKey::char('j'));
    assert_eq!(adapter.preedit, "ㄨ");
    assert_eq!(adapter.host_event_kinds(), vec!["probe", "key"]);
    assert_eq!(adapter.doc, "aA\n", "組字還不算提交");
}

#[test]
fn chinese_j_and_ji3_probe_key_preedit_and_commit() {
    if !require_data() {
        return;
    }
    let mut adapter = Adapter::new();
    for (ch, preedit) in [('j', "ㄨ"), ('i', "ㄨㄛ"), ('3', "我")] {
        let eaten = adapter.press(HostKey::char(ch));
        assert!(eaten, "{ch} 要被輸入法吃掉");
        assert_eq!(adapter.preedit, preedit, "打完 {ch} 的 preedit");
    }
    assert!(
        adapter.candidate_texts().iter().any(|text| text == "我"),
        "ji3 的候選要含「我」：{:?}",
        adapter.candidate_texts()
    );
    assert!(
        !adapter.window.open,
        "還沒按方向鍵，候選窗不開（打注音時只看組字）"
    );

    // 沒有候選窗時 Enter 直接送出整段組字。
    let eaten = adapter.press(HostKey::named(NamedKey::Enter));
    assert!(eaten, "組字中 Enter 由輸入法吃掉，不多送換行");
    assert_eq!(adapter.doc, "我");
    assert_eq!(adapter.preedit, "");

    // Backspace：組字中刪掉最後一個單位，不交還宿主。
    let mut adapter = Adapter::new();
    adapter.type_str("ji");
    assert_eq!(adapter.preedit, "ㄨㄛ");
    adapter.clear_sent();
    let eaten = adapter.press(HostKey::named(NamedKey::Backspace));
    assert!(eaten, "組字中 Backspace 吃掉");
    assert_eq!(adapter.host_event_kinds(), vec!["probe", "key"]);
    assert_eq!(adapter.doc, "", "Backspace 不會把組字送進文件");

    // 方向鍵：組字中把游標移進 preedit（不交還宿主）；沒有組字才交還。
    let cursor_after = |adapter: &mut Adapter, key: HostKey| {
        let outcome = adapter.session.host(HostEvent::Key(key));
        let consumed = outcome.consumed();
        let cursor = outcome.snapshot.cursor_rune;
        let frame = outcome.frame.as_ref().expect("要有 frame");
        (consumed, cursor, frame.route.clone())
    };
    let mut adapter = Adapter::new();
    adapter.type_str("ji");
    let (consumed, moved, _) = cursor_after(&mut adapter, HostKey::named(NamedKey::Left));
    assert!(consumed, "組字中 Left 由輸入法吃掉");
    assert!(moved < 2, "Left 把游標移進組字：cursor_rune={moved}");
    let (consumed, back, _) = cursor_after(&mut adapter, HostKey::named(NamedKey::Right));
    assert!(consumed);
    assert_eq!(back, 2, "Right 把游標移回組字尾端");

    // 沒有組字時 Left 交還宿主：route=pass、不送 Key。
    adapter.press(HostKey::named(NamedKey::Escape));
    assert_eq!(adapter.preedit, "");
    adapter.clear_sent();
    let eaten = adapter.press(HostKey::named(NamedKey::Left));
    assert!(!eaten, "沒有組字時方向鍵交還宿主");
    assert_eq!(adapter.host_event_kinds(), vec!["probe"]);
}

#[test]
fn two_stage_enter_during_candidate_selection() {
    if !require_data() {
        return;
    }
    let mut adapter = Adapter::new();
    adapter.type_str("ji3");
    adapter.press(HostKey::named(NamedKey::Down));
    assert!(adapter.window.open, "↓ 開候選窗");
    assert!(
        adapter.window.candidates.iter().any(|text| text == "我"),
        "候選要含「我」：{:?}",
        adapter.window.candidates
    );
    assert_eq!(adapter.preedit, "我", "↓ 不改變 preedit");

    // 第一次 Enter：只套用高亮候選、保留組字。
    let eaten = adapter.press(HostKey::named(NamedKey::Enter));
    assert!(eaten);
    assert!(!adapter.window.open, "第一次 Enter 收掉候選窗");
    assert_eq!(adapter.preedit, "我", "組字還在，等第二次 Enter");
    assert_eq!(adapter.doc, "", "還沒送出文字");

    // 第二次 Enter：送出整段組字。
    let eaten = adapter.press(HostKey::named(NamedKey::Enter));
    assert!(eaten);
    assert_eq!(adapter.preedit, "");
    assert_eq!(adapter.doc, "我");
}

#[test]
fn page_down_while_composing_commits_once_then_passes() {
    if !require_data() {
        return;
    }
    let mut adapter = Adapter::new();
    adapter.type_str("ji");
    assert_eq!(adapter.preedit, "ㄨㄛ");
    adapter.clear_sent();

    let eaten = adapter.press(HostKey::named(NamedKey::PageDown));
    assert!(!eaten, "PageDown 交還宿主（不是換頁鍵）");
    assert_eq!(
        adapter.last_probe,
        ProbeReport {
            available: true,
            consumed: false,
            commit_first: true,
        },
        "Probe 回 Pass＋commit_first"
    );
    assert_eq!(
        adapter.host_event_kinds(),
        vec!["probe", "key"],
        "adapter 先送同一個 Key commit，再交還；不送第二次 Key"
    );
    assert_eq!(adapter.doc, "ㄨㄛ", "組字送出一次");
    assert_eq!(adapter.preedit, "");
    assert!(!adapter.window.open);

    // 沒有組字的 PageDown 不會再送出任何東西，也不會重複 commit。
    adapter.clear_sent();
    let eaten = adapter.press(HostKey::named(NamedKey::PageDown));
    assert!(!eaten);
    assert!(!adapter.last_probe.commit_first);
    assert_eq!(adapter.host_event_kinds(), vec!["probe"]);
    assert_eq!(adapter.doc, "ㄨㄛ", "不得重複 commit");
}

#[test]
fn hachi_ja_lane_down_and_two_stage_enter() {
    if !require_data() {
        return;
    }
    let mut adapter = Adapter::new();
    for (ch, preedit) in [
        ('h', "ㄘ"),
        ('a', "は"),
        ('c', "hac"),
        ('h', "hach"),
        ('i', "8"),
    ] {
        let eaten = adapter.press(HostKey::char(ch));
        assert!(eaten, "{ch} 由輸入法吃掉");
        assert_eq!(adapter.preedit, preedit, "打完 {ch} 的 preedit");
    }
    for want in ["8", "鉢", "ハチ", "蜂", "は血"] {
        assert!(
            adapter.candidate_texts().iter().any(|text| text == want),
            "hachi 的候選要含 {want:?}：{:?}",
            adapter.candidate_texts()
        );
    }

    adapter.press(HostKey::named(NamedKey::Down));
    assert!(adapter.window.open, "↓ 開候選窗");
    assert_eq!(adapter.preedit, "8");
    for want in ["8", "鉢", "ハチ", "蜂", "は血", "８"] {
        assert!(
            adapter.candidate_texts().iter().any(|text| text == want),
            "候選窗要含 {want:?}：{:?}",
            adapter.candidate_texts()
        );
    }

    assert!(adapter.press(HostKey::named(NamedKey::Enter)));
    assert!(!adapter.window.open);
    assert_eq!(adapter.preedit, "8");
    assert_eq!(adapter.doc, "");

    assert!(adapter.press(HostKey::named(NamedKey::Enter)));
    assert_eq!(adapter.preedit, "");
    assert_eq!(adapter.doc, "8");
}

#[test]
fn repeated_zhi_and_tone_completion() {
    if !require_data() {
        return;
    }
    // 連打 ㄓ：候選只能來自字面，不得把未完成注音解成漢字。
    let mut adapter = Adapter::new();
    adapter.type_str("555");
    assert_eq!(adapter.preedit, "ㄓㄓㄓ");
    adapter.press(HostKey::named(NamedKey::Down));
    assert!(adapter.window.open);
    assert_eq!(
        adapter.window.candidates,
        vec!["ㄓ", "5", "555"],
        "未完成注音的候選只有字面"
    );
    assert_eq!(adapter.window.highlight, 0);
    let frame = adapter
        .session
        .host(HostEvent::Probe(HostKey::char('a')))
        .frame
        .expect("Probe 有 frame");
    assert!(
        frame.candidates_all_literal(),
        "候選必須全部來自字面：{:?}",
        frame.candidates()
    );

    // 補聲調鍵（3）：音節完成，↓ 開窗恢復漢字與詞典候選。
    let mut adapter = Adapter::new();
    adapter.type_str("5553");
    assert_eq!(adapter.preedit, "ㄓㄓ只");
    assert!(
        adapter.candidate_texts().iter().any(|text| text == "只"),
        "5553 的候選要含「只」：{:?}",
        adapter.candidate_texts()
    );
    adapter.press(HostKey::named(NamedKey::Down));
    for want in ["只", "子", "指", "止"] {
        assert!(
            adapter.candidate_texts().iter().any(|text| text == want),
            "候選要含 {want:?}：{:?}",
            adapter.candidate_texts()
        );
    }
}

#[test]
fn digits_20030704_and_number_selection() {
    if !require_data() {
        return;
    }
    // 注音 lane 打數字串：逐音節保留按鍵與讀音，最後一鍵完成音節。
    let mut adapter = Adapter::new();
    let expected = [
        ('2', "ㄉ"),
        ('0', "ㄉㄢ"),
        ('0', "ㄉㄢㄢ"),
        ('3', "ㄉㄢ俺"),
        ('0', "ㄉㄢ俺ㄢ"),
        ('7', "ㄉㄢ俺ㄢ˙"),
        ('0', "ㄉㄢ俺ㄢ˙ㄢ"),
        ('4', "ㄉㄢ俺ㄢ˙案"),
    ];
    for (ch, preedit) in expected {
        assert!(adapter.press(HostKey::char(ch)), "{ch} 吃掉");
        assert_eq!(adapter.preedit, preedit, "打完 {ch}");
    }
    for want in ["案", "20030704", "按", "岸", "暗", "黯"] {
        assert!(
            adapter.candidate_texts().iter().any(|text| text == want),
            "20030704 的候選要含 {want:?}：{:?}",
            adapter.candidate_texts()
        );
    }

    // 候選窗開著時按數字選字：數字要進引擎選候選，不能當字面。
    let mut adapter = Adapter::new();
    adapter.type_str("ji3");
    adapter.press(HostKey::named(NamedKey::Down));
    assert!(adapter.window.open);
    assert!(adapter.candidate_texts().iter().any(|text| text == "我"));
    assert!(adapter.candidate_texts().iter().any(|text| text == "ji3"));
    adapter.clear_sent();
    assert!(adapter.press(HostKey::char('2')), "選字數字由輸入法吃掉");
    assert_eq!(adapter.host_event_kinds(), vec!["probe", "key"]);
    assert!(!adapter.window.open, "數字選字收掉候選窗");
    assert_eq!(adapter.preedit, "ji3", "第 2 項是原始輸入 ji3");
}

#[test]
fn mouse_selection_uses_the_frame_revision() {
    if !require_data() {
        return;
    }
    let mut adapter = Adapter::new();
    adapter.type_str("ji3");
    adapter.press(HostKey::named(NamedKey::Down));
    assert!(adapter.window.open);
    let first = adapter.window.candidates[0].clone();
    let revision = adapter.window.revision;
    assert!(revision > 0, "畫面版本要遞增");

    // Probe 不推進畫面版本：同一個 revision 的候選點選仍然有效。
    let probe = adapter.session.host(HostEvent::Probe(HostKey::char('a')));
    assert_eq!(probe.revision(), revision, "Probe 不得推進畫面版本");
    // 舊 revision 的點選要忽略（畫面與組字不變，交還宿主）；adapter 收到新的
    // frame 後照它的 revision 更新，下一個點選才帶最新版本。
    let stale = adapter.session.host(HostEvent::Select {
        revision: revision - 1,
        id: 0,
    });
    assert!(
        !stale.consumed(),
        "舊 revision 的候選點選要交還宿主：{:?}",
        stale.frame
    );
    assert_eq!(
        stale.snapshot.text(),
        "我",
        "舊 revision 的點選不得套用候選"
    );
    adapter.present(&stale);
    assert_eq!(adapter.doc, "", "舊 revision 的點選不得送出文字");

    adapter.select(0);
    assert_eq!(
        format!("{}{}", adapter.doc, adapter.preedit),
        first,
        "點選要套用第 0 個候選 {first:?}（doc={:?} preedit={:?}）",
        adapter.doc,
        adapter.preedit
    );
    // 套用後若還在組字，Enter 會送出剩下的文字；不在組字就維持已提交。
    if !adapter.preedit.is_empty() {
        adapter.press(HostKey::named(NamedKey::Enter));
    }
    assert_eq!(adapter.doc, first);
    assert_eq!(adapter.preedit, "");
    assert!(!adapter.window.open, "送出後候選窗要關掉");
}

#[test]
fn shift_tap_and_caps_routing() {
    if !require_data() {
        return;
    }
    let mut adapter = Adapter::new();
    // 單按右 Shift 切中英：down 與 up 都在時限內。
    adapter.clear_sent();
    let leg = adapter.press(HostKey::named(NamedKey::Shift(ShiftSide::Right)));
    assert!(!leg, "Shift 本身交還宿主");
    assert_eq!(
        adapter.host_event_kinds(),
        vec!["probe", "key", "key_up"],
        "Shift 按下與放開都要進引擎（單按判斷），其他鍵的 keyup 不用"
    );
    assert!(adapter.english(), "單按右 Shift 切到英文");
    let eaten = adapter.press(HostKey::char('a'));
    assert!(!eaten, "英文 idle 交還宿主");
    assert_eq!(adapter.doc, "a");

    // 長按（超過 tap_ms）不切換。
    let now = adapter.tick();
    let down = HostKey {
        time_ms: now,
        ..HostKey::named(NamedKey::Shift(ShiftSide::Right))
    };
    let _ = adapter.test_key_down(down);
    let _ = adapter.key_down(down);
    let up = HostKey {
        time_ms: now + 600,
        ..HostKey::named(NamedKey::Shift(ShiftSide::Right))
    };
    let _ = adapter.key_up(up);
    assert!(adapter.english(), "超過單按時限不切換中英");

    // 左 Shift 預設不切換。
    let mut adapter = Adapter::new();
    adapter.press(HostKey::named(NamedKey::Shift(ShiftSide::Left)));
    assert!(!adapter.english(), "左 Shift 預設不切換中英");

    // Shift＋字母在中文組字中走字面，不停頓也不重播注音。
    let mut adapter = Adapter::new();
    adapter.press(HostKey::char('j'));
    assert_eq!(adapter.preedit, "ㄨ");
    let eaten = adapter.press(HostKey::char('J').with_shift());
    assert!(eaten, "Shift＋字母在組字中由輸入法吃掉");
    assert_eq!(adapter.preedit, "ㄨJ");

    // Escape 丟掉組字，不送進文件。
    let eaten = adapter.press(HostKey::named(NamedKey::Escape));
    assert!(eaten);
    assert_eq!(adapter.preedit, "");
    assert_eq!(adapter.doc, "");

    // Caps Lock 鎖定時字母用基礎小寫送引擎。
    let eaten = adapter.press(HostKey::char('J').with_caps());
    assert!(eaten);
    assert_eq!(adapter.preedit, "ㄨ", "Caps Lock 的 J 走基礎小寫 j");
    // 非 Shift 的 keyup 不送 IPC。
    assert_eq!(
        adapter
            .host_event_kinds()
            .iter()
            .filter(|kind| kind.as_str() == "key_up")
            .count(),
        0,
        "普通鍵的 keyup 由 adapter 的 eaten 配對處理，不進引擎"
    );
}

#[test]
fn blocked_field_is_fail_closed_and_restores_after_leaving() {
    if !require_data() {
        return;
    }
    let mut adapter = Adapter::new();
    adapter.press(HostKey::char('j'));
    assert_eq!(adapter.preedit, "ㄨ");

    adapter.focus(FieldClass::Blocked, true);
    assert_eq!(adapter.preedit, "", "被擋下的欄位不呈現組字");
    assert!(!adapter.window.open);

    // 密碼欄位的按鍵一個都不送引擎，全部交還宿主。
    adapter.clear_sent();
    let eaten = adapter.press(HostKey::char('x'));
    assert!(!eaten);
    assert_eq!(
        adapter.host_event_kinds(),
        vec!["probe"],
        "Blocked 欄位不得送 Key（Probe 本身也不改狀態）"
    );
    assert_eq!(adapter.doc, "x", "字元由宿主自己處理");
    assert_eq!(adapter.preedit, "");

    // 欄位恢復：引擎端保留的組字重新呈現。
    adapter.focus(FieldClass::Normal, true);
    assert_eq!(adapter.preedit, "ㄨ", "欄位恢復後重新呈現保留的組字");

    // 失焦一律送出組字。
    let mut adapter = Adapter::new();
    adapter.type_str("ji");
    assert_eq!(adapter.preedit, "ㄨㄛ");
    adapter.focus(FieldClass::Normal, false);
    assert_eq!(adapter.doc, "ㄨㄛ", "失焦把組字送出");
    assert_eq!(adapter.preedit, "");
}

#[test]
fn private_field_does_not_write_learning() {
    if !require_data() {
        return;
    }
    // 用真實鍵位打 ㄈㄥ ㄐㄧㄥˇ：一般欄位會學習，私密欄位不得寫入學習。
    let type_reading = |adapter: &mut Adapter, reading: &str| {
        let keyboard = Keyboard::standard();
        for syllable in parse_reading(reading) {
            let keys = keyboard.keys(&syllable).expect("音節要有按鍵");
            adapter.type_str(&keys);
        }
    };
    let commit_current = |adapter: &mut Adapter| -> String {
        adapter.press(HostKey::named(NamedKey::Down));
        adapter.press(HostKey::named(NamedKey::Enter));
        if adapter.doc.is_empty() {
            adapter.press(HostKey::named(NamedKey::Enter));
        }
        adapter.doc.clone()
    };

    let mut adapter = Adapter::with_learning(true);
    let before = adapter.personal();
    adapter.focus(FieldClass::Private, true);
    type_reading(&mut adapter, "ㄈㄥ");
    type_reading(&mut adapter, "ㄐㄧㄥˇ");
    let private_text = commit_current(&mut adapter);
    assert!(!private_text.is_empty(), "私密欄位照常輸入");
    adapter.close_session();
    assert_eq!(
        adapter.personal(),
        before,
        "Private 欄位不得寫入個人學習資料"
    );

    // 對照組：同樣的輸入在一般欄位要留下學習，上面的斷言才有意義。
    adapter.doc.clear();
    adapter.focus(FieldClass::Normal, true);
    type_reading(&mut adapter, "ㄈㄥ");
    type_reading(&mut adapter, "ㄐㄧㄥˇ");
    let normal_text = commit_current(&mut adapter);
    assert_eq!(normal_text, private_text, "兩邊送出同一段文字");
    adapter.close_session();
    assert_ne!(
        adapter.personal(),
        before,
        "一般欄位要能學習；Private 的斷言才有意義"
    );
}

#[test]
fn toggle_idle_and_composition_terminated() {
    if !require_data() {
        return;
    }
    // Toggle：組字中切中英，組字保留。
    let mut adapter = Adapter::new();
    adapter.press(HostKey::char('j'));
    assert_eq!(adapter.preedit, "ㄨ");
    adapter.toggle();
    assert!(adapter.english());
    assert_eq!(adapter.preedit, "ㄨ", "Toggle 不動組字");
    adapter.toggle();
    assert!(!adapter.english());

    // Idle（host 事件）：不得清掉非空組字。
    adapter.idle();
    assert_eq!(adapter.preedit, "ㄨ", "Idle 不得清空組字");

    // Idle（計時器路徑，`Session::idle`）：走非同步 idle 的 transport 介面。
    let before = adapter.preedit.clone();
    let snapshot = adapter.session.idle();
    assert_eq!(snapshot.text(), before, "計時器 Idle 也保留組字");
    assert_eq!(
        adapter.host_event_kinds().last().map(String::as_str),
        Some("idle"),
        "計時器路徑送的是 host Idle 事件"
    );

    // CompositionTerminated：丟掉組字，不送出。
    let mut adapter = Adapter::new();
    adapter.type_str("ji");
    adapter.composition_terminated();
    assert_eq!(adapter.preedit, "");
    assert_eq!(adapter.doc, "", "宿主終止不送出文字");
    assert!(!adapter.window.open);

    // 終止後還能重新開始組字。
    adapter.press(HostKey::char('j'));
    assert_eq!(adapter.preedit, "ㄨ");

    // 候選窗開著時失焦：`clear_candidates` 走 CompositionTerminated。
    let mut adapter = Adapter::new();
    adapter.type_str("ji3");
    adapter.press(HostKey::named(NamedKey::Down));
    assert!(adapter.window.open);
    assert!(adapter.session.candidates_open());
    let outcome = adapter.session.clear_candidates();
    assert!(
        outcome.available(),
        "有候選時失焦要送 CompositionTerminated"
    );
    assert!(!adapter.session.candidates_open());
}

#[test]
fn reconnect_replays_host_log_and_reapplies_toggle() {
    if !require_data() {
        return;
    }
    // 組字中引擎重啟：adapter 重連、重播 host_log 的組字，下一鍵接著打。
    let mut adapter = Adapter::new();
    adapter.type_str("ji");
    assert_eq!(adapter.preedit, "ㄨㄛ");
    adapter.engine_restart();
    adapter.clear_sent();

    let eaten = adapter.press(HostKey::char('3'));
    assert!(eaten, "重連後這一鍵照常吃掉");
    assert_eq!(adapter.preedit, "我", "重播 j、i 後再打 3");
    assert_eq!(adapter.doc, "");
    let requests = adapter.requests();
    let kinds: Vec<String> = requests
        .iter()
        .map(|request| {
            if request["op"] == "host" {
                format!("host:{}", request["event"]["kind"].as_str().unwrap_or("?"))
            } else {
                request["op"].as_str().unwrap_or("?").to_string()
            }
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            "hello",
            "health",
            "host:key",
            "host:key",
            "host:probe",
            "host:key"
        ],
        "重連先握手（Ready 沒有 info，補一次 health），再重播 host_log 的組字，才送新的一鍵"
    );
    assert!(adapter.press(HostKey::named(NamedKey::Enter)));
    assert_eq!(adapter.doc, "我");

    // 英文模式重連：新引擎預設中文，adapter 要補一次 Toggle。
    let mut adapter = Adapter::new();
    adapter.toggle();
    assert!(adapter.english());
    adapter.press(HostKey::char('a'));
    assert!(!adapter.press(HostKey::char('a')) && adapter.doc == "aa");
    adapter.engine_restart();
    adapter.clear_sent();
    let eaten = adapter.press(HostKey::char('b'));
    assert!(!eaten, "重連後仍是英文 idle：交還宿主");
    assert_eq!(adapter.doc, "aab");
    let requests = adapter.requests();
    let kinds: Vec<String> = requests
        .iter()
        .map(|request| {
            if request["op"] == "host" {
                format!("host:{}", request["event"]["kind"].as_str().unwrap_or("?"))
            } else {
                request["op"].as_str().unwrap_or("?").to_string()
            }
        })
        .collect();
    assert_eq!(
        kinds,
        vec!["hello", "health", "host:toggle", "host:probe"],
        "重連後補一次 Toggle 再探測：{kinds:?}"
    );
    assert!(adapter.english(), "重連後外殼仍記得英文模式");

    // 引擎消失期間的按鍵 fail-open 交還宿主，不送 Key、不清畫面。
    let mut adapter = Adapter::new();
    adapter.press(HostKey::char('j'));
    assert_eq!(adapter.preedit, "ㄨ");
    adapter.engine_down();
    adapter.clear_sent();
    let eaten = adapter.press(HostKey::char('x'));
    assert!(!eaten, "引擎不在時 fail-open 交還宿主");
    assert_eq!(adapter.doc, "x", "字元由宿主處理，不消失");
    assert_eq!(adapter.preedit, "ㄨ", "畫面保留最後一次成功的組字");
    assert!(
        adapter.host_event_kinds().is_empty(),
        "連 hello 都送不出去：{:?}",
        adapter.requests()
    );
}

#[test]
fn existing_trace_cases_pass_through_the_real_wire() {
    if !require_data() {
        return;
    }
    let dir = ht_testdata::repo_testdata().join("host").join("traces");
    let mut cases: Vec<TraceCase> = std::fs::read_dir(&dir)
        .unwrap_or_else(|err| panic!("讀不到 {}：{err}", dir.display()))
        .map(|entry| entry.expect("目錄項目").path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .map(|path| TraceCase::load(&path).unwrap_or_else(|err| panic!("{err}")))
        .collect();
    cases.sort_by(|a, b| a.name.cmp(&b.name));
    assert!(!cases.is_empty(), "沒有任何 trace 案例");

    let mut failures = Vec::new();
    for case in &cases {
        let mut adapter = Adapter::new();
        if case.english {
            let toggled = adapter.session.host(HostEvent::Toggle);
            if !toggled.frame.is_some_and(|frame| frame.english) {
                failures.push(format!("{}：初始 english 切換失敗", case.name));
                continue;
            }
        }
        for (index, step) in case.steps.iter().enumerate() {
            let outcome = adapter.session.host(step.event);
            let Some(frame) = outcome.frame.as_ref() else {
                failures.push(format!(
                    "{} 第 {} 步（{:?}）：引擎沒有回應",
                    case.name,
                    index + 1,
                    step.event
                ));
                break;
            };
            if let Err(err) = step.expect.check_host(frame) {
                failures.push(format!(
                    "{} 第 {} 步（{:?}）：{err}",
                    case.name,
                    index + 1,
                    step.event
                ));
                break;
            }
            adapter.present(&outcome);
        }
    }
    assert!(
        failures.is_empty(),
        "{} 個 trace 案例有 {} 個失敗：\n{}",
        cases.len(),
        failures.len(),
        failures.join("\n")
    );
    eprintln!(
        "host adapter e2e trace 案例：{} 個全部通過（真 Session＋真 Engine＋JSON wire）",
        cases.len()
    );
}

/// 上面的 `Expect` 只在 trace 測試用得到；這裡單獨驗它對 HostFrame 的介面還在，
/// 避免 trace 檔的預期默默失去效果。
#[test]
fn trace_expectations_are_checked_against_the_wire_frame() {
    if !require_data() {
        return;
    }
    let mut adapter = Adapter::new();
    let outcome = adapter.session.host(HostEvent::Key(HostKey::char('j')));
    let frame = outcome.frame.expect("要有 frame");
    let expect = serde_json::from_value::<Expect>(
        serde_json::json!({ "route": "key", "action": "consume", "preedit": "ㄨ" }),
    )
    .expect("Expect 形狀");
    expect.check_host(&frame).expect("j 的 frame 要符合預期");
    let wrong = serde_json::from_value::<Expect>(serde_json::json!({ "preedit": "我" }))
        .expect("Expect 形狀");
    assert!(
        wrong.check_host(&frame).is_err(),
        "不符的預期一定要失敗，trace 才有守門效果"
    );
}
