//! 測試用的 mock 引擎後端：只記錄請求、回傳測試排定的回應。
//!
//! 這個模組刻意**不**實作任何引擎決策（按鍵路由、組字、候選、隱私政策、
//! 學習）。引擎行為的正確性由 `ht-engine` 的 `host`／`host_trace`／
//! `host_protocol_data`／`host_adapter_e2e` 測試負責；`ht-tsf` 的測試只驗
//! adapter 這一側：送了哪些請求（內容、順序、欄位）、以及依回應執行了哪些
//! 宿主動作（吃掉／交還、commit 文字、組字與候選畫面）。
//!
//! 這裡只做兩件事：
//!
//! 1. 依序記下每個請求的完整 JSON（[`MockEngine::requests`]）；
//! 2. 依測試排定的腳本回一則回應（[`MockEngine::reply`] 等），沒有排定時
//!    只回握手／健康檢查／關閉這類與決策無關的預設形狀。
//!
//! 排定的回應是「測試說引擎回什麼」，不是「假引擎自己算出來的決定」；某個
//! 請求忘了排回應時，`host` op 會拿到沒有 frame 的成功回覆（adapter 一律
//! fail-open），測試因此變紅而不是悄悄通過。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::conn_state::ConnState;
use crate::session::{Client, IdlePoll, IdleSend, Session, Transport, PROTOCOL_VERSION};
use ht_proto::host::{HostAction, HostFrame};

/// 測試自訂的回應函式：依請求決定回什麼（`None` 代表沒有回應）。
///
/// `Send` 只是為了讓 [`MockEngine`] 放進 `Arc<Mutex<..>>`（測試共用的把手）；
/// 回什麼仍然完全由測試決定，不模擬引擎決策。
pub(crate) type Responder = Box<dyn FnMut(&Value) -> Option<Value> + Send>;

/// 排定的回應。
#[derive(Clone, Debug)]
struct Script {
    /// 只回給這個 `op`；`None` 表示下一個任何請求。
    op: Option<&'static str>,
    /// 只回給這個 `host` 事件種類（`Key`／`Probe`／`Idle`…）。
    event: Option<&'static str>,
    reply: Value,
}

impl Script {
    /// 這一筆排定的回應是不是要回給這個請求。
    fn matches(&self, op: &str, event: Option<&str>) -> bool {
        match self.op {
            None => true,
            Some(script_op) => {
                script_op == op
                    && self
                        .event
                        .map(|script_event| Some(script_event) == event)
                        .unwrap_or(true)
            }
        }
    }
}

/// 測試共用的引擎狀態：請求紀錄、腳本與傳輸層故障注入。
///
/// 故障注入（掛住、逾時、關線、無法解析的回應、拒絕、請求沒送出去）是
/// transport 的行為，不是引擎決策，所以留在這裡；它們讓 adapter 的錯誤與
/// 重連路徑可以被測到。
pub(crate) struct MockEngine {
    /// 送出的每個請求（完整 JSON，依序）。
    pub(crate) requests: Vec<Value>,
    /// `hello`／`health` 回的 info（字串 map，與引擎的線路形狀相同）。
    pub(crate) info: Value,
    /// `hello` 回的 session id。
    pub(crate) session: u64,
    /// `hello` 回真正的 `Response::Ready` 線路形狀（沒有 info）。
    pub(crate) ready_wire: bool,
    /// 引擎不在：`connect` 失敗。
    pub(crate) down: bool,
    /// 對端已死：handle 還在，但對方關了（`alive()` 為 false）。
    pub(crate) peer_dead: bool,
    /// 下一次請求沒有回應，視為對方還活著只是慢（逾時，不關線）。
    pub(crate) hang: bool,
    /// 沒有回應時算「對方還活著只是慢」而不是關線。
    pub(crate) timeout: bool,
    /// 接下來幾次請求沒有回應（關線）。
    pub(crate) fail_left: usize,
    /// 接下來幾次請求回無法解析的內容（串流錯位）。
    pub(crate) corrupt_left: usize,
    /// 接下來幾次請求回「引擎正在切換」（拒絕）。
    pub(crate) reject_left: usize,
    /// 排定的錯誤回應（依序，任何請求都套用）。
    pub(crate) error_replies: VecDeque<Value>,
    /// 下一次請求還沒送出就失敗（連線當下已斷）。
    pub(crate) not_sent_once: bool,
    /// idle 請求掛著不回（`IdlePoll::Pending`）。
    pub(crate) idle_pending: bool,
    /// `connect` 成功次數。
    pub(crate) connects: u32,
    /// 目前有沒有連線。
    pub(crate) connected: bool,
    /// 排定的回應，依序取用。
    script: VecDeque<Script>,
    /// 自訂回應函式（測試直接依請求決定回什麼）；設定後就不看 `script`。
    pub(crate) responder: Option<Responder>,
}

