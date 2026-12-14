//! 0c-server 的 named pipe 用戶端：4 位元組小端序長度 + JSON 的訊框。
//!
//! 與 0c 的差異（T1b／T2 範圍）：
//!
//! - **不經過 `interprocess`**：_client_ 自己用 Win32 `CreateFileW` 開啟管道，
//!   讀寫走 `ReadFile`／`WriteFile` + `OVERLAPPED` + 1 秒逾時。監聽端的
//!   SDDL 由引擎的 `pipe_listener` 自己組，不流經
//!   `interprocess::SecurityDescriptor::deserialize`。
//! - **spawn 保留 ht 做法**：用 [`std::process::Command::args()`] 而不是 0c 的字串
//!   組法，用 `CREATE_NO_WINDOW` 而不是 `DETACHED_PROCESS`（see [`spawn_engine`]）。
//! - **pipe 名稱用現行前綴** `hachitype-<RID>`，由 [`crate::pipe::server_pipe`] 交給
//!   `ht-transport::resolve_pipe_name()` 決定（環境變數 → 註冊機碼 → SID）；呼叫端
//!   也能用 [`Client::with_pipe`] 指定。資料格式維持 4-byte LE + JSON。
//! - 0c 的 `engine.json`／installer 版本目錄解析（`dll_dir`、`engine_dir`、
//!   `programs_dir`）依重做計畫捨棄，改由 adapter 用 [`Client::set_engine_command`]
//!   注入已解析好的引擎執行檔與 argv。
//!
//! 每次 I/O 都用 overlapped 加逾時：單次逾時只代表這一小段時間沒有進展，
//! 先確認另一端是否還活著；對方還活著就繼續等，整體預算用完才放棄並讓外殼
//! 放行按鍵，不得卡住宿主。

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_BUSY, HANDLE,
    WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_SHARE_MODE, OPEN_EXISTING,
};
use windows::Win32::System::Pipes::{PeekNamedPipe, WaitNamedPipeW};
use windows::Win32::System::Threading::{
    CreateEventW, WaitForSingleObject, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::conn_state::ConnState;
use crate::ipc_budget::{self, request_budget_ms, KEY_TIMEOUT_MS};
use crate::ipc_retry::{self, Step};
use crate::log::{zlog, zlog_always};
use crate::pending::{
    drain_pending, exchange, poll_response, Exchange, FrameIo, PendingIdle, Polled,
};
/// 由 workspace 的別名匯入，避免 ipc 依賴 service。
use crate::session::IdlePoll;

/// 單次 I/O 的逾時：只代表「這一小段時間沒有進展」，不代表對方死了。
pub const IO_TIMEOUT_MS: u32 = 1000;
/// 收尾／探測請求的整體預算；分類見 [`crate::ipc_budget::request_budget_ms`]。
pub use crate::ipc_budget::{STARTUP_TIMEOUT_MS, TEARDOWN_TIMEOUT_MS};
/// 啟動 server 後等待管道出現的時間。
pub const SPAWN_WAIT_MS: u32 = 5000;
/// 兩次啟動之間至少隔這麼久：server 反覆死掉時不會每鍵都啟動一次、也不會每鍵都等 5 秒。
pub const RESPAWN_INTERVAL: Duration = Duration::from_secs(10);

/// 單一訊框上限：與 `ht_proto::frame::DEFAULT_MAX_FRAME` 相同（1 MiB）。
pub const MAX_FRAME: u32 = ht_proto::frame::DEFAULT_MAX_FRAME as u32;

/// 引擎 pipe 前綴；與引擎共用 `ht-transport` 的預設名稱。
pub const PIPE_PREFIX: &str = ht_transport::BASE_PIPE_NAME;
/// 引擎與 TIP 共用的 pipe 覆寫變數。
pub const PIPE_ENV: &str = ht_transport::PIPE_ENV;

/// 以 NUL 結尾的 UTF-16。
pub fn wide(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

/// 把以 NUL 結尾的 UTF-16 pipe 名稱轉回可讀字串，供除錯 log 使用。
fn pipe_name(pipe: &[u16]) -> String {
    let end = pipe.iter().position(|&u| u == 0).unwrap_or(pipe.len());
    String::from_utf16_lossy(&pipe[..end])
}

/// 訊框：4-byte 小端長度 + JSON，與 `ht_proto::frame`／0c `bridge/ipc` 同格式。
pub fn frame(v: &Value) -> Option<Vec<u8>> {
    let body = serde_json::to_vec(v).ok()?;
    ht_proto::frame::encode(&body).ok()
}

/// 引擎執行檔與 argv，由 adapter（T1a／session）解析後注入。
#[derive(Clone, Debug, Default)]
pub struct EngineCommand {
    /// `ht-engine.exe` 的完整路徑。
    pub exe: PathBuf,
    /// 傳給引擎的 argv，例如 `--socket ... --data ...`。
    pub args: Vec<String>,
}

/// 這條管道還活著嗎：不送請求，只看對方關了沒有。
fn peer_closed(h: HANDLE) -> bool {
    unsafe { PeekNamedPipe(h, None, 0, None, None, None) }.is_err()
}

/// 正式 Windows pipe 的訊框讀寫。
struct PipeIo(HANDLE);

impl FrameIo for PipeIo {
    fn write(&mut self, data: &[u8], deadline: Instant, peer_alive: &dyn Fn() -> bool) -> bool {
        write_all_until(self.0, data, deadline, peer_alive)
    }

    fn read(
        &mut self,
        buf: &mut [u8],
        deadline: Instant,
        peer_alive: &dyn Fn() -> bool,
    ) -> (bool, usize) {
        read_all_until_count(self.0, buf, deadline, peer_alive)
    }

    fn read_some(&mut self, buf: &mut [u8]) -> Option<usize> {
        let mut available = 0u32;
        let ok = unsafe { PeekNamedPipe(self.0, None, 0, None, Some(&mut available), None) };
        if ok.is_err() {
            return None; // 對方關線
        }
        if available == 0 {
            return Some(0); // 還沒到
        }
        let n = (available as usize).min(buf.len());
        let alive = || true;
        let deadline = Instant::now() + Duration::from_millis(5);
        let (_, read) = read_all_until_count(self.0, &mut buf[..n], deadline, &alive);
        Some(read)
    }
}

pub struct Client {
    pipe: Vec<u16>, // 以 NUL 結尾
    handle: Option<HANDLE>,
    /// 世代、重啟期限與失敗分類；這是正式路徑唯一的一份。
    state: ConnState,
    last_spawn: Option<Instant>,
    /// 連不上時可以啟動安裝的引擎；只有日常的管道（`Client::new`）可以，測試用管道不啟動。
    may_start: bool,
    /// SEC-1：連上後驗 server pid／image／SID／session。正式管道
    /// （`Client::new`）必驗；`with_pipe` 是測試假引擎，不驗。
    verify_server: bool,
    /// spawn 用的執行檔與 argv；`None` 代表只連已在執行的引擎。
    engine: Option<EngineCommand>,
    /// 已送出、還沒讀到回應的請求（按鍵與 idle 都算）：版本 6 起逾時保留
    /// 連線，遲到的回應依請求 id 丟棄。
    pending_idle: PendingIdle,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.close();
    }
}

/// 速率限制：距上次啟動不到 RESPAWN_INTERVAL 就不再啟動。
pub fn may_spawn(last: &mut Option<Instant>) -> bool {
    let now = Instant::now();
    if let Some(t) = *last {
        if now.duration_since(t) < RESPAWN_INTERVAL {
            return false;
        }
    }
    *last = Some(now);
    true
}

/// engine.json 的目錄欄位：只接受 `versions/<名稱>`，不含 `..`、反斜線或更深的層級。
///
/// 0c 相容核心更新仍沿用這條檢查；ht-tsf 不讀 engine.json，保留此純函式
/// 供 adapter 驗證外部提供的引擎目錄。
pub fn valid_engine_directory(dir: &str) -> bool {
    let mut parts = dir.split('/');
    matches!((parts.next(), parts.next(), parts.next()), (Some("versions"), Some(name), None)
        if !name.is_empty() && name != "." && name != ".." && !dir.contains('\\'))
}

impl Client {
    /// 用 ht 引擎的管道建立連線；必要時可啟動引擎。
    // 引擎管道名取自行程環境，Default 沒有額外語意，且 COM／服務端一律走 `new()`。
    #[allow(clippy::new_without_default)]
    pub fn new() -> Client {
        let mut client = Client::with_pipe(&crate::pipe::server_pipe()).with_may_start(true);
        client.verify_server = true;
        client
    }

    /// 只用指定管道（測試用），不啟動引擎。
    pub fn with_pipe(name: &str) -> Client {
        Client {
            pipe: wide(name),
            handle: None,
            state: ConnState::default(),
            last_spawn: None,
            may_start: false,
            verify_server: false,
            engine: None,
            pending_idle: PendingIdle::default(),
        }
    }

    /// 是否允許在連不上時啟動引擎；`Client::new()` 預設允許。
    pub fn with_may_start(mut self, may_start: bool) -> Self {
        self.may_start = may_start;
        self
    }

    /// 注入引擎執行檔與 argv；沒注入時 [`Client::connect`] 只連已在執行的引擎。
    pub fn set_engine_command(&mut self, command: EngineCommand) {
        self.engine = Some(command);
    }

    /// 連線狀態；`Transport` 只透過它讀寫世代與失敗分類。
    pub(crate) fn state(&self) -> &ConnState {
        &self.state
    }

    pub(crate) fn state_mut(&mut self) -> &mut ConnState {
        &mut self.state
    }

    /// 剛失敗的把手是不是被另一端關掉（不是逾時）：引擎還在、只是慢，不當成重啟。
    fn peer_closed(&self) -> bool {
        self.handle.is_some_and(peer_closed)
    }

    /// 逾時或 I/O 失敗後放手：對方關掉才記成重啟，還活著就只是這次請求失敗。
    ///
    /// 版本 6 起**讀取逾時不走這裡**：對方還活著時保留連線與 session，只放棄
    /// 等這一鍵（[`Client::call_with`] 的 `Exchange::Kept`）。會進到這裡的是
    /// 寫入失敗、訊框長度錯誤與對端關線，這些仍然關線重連。
    fn give_up(&mut self, op: &str, started: Instant, what: &str) {
        let closed = self.peer_closed();
        self.state.set_peer_closed_failure(closed);
        zlog_always!(
            "call: {what}失敗 op={op} 已等待={}ms peer_closed={closed}，當引擎忙放行",
            started.elapsed().as_millis()
        );
        if closed {
            self.state.expect_restart();
        }
        self.close();
    }

    /// 目前是否持有連線（不代表引擎仍在；下一次呼叫才會發現斷線）。
    pub fn connected(&self) -> bool {
        self.handle.is_some()
    }

    /// 連線是否還在：不送請求、不等待，只看管道另一端關了沒有。斷了，或有不該有的
    /// 殘留資料（訊框會錯位），就關掉連線，下一次呼叫照常重連。
    ///
    /// 有請求已送出、回應還沒讀完時，管線裡有資料是正常的：那是逾時保留的
    /// 遲到回應或非同步 idle 的回應，不算錯位，連線留著。
    pub fn alive(&mut self) -> bool {
        let Some(h) = self.handle else {
            return false;
        };
        let mut available = 0u32;
        let ok = unsafe { PeekNamedPipe(h, None, 0, None, Some(&mut available), None) }.is_ok();
        if !ok {
            self.state.expect_restart(); // 引擎關掉了連線：多半正在重啟（#216）
            self.close();
            return false;
        }
        // 有還在等回應的請求時，管道裡有資料是正常的（遲到的按鍵／idle
        // 回應），不能當成訊框錯位而斷線。
        if available != 0 && !self.pending_idle.has_pending_request() {
            self.close();
            return false;
        }
        true
    }

    /// 只連已經在執行的引擎，不啟動、不等待（Activate 時查開始時的模式，#160）。
    pub fn connect_existing(&mut self) -> bool {
        zlog!(
            "connect_existing: pipe={} handle={} closing_writer={} restart_pending={}",
            pipe_name(&self.pipe),
            self.handle.is_some(),
            self.state.closing_writer(),
            self.state.restart_pending()
        );
        if self.handle.is_some() {
            return true;
        }
        if self.state.closing_writer() && self.state.restart_pending() {
            zlog!("connect_existing: 前置檢查回 false：closing_writer && restart_pending");
            return false;
        }
        self.connect_once().is_ok()
    }

    /// 放掉連線；下一次呼叫照常重連（代數會變，session 會重開）。
    pub fn release(&mut self) {
        self.close();
    }

    fn close(&mut self) {
        if let Some(h) = self.handle.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
        // 遲到的回應跟著舊連線一起丟掉；新連線不會有它。請求 id 計數器不歸零：
        // 它是單調遞增的，重連後新請求的 id 一定更大。
        self.pending_idle.clear();
    }

    fn connect_once(&mut self) -> Result<(), u32> {
        let pipe = self.pipe.clone();
        zlog!("connect_once: pipe={}", pipe_name(&pipe));
        self.connect_to(&pipe)
    }

    /// 直接用 Win32 `CreateFileW` 開啟 overlapped 管道，完全不經過 `interprocess`。
    fn connect_to(&mut self, pipe: &[u16]) -> Result<(), u32> {
        let name = pipe_name(pipe);
        zlog!("connect_to: CreateFileW pipe={name}");
        unsafe {
            match CreateFileW(
                PCWSTR::from_raw(pipe.as_ptr()),
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            ) {
                Ok(h) => {
                    // SEC-1：pipe 名稱可能被同使用者其他行程搶先建立。
                    // 送任何按鍵前先核對 server 是自家引擎（pid／image／
                    // SID／session），不符就關線拒絕，不送資料。
                    if self.verify_server {
                        let server = ht_transport::pipe_server_identity(h.0 as isize);
                        let verified = server.as_ref().is_some_and(|server| {
                            ht_transport::verify_server(
                                server,
                                &ht_transport::current_identity(),
                                &["ht-engine.exe"],
                            )
                            .is_ok()
                        });
                        if !verified {
                            zlog_always!(
                                "connect_to: 拒絕未驗證的 pipe server pipe={name} pid={:?} image={:?}",
                                server.as_ref().and_then(|server| server.pid),
                                server.as_ref().and_then(|server| server.image_name())
                            );
                            let _ = CloseHandle(h);
                            return Err(ERROR_FILE_NOT_FOUND.0);
                        }
                    }
                    zlog!("connect_to: 成功 pipe={name}");
                    self.handle = Some(h);
                    self.state.bump_generation();
                    Ok(())
                }
                Err(_) => {
                    let code = GetLastError().0;
                    zlog_always!("connect_to: CreateFileW 失敗 pipe={name} GetLastError={code}");
                    Err(code)
                }
            }
        }
    }

    /// 用 [`std::process::Command::args()`] + [`CREATE_NO_WINDOW`] 啟動引擎後立刻放手。
    ///
    /// `Command` 在 Windows 上會把每個 argv 正確跳脫後再呼叫 `CreateProcessW`，
    /// 不用自己處理 `lpCommandLine` 的引號規則（0c 用 `wide(&format!(...))` 字串組法，
    /// 空白路徑會出錯）。用 `CREATE_NO_WINDOW` 而非 `DETACHED_PROCESS`：後者只切斷父行程
    /// 的 console，Windows 仍會配置新 console 因而彈出終端機；前者保留 console handle
    /// 但不建立視窗。兩者互斥，只能選一個。
    fn spawn_engine(command: &EngineCommand) -> Option<u32> {
        // DOC-7：清掉宿主環境中會改道引擎行為的變數，cwd 固定在引擎
        // 目錄。宿主（可能是任何 App）繼承來的 HT_IME_PIPE 等 override
        // 不能影響引擎的 pipe 名稱；PATH 等系統變數保留。
        let mut cmd = Command::new(&command.exe);
        cmd.args(&command.args)
            .env_remove(ht_transport::PIPE_ENV)
            .env_remove("HT_ENGINE_ADMIN_TOKEN")
            .creation_flags((CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP).0);
        if let Some(dir) = command
            .exe
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
        {
            cmd.current_dir(dir);
        }
        let child = cmd.spawn().ok()?;
        // 不 wait、不用 job object 的 KILL_ON_JOB_CLOSE；drop child 只關我們這端的 handle。
        Some(child.id())
    }

    /// 啟動引擎；回傳是否真的啟動了（有速率限制）。
    /// 沙箱應用程式裡的 DLL 不能啟動程式，只能連上已在執行的引擎。
    fn spawn_server(&mut self) -> bool {
        if !self.may_start || !may_spawn(&mut self.last_spawn) {
            return false;
        }
        let Some(command) = self.engine.clone() else {
            zlog_always!("spawn: 未設定 EngineCommand，只連已在執行的引擎");
            return false;
        };
        match Self::spawn_engine(&command) {
            Some(pid) => {
                zlog_always!("spawn: pid={pid}");
                true
            }
            None => {
                zlog_always!("spawn: 失敗");
                false
            }
        }
    }

    /// 確保已連上；必要時啟動引擎。失敗回傳 false。
    pub fn connect(&mut self) -> bool {
        self.connect_until(Instant::now() + Duration::from_millis(KEY_TIMEOUT_MS as u64))
    }

    /// 同 [`Self::connect`]，但整體受 `deadline` 約束（DOC-7 單鍵總
    /// deadline：connect 等待與後續 I/O 共用同一個期限，不各自重置）。
    fn connect_until(&mut self, deadline: Instant) -> bool {
        if self.handle.is_some() {
            return true;
        }
        if self.state.restart_pending() {
            // 引擎正在重啟（#216）：只試一次、不在這裡等，由 Session::handle 在期限內反覆試。
            // 舊 writer 拒絕過時接管者由更新器啟動：不要連回仍在關閉的 writer，也不自己啟動。
            return match self.connect_once() {
                Ok(()) => true,
                Err(code) if code == ERROR_FILE_NOT_FOUND.0 => {
                    if !self.state.closing_writer() && self.spawn_server() {
                        zlog_always!("connect: 引擎重啟中，管道還不在，已啟動引擎");
                    }
                    false
                }
                Err(_) => false,
            };
        }
        if self.state.has_restart_deadline() {
            self.state.abandon_restart(); // 期限已過：這一次 server 不在就不等
        }
        for attempt in 0..2 {
            match self.connect_once() {
                Ok(()) => return true,
                Err(code) if code == ERROR_PIPE_BUSY.0 => {
                    unsafe {
                        // 等管道空出來也用按鍵預算：這個 connect 可能在 OnKeyDown 的堆疊上。
                        let wait_ms = deadline
                            .saturating_duration_since(Instant::now())
                            .as_millis()
                            .min(KEY_TIMEOUT_MS as u128)
                            as u32;
                        if wait_ms == 0 {
                            return false;
                        }
                        let _ = WaitNamedPipeW(PCWSTR::from_raw(self.pipe.as_ptr()), wait_ms);
                    }
                    if self.connect_once().is_ok() {
                        return true;
                    }
                }
                Err(code) if code == ERROR_FILE_NOT_FOUND.0 && attempt == 0 => {
                    if !self.spawn_server() {
                        return false; // 沒有啟動就不等：server 不在時每鍵立刻放行
                    }
                    // 不在這裡等 server 建好管道：這個呼叫來自按鍵回呼，卡住就是
                    // 卡住宿主程式的 UI。改成記下重啟期限，之後的按鍵在同一個
                    // 窗口內各試一次，引擎載入完成就先連上，連上前的按鍵照常放行。
                    let deadline = Instant::now() + Duration::from_millis(SPAWN_WAIT_MS as u64);
                    self.state.set_restart_until(deadline);
                    zlog_always!(
                        "connect: 已啟動引擎，等它在 {} ms 內建好管道",
                        SPAWN_WAIT_MS
                    );
                    return false;
                }
                Err(code) => {
                    zlog_always!("connect: 失敗 code={code}");
                    return false;
                }
            }
        }
        false
    }

    /// 送出一個 Envelope 並讀回 Reply。連線失敗回傳 None，並關閉連線（下次呼叫會重連）。
    ///
    /// 版本 6：每個請求帶單調遞增的 `id`，引擎原樣回帶；讀取逾時只放棄等
    /// 這一鍵，**不關連線**，session 保留，遲到的回應由下一次讀取依 `id` 丟棄。
    pub fn call(&mut self, envelope: &Value) -> Option<Value> {
        self.call_with(envelope)
    }

    /// 停頓重繪專用：與 [`Client::call`] 同一條路徑。
    ///
    /// 版本 6 起所有請求的逾時都保留連線與 session，這個方法只保留語意標記；
    /// 遲到的回應依請求 `id` 丟棄，不會被當成後續請求的答案。
    pub fn call_idle(&mut self, envelope: &Value) -> Option<Value> {
        self.call_with(envelope)
    }

    /// 非同步 idle：只把請求寫出去就返回，回應由 [`Client::poll_idle`] 收。
    ///
    /// UI 執行緒不必等引擎算完，按鍵手感不受停頓重繪影響。管線裡已經到齊的
    /// 舊回應先依 id 讀掉；還沒到的直接排在自己的回應前面，之後讀按鍵答案時跳過。
    pub fn send_idle(&mut self, envelope: &Value) -> bool {
        self.state.set_request_not_sent(false);
        let budget = request_budget_ms(envelope);
        let deadline = Instant::now() + Duration::from_millis(budget as u64);
        if !self.connect_until(deadline) {
            return false;
        }
        let Some(h) = self.handle else {
            return false;
        };
        let mut payload = ipc_budget::strip_hints(envelope).into_owned();
        self.assign_request_id(&mut payload);
        let Some(bytes) = frame(&payload) else {
            self.state.set_peer_closed_failure(false);
            return false;
        };
        let op = envelope["op"].as_str().unwrap_or("?");
        let started = Instant::now();
        let peer_alive = || !peer_closed(h);
        let mut io = PipeIo(h);
        // 先前請求的遲到回應若已經到了，先依 id 讀掉；還沒到的不等待，
        // 直接送這個請求。
        if self.pending_idle.has_pending_request()
            && !drain_pending(&mut io, &mut self.pending_idle)
        {
            self.state.set_peer_closed_failure(false);
            self.close();
            return false;
        }
        if !write_all_until(h, &bytes, deadline, &peer_alive) {
            self.give_up(op, started, "寫入");
            return false;
        }
        // 請求已送出：之後只等這一則回應，不再補送。
        self.pending_idle.expect_frame();
        true
    }

    /// 非阻塞收 idle 回應；每次呼叫最多讀目前管道裡已到的位元組。
    pub fn poll_idle(&mut self) -> IdlePoll {
        if !self.pending_idle.has_pending_request() {
            return IdlePoll::Gone;
        }
        let Some(h) = self.handle else {
            self.pending_idle.clear();
            return IdlePoll::Gone;
        };
        let mut io = PipeIo(h);
        match poll_response(&mut io, &mut self.pending_idle) {
            Polled::Pending => IdlePoll::Pending,
            Polled::Closed => {
                self.state.set_peer_closed_failure(self.peer_closed());
                self.close();
                IdlePoll::Gone
            }
            Polled::Frame(buf) => match serde_json::from_slice::<Value>(&buf) {
                Ok(v) => {
                    self.state.set_peer_closed_failure(false);
                    IdlePoll::Ready(v)
                }
                Err(_) => {
                    self.state.set_peer_closed_failure(false);
                    self.close();
                    IdlePoll::Gone
                }
            },
        }
    }

    /// 配一個單調遞增的請求 id 寫進 payload，並記進 pending。
    ///
    /// 引擎在回應原樣回帶；外殼讀回應時與 `expect_id` 相符才處理，遲到的
    /// 舊回應依 id 丟棄。每個送出的請求都要有 id，否則遲到回應無從辨認。
    fn assign_request_id(&mut self, payload: &mut Value) -> u64 {
        crate::pending::assign_request_id(payload, &mut self.pending_idle)
    }

    fn call_with(&mut self, envelope: &Value) -> Option<Value> {
        self.state.set_request_not_sent(false);
        // DOC-7：單鍵總 deadline 從呼叫開始算，connect 與 I/O 共用。
        let budget = request_budget_ms(envelope);
        let started = Instant::now();
        let deadline = started + Duration::from_millis(budget as u64);
        if !self.connect_until(deadline) {
            // 對端已經關掉連線（引擎退出／重啟）時，連不上的這一次就要記下重啟期限；
            // 和 alive() 與 give_up() 的判斷一致，讓 Preflight 立刻知道要等。
            if !self.alive() {
                self.state.expect_restart();
            }
            return None;
        }
        // 預算分類見 ipc_budget；內部標記只在本行程使用，送訊框前拿掉。
        // 版本 6：每個請求配一個單調遞增的 id 並記進 pending；引擎原樣回帶，
        // 遲到的回應依 id 丟棄。
        let mut payload = ipc_budget::strip_hints(envelope).into_owned();
        let id = self.assign_request_id(&mut payload);
        let Some(bytes) = frame(&payload) else {
            // 本機編碼失敗，不是對方關線；讓 session 走「傳輸失敗」而不是重啟。
            self.state.set_peer_closed_failure(false);
            self.state.after_call_failure(false, false);
            self.close();
            return None;
        };
        let h = self.handle?;
        let op = envelope["op"].as_str().unwrap_or("?").to_string();
        let peer_alive = || !peer_closed(h);
        let mut io = PipeIo(h);
        // 上一個請求的遲到回應若已經到了，先依 id 讀掉；還沒到的話不等待，
        // 直接送這個請求，讓按鍵預算用在按鍵自己的答案上。
        if self.pending_idle.has_pending_request()
            && !drain_pending(&mut io, &mut self.pending_idle)
        {
            // 連新請求都還沒寫出去：呼叫端可以安全地在重連後重送同一個按鍵。
            self.state.set_peer_closed_failure(false);
            self.state.after_call_failure(false, true);
            self.close();
            return None;
        }
        match exchange(
            &mut io,
            &mut self.pending_idle,
            &bytes,
            deadline,
            &peer_alive,
        ) {
            Exchange::Frame(buf) => match serde_json::from_slice::<Value>(&buf) {
                Ok(v) => {
                    self.state.on_reply();
                    Some(v)
                }
                Err(_) => {
                    self.state.set_peer_closed_failure(false);
                    self.state.after_call_failure(false, false);
                    self.close();
                    None
                }
            },
            Exchange::Kept => {
                // 引擎還在算：版本 6 逾時不斷線。連線與 session 保留，這一次
                // 呼叫回 None（外殼放行按鍵）；遲到的回應在之後的讀取依 id 丟棄。
                self.state.set_peer_closed_failure(false);
                zlog_always!(
                    "call: 讀取逾時 op={op} id={id} 已等待={}ms，保留連線與 session",
                    started.elapsed().as_millis()
                );
                None
            }
            Exchange::NotSent => {
                self.state.set_peer_closed_failure(false);
                self.state.after_call_failure(false, true);
                self.close();
                None
            }
            Exchange::Failed => {
                self.give_up(&op, started, "讀取");
                let peer_closed = self.state.peer_closed_failure();
                self.state.after_call_failure(peer_closed, false);
                self.close();
                None
            }
        }
    }
}

/// 一次 overlapped I/O 的結果。逾時與錯誤要分開：逾時還有機會在同一請求上繼續等。
enum Io {
    Done(u32),
    Timeout,
    Error,
}

/// 一次 overlapped I/O：回傳完成的位元組數、逾時或錯誤。
fn overlapped(
    h: HANDLE,
    timeout: Duration,
    op: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
) -> Io {
    unsafe {
        let event = match CreateEventW(None, true, false, PCWSTR::null()) {
            Ok(event) => event,
            Err(_) => return Io::Error,
        };
        let mut ov = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let started = op(&mut ov);
        let mut done = 0u32;
        let result = match started {
            Ok(()) => match GetOverlappedResult(h, &ov, &mut done, false) {
                Ok(()) => Io::Done(done),
                Err(_) => Io::Error,
            },
            Err(_) if GetLastError() == ERROR_IO_PENDING => {
                if WaitForSingleObject(event, timeout.as_millis() as u32) == WAIT_OBJECT_0 {
                    match GetOverlappedResult(h, &ov, &mut done, false) {
                        Ok(()) => Io::Done(done),
                        Err(_) => Io::Error,
                    }
                } else {
                    // ST-17 overlapped 取消：CancelIoEx 後先有界等待完成事件
                    // （1 秒），逾時記 log 診斷。之後仍必須以 wait=true 收尾：
                    // OVERLAPPED 與 caller buffer 都在 stack 上，I/O 可能還在
                    // 存取它們，提早返回是 UAF；取消後的完成保證由 OS 提供，
                    // 這裡的無界等待只剩 OS 不完成取消的病態情況。
                    let _ = CancelIoEx(h, Some(&ov));
                    if WaitForSingleObject(event, 1_000) != WAIT_OBJECT_0 {
                        zlog_always!(
                            "ipc：CancelIoEx 後 1 秒 I/O 仍未完成，繼續等待收尾（避免 UAF）"
                        );
                    }
                    match GetOverlappedResult(h, &ov, &mut done, true) {
                        Ok(()) => Io::Done(done),
                        Err(_) => Io::Timeout,
                    }
                }
            }
            Err(_) => Io::Error,
        };
        let _ = CloseHandle(event);
        result
    }
}

/// 在整體期限內寫完；單次逾時後只要對方還活著就重試同一個請求。
pub fn write_all_until(
    h: HANDLE,
    mut data: &[u8],
    deadline: Instant,
    peer_alive: &dyn Fn() -> bool,
) -> bool {
    while !data.is_empty() {
        let chunk = data;
        let Some(n) = ipc_retry::run(
            deadline,
            Duration::from_millis(IO_TIMEOUT_MS as u64),
            peer_alive,
            |wait| match overlapped(h, wait, |ov| unsafe {
                WriteFile(h, Some(chunk), None, Some(ov))
            }) {
                Io::Done(n) => Step::Done(n),
                Io::Timeout => Step::Timeout,
                Io::Error => Step::Failed,
            },
        ) else {
            return false;
        };
        if n == 0 {
            return false;
        }
        data = &data[n as usize..];
    }
    true
}

/// 在整體期限內讀滿，並回報逾時前已讀到的位元組數。
fn read_all_until_count(
    h: HANDLE,
    mut buf: &mut [u8],
    deadline: Instant,
    peer_alive: &dyn Fn() -> bool,
) -> (bool, usize) {
    let mut total = 0usize;
    while !buf.is_empty() {
        let chunk: &mut [u8] = buf;
        let Some(n) = ipc_retry::run(
            deadline,
            Duration::from_millis(IO_TIMEOUT_MS as u64),
            peer_alive,
            |wait| match overlapped(h, wait, |ov| unsafe {
                ReadFile(h, Some(chunk), None, Some(ov))
            }) {
                Io::Done(n) => Step::Done(n),
                Io::Timeout => Step::Timeout,
                Io::Error => Step::Failed,
            },
        ) else {
            return (false, total);
        };
        if n == 0 {
            return (false, total);
        }
        total += n as usize;
        buf = &mut buf[n as usize..];
    }
    (true, total)
}

#[cfg(test)]
mod engine_pointer_tests {
    use super::valid_engine_directory;

    #[test]
    fn only_direct_version_directories_are_accepted() {
        assert!(valid_engine_directory("versions/0.1.0-dev.18-abc"));
        for bad in [
            "../x",
            "versions/../x",
            "versions/a/b",
            "other/x",
            "versions\\x",
            "versions/",
            "versions/.",
            "versions/..",
            "versions",
        ] {
            assert!(!valid_engine_directory(bad), "{bad}");
        }
    }
}