impl MockEngine {
    /// 空的引擎狀態：沒有腳本、沒有 info。
    #[allow(dead_code)]
    pub(crate) fn new() -> MockEngine {
        MockEngine {
            requests: Vec::new(),
            info: json!({}),
            session: 1,
            ready_wire: false,
            down: false,
            peer_dead: false,
            hang: false,
            timeout: false,
            fail_left: 0,
            corrupt_left: 0,
            reject_left: 0,
            error_replies: VecDeque::new(),
            not_sent_once: false,
            idle_pending: false,
            connects: 0,
            connected: false,
            script: VecDeque::new(),
            responder: None,
        }
    }

    /// 排一則回應給下一個 `op` 的請求。
    pub(crate) fn reply(&mut self, op: &'static str, reply: Value) {
        self.script.push_back(Script {
            op: Some(op),
            event: None,
            reply,
        });
    }

    /// 排一則回應給下一個這種 `host` 事件（`idle`、`probe`、`key`…）。
    pub(crate) fn reply_host_event(&mut self, kind: &'static str, reply: Value) {
        self.script.push_back(Script {
            op: Some("host"),
            event: Some(kind),
            reply,
        });
    }

    /// 排一則回應給下一個任何請求。
    #[allow(dead_code)]
    pub(crate) fn reply_next(&mut self, reply: Value) {
        self.script.push_back(Script {
            op: None,
            event: None,
            reply,
        });
    }

    /// 排一則 `key` 的 State 回應：引擎說組字是 `preedit`。
    #[allow(dead_code)]
    pub(crate) fn reply_state(&mut self, preedit: &str) {
        self.reply("key", state(preedit));
    }

    /// 排一則 `key` 的 Committed 回應：引擎說送出 `text`。
    #[allow(dead_code)]
    pub(crate) fn reply_committed(&mut self, text: &str) {
        self.reply("key", committed(text));
    }

    /// 排一則 `host` 事件的回應。
    #[allow(dead_code)]
    pub(crate) fn reply_host(&mut self, action: HostAction) {
        self.reply("host", host(action, false));
    }

    /// 依序排好幾個 `host` 事件的回應。
    #[allow(dead_code)]
    pub(crate) fn reply_host_actions(&mut self, actions: impl IntoIterator<Item = HostAction>) {
        for action in actions {
            self.reply_host(action);
        }
    }

    /// 送出過的請求 `op` 名稱，依序。
    #[allow(dead_code)]
    pub(crate) fn ops(&self) -> Vec<&str> {
        self.requests
            .iter()
            .filter_map(|request| request["op"].as_str())
            .collect()
    }

    /// 收到的按鍵文字（`key` op），依序。
    #[allow(dead_code)]
    pub(crate) fn keys(&self) -> Vec<String> {
        self.requests
            .iter()
            .filter(|request| request["op"] == "key")
            .map(|request| match request["key"].as_str() {
                Some(name) => name.to_string(),
                None => serde_json::from_value::<ht_proto::Key>(request["key"].clone())
                    .ok()
                    .and_then(|key| protocol_name(&key))
                    .unwrap_or_default(),
            })
            .collect()
    }

    /// 收到的 host 事件（JSON），依序。
    #[allow(dead_code)]
    pub(crate) fn host_events(&self) -> Vec<&Value> {
        self.requests
            .iter()
            .filter(|request| request["op"] == "host")
            .filter_map(|request| request.get("event"))
            .collect()
    }

    /// 下一個請求的回應；`None` 代表沒有回應。
    fn respond(&mut self, request: &Value) -> Option<Value> {
        let op = request["op"].as_str().unwrap_or("");
        if self.peer_dead || self.hang {
            return None;
        }
        if self.fail_left > 0 {
            self.fail_left -= 1;
            return None;
        }
        if !self.error_replies.is_empty() {
            let reply = self.error_replies.pop_front().expect("剛確認非空");
            return Some(reply);
        }
        if self.reject_left > 0 {
            self.reject_left -= 1;
            return Some(json!({"ok": false, "error": "引擎正在切換"}));
        }
        if let Some(responder) = self.responder.as_mut() {
            return responder(request);
        }
        let event = request
            .get("event")
            .and_then(|event| event["kind"].as_str());
        if let Some(pos) = self
            .script
            .iter()
            .position(|script| script.matches(op, event))
        {
            let script = self.script.remove(pos).expect("剛找到的位置");
            return Some(script.reply);
        }
        Some(self.default_reply(op))
    }

    /// 沒有排腳本時的預設回應：只有與引擎決策無關的握手形狀。
    fn default_reply(&self, op: &str) -> Value {
        match op {
            "hello" if self.ready_wire => json!(ht_proto::Response::Ready {
                protocol: PROTOCOL_VERSION,
                engine: "mock".into(),
                session: self.session,
                bindings: Default::default(),
            }),
            "hello" => json!({"ok": true, "session": self.session, "info": self.info}),
            "health" => json!({"ok": true, "info": self.info}),
            _ => json!({"ok": true}),
        }
    }
}

/// mock 後端：實作 [`Transport`]，把請求交給 [`MockEngine`] 並記下。
pub(crate) struct MockBackend {
    engine: Arc<Mutex<MockEngine>>,
    conn: ConnState,
}

impl MockBackend {
    /// 建立 mock 後端與共用的引擎把手。
    #[allow(dead_code)]
    pub(crate) fn new() -> (MockBackend, Arc<Mutex<MockEngine>>) {
        MockBackend::with_info(json!({}))
    }

    /// 用既有的引擎把手建立 mock 後端。
    pub(crate) fn from_handle(engine: Arc<Mutex<MockEngine>>) -> MockBackend {
        MockBackend {
            engine,
            conn: ConnState::default(),
        }
    }

    /// 建立 mock 後端，`hello`／`health` 回這份 info。
    pub(crate) fn with_info(info: Value) -> (MockBackend, Arc<Mutex<MockEngine>>) {
        let engine = Arc::new(Mutex::new(MockEngine::new()));
        engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .info = info;
        let backend = MockBackend::from_handle(engine.clone());
        (backend, engine)
    }

    /// 直接做一個接上 mock 後端的 [`Session`]。
    pub(crate) fn session() -> (Session, Arc<Mutex<MockEngine>>) {
        MockBackend::session_with_info(json!({}))
    }

    /// 取得引擎把手；測試本身 panic 時鎖會中毒，這裡照樣取用，免得
    /// `Session::drop` 再 panic 一次把測試行程打斷。
    fn lock_engine(&self) -> std::sync::MutexGuard<'_, MockEngine> {
        self.engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 同 [`MockBackend::session`]，但 `hello`／`health` 回這份 info。
    pub(crate) fn session_with_info(info: Value) -> (Session, Arc<Mutex<MockEngine>>) {
        let (backend, engine) = MockBackend::with_info(info);
        let client = Client::with_transport(Box::new(backend));
        (Session::with_client(client), engine)
    }
}

impl Transport for MockBackend {
    fn request(&mut self, request: &Value) -> Option<Value> {
        self.conn.set_request_not_sent(false);
        let mut engine = self.lock_engine();
        if engine.not_sent_once {
            engine.not_sent_once = false;
            engine.connected = false;
            let peer_closed = !(engine.hang || engine.timeout);
            drop(engine);
            self.conn.after_call_failure(peer_closed, true);
            return None;
        }
        engine.requests.push(request.clone());
        // 無法解析的回應：串流已錯位，關線並記傳輸失敗；有組字時外殼
        // 會把組字 commit 出去。
        if engine.corrupt_left > 0 {
            engine.corrupt_left -= 1;
            drop(engine);
            self.conn.after_call_failure(false, false);
            self.close();
            return None;
        }
        let reply = engine.respond(request);
        // hang／timeout 模擬對方還活著只是慢；其餘失敗照舊當成關線。
        let peer_closed = !(engine.hang || engine.timeout);
        drop(engine);
        match reply {
            Some(reply) => {
                self.conn.on_reply();
                Some(reply)
            }
            None => {
                if peer_closed {
                    self.conn.after_call_failure(true, false);
                    self.close();
                } else {
                    // 對方還活著只是慢：逾時不關線，連線與 session 保留，
                    // 也不記傳輸失敗；組字也不 commit。
                    self.conn.set_peer_closed_failure(false);
                }
                None
            }
        }
    }

    fn send_idle(&mut self, request: &Value) -> IdleSend {
        let mut engine = self.lock_engine();
        if engine.idle_pending {
            engine.requests.push(request.clone());
            return IdleSend::Pending;
        }
        engine.requests.push(request.clone());
        let reply = engine.respond(request);
        let peer_closed = !(engine.hang || engine.timeout);
        drop(engine);
        match reply {
            Some(reply) => IdleSend::Ready(reply),
            None => {
                self.conn.set_peer_closed_failure(peer_closed);
                IdleSend::Failed
            }
        }
    }

    fn poll_idle(&mut self) -> IdlePoll {
        let (pending, peer_closed) = {
            let engine = self.lock_engine();
            (engine.idle_pending, !(engine.hang || engine.timeout))
        };
        if pending {
            IdlePoll::Pending
        } else {
            self.conn.set_peer_closed_failure(peer_closed);
            IdlePoll::Gone
        }
    }

    fn connected(&self) -> bool {
        self.lock_engine().connected
    }

    fn connect(&mut self) -> bool {
        let mut engine = self.lock_engine();
        if engine.connected {
            return true;
        }
        engine.connects += 1;
        if engine.down {
            return false;
        }
        engine.connected = true;
        engine.peer_dead = false;
        drop(engine);
        self.conn.bump_generation();
        true
    }

    fn close(&mut self) {
        self.lock_engine().connected = false;
    }

    fn alive(&mut self) -> bool {
        let engine = self.lock_engine();
        engine.connected && !engine.down && !engine.peer_dead
    }

    fn state(&self) -> &ConnState {
        &self.conn
    }

    fn state_mut(&mut self) -> &mut ConnState {
        &mut self.conn
    }
}

/// ht 結構化 [`ht_proto::Key`] → 0c 協定字串鍵名（測試用）。
#[cfg(not(windows))]
fn protocol_name(key: &ht_proto::Key) -> Option<String> {
    crate::session::keys::to_protocol(key)
}

/// ht 結構化 [`ht_proto::Key`] → 0c 協定字串鍵名（測試用）。
#[cfg(windows)]
fn protocol_name(key: &ht_proto::Key) -> Option<String> {
    crate::keys::to_protocol(key)
}

// ---------------------------------------------------------------------------
// 排定回應用的建構器：只是把測試指定的形狀包成線路 JSON。
// ---------------------------------------------------------------------------

/// `Response::State`：引擎說目前組字是 `preedit`、沒有候選。
pub(crate) fn state(preedit: &str) -> Value {
    state_value(preedit, Vec::new(), true, None)
}

/// `Response::State`：指定組字、候選與 handled。
pub(crate) fn state_with(preedit: &str, candidates: Vec<String>, handled: bool) -> Value {
    state_value(preedit, candidates, handled, None)
}

/// `Response::State`：完整指定測試需要的欄位。
#[allow(dead_code)]
pub(crate) fn state_value(
    preedit: &str,
    candidates: Vec<String>,
    handled: bool,
    output_simplified: Option<bool>,
) -> Value {
    json!(ht_proto::Response::State {
        committed: String::new(),
        preedit: preedit.to_string(),
        cursor: preedit.chars().count(),
        cursor_rune: preedit.chars().count(),
        candidates,
        details: Vec::new(),
        segments: Vec::new(),
        highlighted: 0,
        suggestion: None,
        label: None,
        navigating: false,
        rows: 0,
        columns: 0,
        handled: Some(handled),
        menu: None,
        output_simplified,
    })
}

/// `Response::Committed`：引擎說送出 `text`，之後沒有組字。
pub(crate) fn committed(text: &str) -> Value {
    json!(ht_proto::Response::Committed {
        text: text.to_string(),
        post_state: Some(Box::new(ht_proto::Response::State {
            committed: String::new(),
            preedit: String::new(),
            cursor: 0,
            cursor_rune: 0,
            candidates: Vec::new(),
            details: Vec::new(),
            segments: Vec::new(),
            highlighted: 0,
            suggestion: None,
            label: None,
            navigating: false,
            rows: 0,
            columns: 0,
            handled: Some(true),
            menu: None,
            output_simplified: None,
        })),
    })
}

/// 一則 `host` 回應：只有決策與畫面，沒有路由名稱。
#[allow(dead_code)]
pub(crate) fn host(action: HostAction, commit_first: bool) -> Value {
    let mut frame = frame(action);
    frame.commit_first = commit_first;
    host_frame(frame)
}

/// 一則 `host` 回應：指定決策、畫面組字與中英模式。
#[allow(dead_code)]
pub(crate) fn host_with(action: HostAction, preedit: &str, english: bool) -> Value {
    let mut frame = frame(action);
    frame.state = state_response(preedit);
    frame.english = english;
    host_frame(frame)
}

/// 一則 `host` 回應：交還宿主，但先送出目前的組字（`commit_first`）。
///
/// 只有 Windows 的假宿主測試（`t8a_support`）會用到，Linux 建置時是死碼。
#[allow(dead_code)]
pub(crate) fn host_commit_first(preedit: &str) -> Value {
    let mut frame = frame(HostAction::Pass);
    frame.commit_first = true;
    frame.state = state_response(preedit);
    host_frame(frame)
}

/// 一則 `host` 回應：吃掉這一鍵，但引擎說沒處理（`handled=false`）。
///
/// 只有 Windows 的假宿主測試（`t8a_support`）會用到，Linux 建置時是死碼。
#[allow(dead_code)]
pub(crate) fn host_consume_not_handled(preedit: &str) -> Value {
    let mut frame = frame(HostAction::Consume);
    frame.state = state_response_handled(preedit, false);
    host_frame(frame)
}

/// 一則 `host` 回應：交出 `committed` 文字，畫面換成 `preedit`。
#[allow(dead_code)]
pub(crate) fn host_committed(action: HostAction, committed: &str, preedit: &str) -> Value {
    let mut frame = frame(action);
    frame.committed = committed.to_string();
    frame.state = state_response(preedit);
    host_frame(frame)
}

/// 預設的 [`HostFrame`]：空畫面、中文模式、版本 0。
pub(crate) fn frame(action: HostAction) -> HostFrame {
    HostFrame {
        route: "none".into(),
        action,
        committed: String::new(),
        state: state_response(""),
        revision: 0,
        english: false,
        commit_first: false,
    }
}

/// 空的 `Response::State`（沒有組字、沒有候選）。
pub(crate) fn state_response(preedit: &str) -> ht_proto::Response {
    state_response_handled(preedit, true)
}

/// 空的 `Response::State`，`handled` 由測試指定。
pub(crate) fn state_response_handled(preedit: &str, handled: bool) -> ht_proto::Response {
    let runes = preedit.chars().count();
    ht_proto::Response::State {
        committed: String::new(),
        preedit: preedit.to_string(),
        cursor: runes,
        cursor_rune: runes,
        candidates: Vec::new(),
        details: Vec::new(),
        segments: Vec::new(),
        highlighted: 0,
        suggestion: None,
        label: None,
        navigating: false,
        rows: 0,
        columns: 0,
        handled: Some(handled),
        menu: None,
        output_simplified: None,
    }
}

/// `HostFrame` → `Response::Host` 的線路 JSON。
pub(crate) fn host_frame(frame: HostFrame) -> Value {
    json!(ht_proto::Response::Host {
        frame: Box::new(frame)
    })
}
