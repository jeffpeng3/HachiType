#![warn(clippy::undocumented_unsafe_blocks)]

//! 引擎行程的請求／回應迴圈。
//!
//! 這一層只處理協定與行程行為；組字與轉換全部交給 `ht_core::Session`。
//! 每次請求都回傳完整快照，wrapper 不需要自己保存狀態。
//!
//! 資料載入在 [`loader`]；`ht-cli` 共用同一份載入程式碼。
//!
//! T4 的並行模型：`Session` 本身不是 `Send`（核心的 `ja::live::Config` 與
//! `Controller` 含 `Rc`／`Box<dyn>` 測試注入點），所以 session 留在其所屬
//! worker thread 的 [`LocalState`]，永遠不跨 thread 移動。全行程共享的
//! [`Registry`] 只放 metadata 與一個 `SessionFactory`，兩者都是 `Send + Sync`。
//! 這樣既不需要改 ht-core，也讓 Mutex 臨界區完全避開 `engineDo` 的長計算。

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use ht_core::personal::{PersonalError, PersonalStore};
use ht_core::session::{Session, SessionConfig};
use ht_core::{Mode, Snapshot};
use ht_settings::keybinds::Chord;

pub mod config;
mod config_watch;
pub mod host;
pub mod loader;
mod personal_merge;
/// debug build 的 `Request::Host`／`Response::Host` 錄製器（`HT_TRACE_PATH`）。
/// **release 建置不編譯這個模組**，engine 也沒有錄製 hook。
#[cfg(debug_assertions)]
mod recorder;
pub mod supervise;
use ht_proto::message::ProtoError;
use ht_proto::{
    write_message, ErrorCode, FrameReader, HealthInfo, HostEvent, Request, RequestEnvelope,
    Response, ResponseEnvelope, MAX_LITERAL_BYTES, PROTOCOL_VERSION,
};

/// 回報給 wrapper 的引擎識別字串。
pub fn engine_label() -> String {
    format!("ht-engine {}", env!("CARGO_PKG_VERSION"))
}

/// 監督模式的 pipe 名稱；TIP 與引擎共用 `ht-transport` 的同一份解析。
///
/// `main` 的 `default_supervisor_socket()` 呼叫這個函式；解析警告不在這裡寫
/// log，而是帶回 [`crate::supervise::SupervisorConfig::pipe_warning`]，等
/// supervisor log 開檔後再補寫。
pub fn supervisor_pipe_name() -> ht_transport::ResolvedPipeName {
    ht_transport::resolve_pipe_name()
}

/// 用注入的輸入解析監督模式 pipe 名稱。
///
/// 正式路徑是 [`supervisor_pipe_name`]；跨 crate 測試用這個函式餵假的環境／
/// 機碼／SID，確認與 TIP 的正式入口得到同一個名稱。
#[doc(hidden)]
pub fn supervisor_pipe_name_from(
    inputs: &ht_transport::PipeNameInputs,
) -> ht_transport::ResolvedPipeName {
    ht_transport::resolve_pipe_name_from(inputs)
}

/// 一條連線的識別字。session 歸屬檢查以其為單位。
pub type ConnId = u64;

/// stdio 與直接使用 [`Engine::handle`] 的呼叫端所用的連線 id。
pub const DEFAULT_CONN: ConnId = 0;

/// 個人學習資料的預設檔名前綴；已發行的舊引擎用這個值。
pub const DEFAULT_PERSONAL_PREFIX: &str = "personal";

/// 監督者把管理權杖交給引擎子行程的環境變數。只在子行程環境出現，
/// 不寫進 argv（argv 對同使用者其他行程可見）。
pub const ADMIN_TOKEN_ENV: &str = "HT_ENGINE_ADMIN_TOKEN";

/// 同時連線數的預設上限。
///
/// 每條連線會佔一個 worker thread；沒有上限時本機行程可以靠大量連線耗盡
/// 執行緒與記憶體。超過上限的新連線直接關閉，既有連線不受影響。
pub const DEFAULT_MAX_CONNECTIONS: usize = 64;

/// 活動中週期寫回的間隔。避免打字途中崩潰遺失尚未 Close 的學習。
const PERSONAL_FLUSH_INTERVAL: Duration = Duration::from_secs(30);

/// 超過這個耗時就記一行慢請求；正常的按鍵不寫 log，避免洗版。
const SLOW_REQUEST: Duration = Duration::from_millis(200);

/// 最近一次慢請求的快照；health 用它讓 doctor 與 TSF log 不必翻引擎 log。
#[derive(Debug, Clone)]
struct SlowRequest {
    op: String,
    ms: u64,
    input_len: usize,
    at: SystemTime,
}

/// 中斷一條連線的回呼。drain／shutdown 時由 watcher 跨連線廣播。
///
/// Unix 端呼叫 `shutdown(fd, SHUT_RDWR)`，Windows 端呼叫 `CancelIoEx`，
/// 讓阻塞在 read／ConnectNamedPipe 的 worker 結束，不必引入 async runtime。
pub type DisconnectFn = Arc<dyn Fn() + Send + Sync>;

/// 建立 session 的工廠。在 worker thread 內呼叫，回傳的 `Session` 不跨 thread。
pub type SessionFactory = Arc<dyn Fn() -> Session + Send + Sync>;

/// drain watcher 的 polling 間隔。
const DRAIN_POLL: Duration = Duration::from_millis(50);

/// 每條 session 保留的請求數上限。
///
/// replay 只需要最近一段組字狀態；長時間連線不能讓 log 無限成長。
const SESSION_LOG_CAPACITY: usize = 4096;

/// 一條 session 的共享 metadata。真正的 `Session` 在持有它的 worker 裡。
#[derive(Debug, Clone)]
struct SessionMeta {
    owner: ConnId,
    composing: bool,
    last_active: Instant,
    /// 已處理過的請求。連線重開、generation 改變時供上層重播（replay 載體）；
    /// 超過 [`SESSION_LOG_CAPACITY`] 時丟掉最舊的請求。
    log: VecDeque<Request>,
}

/// 全行程共享的引擎狀態。Mutex 臨界區只有 metadata 讀寫與旗標切換，
/// 不含任何 `Session::press()`／`Session::commit()` 長計算。
pub struct Registry {
    next_session: u64,
    next_conn: u64,
    factory: SessionFactory,
    meta: HashMap<u64, SessionMeta>,
    /// 每條連線目前使用的 session id（不帶 id 的 key／toggle 走這裡）。
    current: HashMap<ConnId, u64>,
    /// 每條連線自己持有的 session id set；歸屬檢查用。
    owned: HashMap<ConnId, HashSet<u64>>,
    /// 同時連線數上限；`--max-connections` 設定。
    max_connections: usize,
    disconnects: HashMap<ConnId, DisconnectFn>,
    /// accept 迴圈手上空閒 pipe instance 的中斷回呼（Windows 用）。
    listener_disconnect: Option<DisconnectFn>,
    draining: bool,
    closing: bool,
    shutdown: bool,
    drain_done: bool,
    /// ResetPersonal 代次；worker 發現代次變化時重建自己的 session。
    personal_epoch: u64,
    /// 全行程唯一的個人學習資料。跨 session、跨連線共享同一份。
    personal_store: Arc<Mutex<PersonalStore>>,
    /// 啟動時是否成功從前綴對應的檔案讀回資料。Health 據此回報真實情形。
    personal_loaded: bool,
    /// 個人資料損壞且無法隔離（或格式較新）時拒絕寫入，避免覆蓋原檔。
    personal_write_blocked: bool,
    /// 外殼需要的額外能力旗標（中英切換鍵、簡繁即時切換…）。外殼只認
    /// `info[name] == "true"`，少了這些它會退回保守預設：左 Shift 不切換、
    /// 輸出簡體字按了沒反應。放在 Registry 才讓每條連線的 health 都看得到。
    extra_caps: BTreeMap<String, bool>,
    /// 新 session 的簡體輸出預設值；來自 `settings.json` 與轉換器是否可用。
    default_output_simplified: bool,
    /// 啟動時的開機模式（`english`／`zhuyin`）；外殼讀 health 的 `start_mode`。
    start_mode: Option<String>,
    /// 正在處理的請求數；drain 要等它與 composing 都歸零。
    active: usize,
    last_key: Option<Instant>,
    /// 最近一次超過 [`SLOW_REQUEST`] 的請求；跨連線共享，health 直接回報。
    last_slow: Option<SlowRequest>,
    /// 設定檔路徑；watcher 與 `ApplySettings` 都用它重讀。
    settings_path: Option<PathBuf>,
    /// 設定檔的平台代號。
    settings_goos: String,
    /// CLI 覆寫；熱重載時要一起重算生效設定。
    settings_overrides: config::Overrides,
    /// 最近一次成功套用的生效設定；`None` 表示這個引擎沒有設定來源。
    settings_effective: Option<config::EffectiveSettings>,
    /// 正規化 chord → action。
    settings_keymap: BTreeMap<Chord, &'static str>,
    /// action → 正規化 chord；協定 `bindings` 直接回這個。
    settings_bindings: BTreeMap<String, String>,
    /// 成功套用的次數。
    settings_revision: u64,
    /// 最近一次熱重載失敗的原因。
    settings_error: Option<String>,
    /// watcher 上次看到的設定檔戳記。
    settings_stamp: Option<config_watch::Stamp>,
    /// 破壞性 op 的管理權杖（監督者經環境變數給子行程）；`None` 時只靠
    /// 同 session 非低完整性的身分檢查。
    admin_token: Option<String>,
    /// 本行程身分，accept 時與對端比對（SEC-2）。
    own_identity: ht_transport::PeerIdentity,
}

impl Registry {
    fn new(factory: SessionFactory) -> Self {
        Self {
            next_session: 1,
            next_conn: 1,
            factory,
            meta: HashMap::new(),
            current: HashMap::new(),
            owned: HashMap::new(),
            max_connections: DEFAULT_MAX_CONNECTIONS,
            disconnects: HashMap::new(),
            listener_disconnect: None,
            draining: false,
            closing: false,
            shutdown: false,
            drain_done: false,
            personal_epoch: 0,
            personal_store: Arc::new(Mutex::new(PersonalStore::new())),
            personal_loaded: false,
            personal_write_blocked: false,
            extra_caps: BTreeMap::new(),
            default_output_simplified: false,
            start_mode: None,
            active: 0,
            last_key: None,
            last_slow: None,
            settings_path: None,
            settings_goos: config::platform_goos().to_string(),
            settings_overrides: config::Overrides::default(),
            settings_effective: None,
            settings_keymap: BTreeMap::new(),
            settings_bindings: BTreeMap::new(),
            settings_revision: 0,
            settings_error: None,
            settings_stamp: None,
            admin_token: std::env::var(ADMIN_TOKEN_ENV)
                .ok()
                .filter(|token| ht_transport::is_admin_token_format(token)),
            own_identity: ht_transport::current_identity(),
        }
    }

    fn broadcast_disconnects(&self) -> Vec<DisconnectFn> {
        let mut out: Vec<DisconnectFn> = self.disconnects.values().cloned().collect();
        if let Some(listener) = &self.listener_disconnect {
            out.push(Arc::clone(listener));
        }
        out
    }
}

/// 保護共享 metadata 的 Mutex lock。中毒時取回內部資料，避免一條 worker
/// panic 就拖垮全行程。
pub(crate) fn lock(registry: &Arc<Mutex<Registry>>) -> MutexGuard<'_, Registry> {
    registry.lock().unwrap_or_else(|err| err.into_inner())
}

/// 請求在處理期間持有；drop 時把 `Registry::active` 減一。
struct ActiveGuard(Arc<Mutex<Registry>>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let mut registry = lock(&self.0);
        registry.active = registry.active.saturating_sub(1);
    }
}

/// 只屬於一條 worker thread 的 session。永遠不跨 thread 移動。
struct LocalState {
    sessions: HashMap<u64, host::HostSession>,
    /// 各 session 建立時從共用 store 取得的快照。回寫時用來算增量，避免重複累加。
    personal_baseline: HashMap<u64, PersonalStore>,
    epoch: u64,
    /// 這個 worker 已套用的設定 revision。
    settings_revision: u64,
}

/// 可跨 thread 遞送的連線憑證。worker 在自己的 thread 呼叫 [`Connection::into_engine`]
/// 建立引擎視圖，因此 `Session` 從頭到尾都待在同一條 thread。
pub struct Connection {
    shared: Arc<Mutex<Registry>>,
    conn: ConnId,
    personal_dir: Option<PathBuf>,
    /// 個人資料檔名前綴，跟著連線進 worker。
    personal_prefix: String,
    /// 尚未交給 worker；drop 時要清掉 registry 裡的佔位。
    registered: bool,
    /// 對端身分（Windows pipe accept 時取得）；`None` 是受信任本機傳輸。
    peer: Option<ht_transport::PeerIdentity>,
}

impl Connection {
    /// 在 worker thread 內建立這條連線的引擎視圖。
    pub fn into_engine(mut self) -> Engine {
        let epoch = lock(&self.shared).personal_epoch;
        let engine = Engine {
            local: LocalState {
                sessions: HashMap::new(),
                personal_baseline: HashMap::new(),
                epoch,
                settings_revision: 0,
            },
            shared: Arc::clone(&self.shared),
            conn: self.conn,
            hello: false,
            close_connection: false,
            personal_dir: self.personal_dir.clone(),
            personal_prefix: self.personal_prefix.clone(),
            last_personal_flush: Instant::now(),
            peer: self.peer.clone(),
            #[cfg(debug_assertions)]
            recorder: recorder::EngineRecorder::new(),
        };
        // 交棒成功；之後由 Engine::finish_connection 負責清理。
        self.registered = false;
        engine
    }

    /// 設定對端身分；worker 的授權檢查以此為準。
    pub fn set_peer_identity(&mut self, peer: ht_transport::PeerIdentity) {
        self.peer = Some(peer);
    }

    /// 註冊這條連線的中斷回呼；drain／shutdown 時呼叫。
    pub fn set_disconnect(&self, disconnect: DisconnectFn) {
        lock(&self.shared).disconnects.insert(self.conn, disconnect);
    }
}

impl Drop for Connection {
    /// worker 來不及接手就 drop（例如 thread spawn 失敗）時，釋放連線名額
    /// 與中斷回呼，避免 --max-connections 被殭屍連線永久佔用。
    fn drop(&mut self) {
        if !self.registered {
            return;
        }
        let mut registry = lock(&self.shared);
        registry.owned.remove(&self.conn);
        registry.disconnects.remove(&self.conn);
    }
}

/// 把損壞的個人資料改名隔離備份，回傳備份路徑；不覆蓋既有備份。
fn quarantine_personal(path: &std::path::Path) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("personal.json");
    for seq in 0..100u32 {
        let backup = path.with_file_name(format!("{name}.corrupt-{}-{seq}", std::process::id()));
        if backup.exists() {
            continue;
        }
        std::fs::rename(path, &backup)?;
        return Ok(backup);
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "隔離備份檔名用盡",
    ))
}

/// 協定引擎。組字狀態全部在 worker 自己持有的 [`Session`] 裡。
pub struct Engine {
    local: LocalState,
    shared: Arc<Mutex<Registry>>,
    conn: ConnId,
    hello: bool,
    close_connection: bool,
    /// 個人資料存檔目錄；`None`（stdio／測試）時不存檔。
    personal_dir: Option<PathBuf>,
    /// 個人資料檔名前綴；平行建置用不同前綴避免新舊互寫。
    personal_prefix: String,
    /// 上次把 session 增量寫回共用的時間；用來做活動中的週期存檔。
    last_personal_flush: Instant,
    /// 對端身分；`None` 是受信任本機傳輸（stdio／unix／測試）。
    peer: Option<ht_transport::PeerIdentity>,
    /// debug build 的 host 事件錄製器（`HT_TRACE_PATH`）；未設定時不做事。
    #[cfg(debug_assertions)]
    recorder: recorder::EngineRecorder,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

/// `with_current` 要留下的痕跡：`last_key` 與 replay log 的分類。
///
/// 所有請求都從同一個入口進來，由這裡決定要不要算一次使用者輸入、要不要
/// 寫進重連用的 log；各分支不再自己更新。
enum Record {
    /// 查詢／設定類：不更新 `last_key`，也不進 replay log。
    Nothing,
    /// 使用者輸入，但不進 replay log（Alt 交給外殼處理）。
    Input,
    /// 寫進 replay log；`last_key` 由請求類別（key／literal）決定。
    Request(Request),
}

impl Engine {
    /// 建立一個尚未握手、沒有額外資料的引擎。
    pub fn new() -> Self {
        Self::with_factory(Arc::new(|| Session::new(SessionConfig::default())), None)
    }

    /// 用 session 工廠建立引擎；工廠會在每個 worker thread 內呼叫。
    pub fn with_factory(factory: SessionFactory, personal_dir: Option<PathBuf>) -> Self {
        Self::with_factory_personal(
            factory,
            personal_dir,
            Arc::new(Mutex::new(PersonalStore::new())),
        )
    }

    /// 與 [`Engine::with_factory`] 相同，但共用呼叫端提供的個人學習資料。
    ///
    /// 主要給需要事先把初始資料放進共用的嵌入端使用；一般行程用
    /// [`Engine::load_personal`] 從檔案讀回即可。
    pub fn with_factory_personal(
        factory: SessionFactory,
        personal_dir: Option<PathBuf>,
        personal_store: Arc<Mutex<PersonalStore>>,
    ) -> Self {
        let mut registry = Registry::new(factory);
        registry.personal_store = personal_store;
        let shared = Arc::new(Mutex::new(registry));
        shared
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .owned
            .entry(DEFAULT_CONN)
            .or_default();
        Self {
            local: LocalState {
                sessions: HashMap::new(),
                personal_baseline: HashMap::new(),
                epoch: 0,
                settings_revision: 0,
            },
            shared,
            conn: DEFAULT_CONN,
            hello: false,
            close_connection: false,
            personal_dir,
            personal_prefix: DEFAULT_PERSONAL_PREFIX.to_string(),
            last_personal_flush: Instant::now(),
            peer: None,
            #[cfg(debug_assertions)]
            recorder: recorder::EngineRecorder::new(),
        }
    }

    /// 設定個人資料檔名前綴；不改變資料根目錄，只改檔名。
    ///
    /// 預設是 `"personal"`（`personal.json`），自訂前綴存成 `<prefix>.json`。
    /// 必須在 `accept()` 或 `load_personal()` 之前呼叫。
    pub fn set_personal_prefix(&mut self, prefix: impl Into<String>) {
        self.personal_prefix = prefix.into();
    }

    /// 個人資料的完整檔名；由前綴決定。
    fn personal_path(&self) -> Option<PathBuf> {
        self.personal_dir
            .as_ref()
            .map(|dir| dir.join(format!("{}.json", self.personal_prefix)))
    }

    /// 啟動時讀回共用個人資料。檔案不存在或損壞時使用空白基準，不阻礙啟動。
    ///
    /// 讀檔只看目前前綴對應的單一檔案（預設 `personal.json`），舊版 per-session
    /// 檔（`personal-<id>.json`）不碰。全新安裝，檔案不存在就用空白基準。
    pub fn load_personal(&mut self) {
        let Some(path) = self.personal_path() else {
            return;
        };
        match PersonalStore::load(&path) {
            Ok(store) => {
                let shared = Arc::clone(&self.shared);
                let mut registry = lock(&shared);
                *registry
                    .personal_store
                    .lock()
                    .unwrap_or_else(|err| err.into_inner()) = store;
                registry.personal_loaded = true;
                log::info!("讀回個人資料：{}", path.display());
            }
            Err(PersonalError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
                log::info!("個人資料檔不存在，使用空白基準：{}", path.display());
            }
            Err(err @ PersonalError::NewerFormat { .. }) => {
                // 新版格式：原檔保留不動，本版拒寫，免得降版覆蓋新版資料。
                lock(&self.shared).personal_write_blocked = true;
                log::warn!("個人資料格式較新，拒絕寫入：{}：{err}", path.display());
            }
            Err(err) => {
                // SEC-4：損壞檔先隔離備份（改名保留），成功才允許寫新檔；
                // 隔離失敗就拒寫，絕不直接覆蓋損壞原檔。
                match quarantine_personal(&path) {
                    Ok(backup) => {
                        log::warn!(
                            "個人資料損壞，已隔離備份 {}（原檔 {}：{err}），使用空白基準",
                            backup.display(),
                            path.display()
                        );
                    }
                    Err(qerr) => {
                        lock(&self.shared).personal_write_blocked = true;
                        log::warn!(
                            "個人資料損壞且隔離失敗，拒絕寫入：{}：{err}；隔離錯誤：{qerr}",
                            path.display()
                        );
                    }
                }
            }
        }
    }

    /// 共用個人資料的快照；診斷與測試用。
    pub fn personal_store(&self) -> PersonalStore {
        let registry = lock(&self.shared);
        let copied = registry
            .personal_store
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone();
        copied
    }

    /// 用指定的工作階段建立引擎；session 裝在預設連線上，id 為 1。
    pub fn with_session(session: Session) -> Self {
        let mut engine = Self::new();
        {
            let mut registry = lock(&engine.shared);
            let id = registry.next_session;
            registry.next_session += 1;
            registry.owned.entry(DEFAULT_CONN).or_default().insert(id);
            registry.current.insert(DEFAULT_CONN, id);
            registry.meta.insert(
                id,
                SessionMeta {
                    owner: DEFAULT_CONN,
                    composing: false,
                    last_active: Instant::now(),
                    log: VecDeque::new(),
                },
            );
        }
        let baseline = session.personal().clone();
        let config = host::HostConfig::from_session(&session);
        engine
            .local
            .sessions
            .insert(1, host::HostSession::new(session, config));
        engine.local.personal_baseline.insert(1, baseline);
        engine
    }

    /// 為一條新 accept 的連線建立憑證，共享同一份 registry。
    ///
    /// 連線數已達上限時回 `None`，呼叫端應直接關閉新連線。`conn 0` 是
    /// stdio／測試用的內建連線，不計入上限。
    pub fn try_accept(&self) -> Option<Connection> {
        let conn = {
            let mut registry = lock(&self.shared);
            let active = registry.owned.len().saturating_sub(1);
            if active >= registry.max_connections {
                log::warn!("連線數已達上限 {}，關閉新連線", registry.max_connections);
                return None;
            }
            let conn = registry.next_conn;
            registry.next_conn += 1;
            registry.owned.insert(conn, HashSet::new());
            conn
        };
        Some(Connection {
            shared: Arc::clone(&self.shared),
            conn,
            personal_dir: self.personal_dir.clone(),
            personal_prefix: self.personal_prefix.clone(),
            registered: true,
            peer: None,
        })
    }

    /// [`Self::try_accept`] 的測試用版本；達上限時 panic。
    pub fn accept(&self) -> Connection {
        self.try_accept().expect("連線數超過測試預期")
    }

    /// 設定同時連線數上限；必須大於 0。
    pub fn set_max_connections(&mut self, max: usize) {
        lock(&self.shared).max_connections = max.max(1);
    }

    /// 設定破壞性 op 的管理權杖（測試與嵌入端用；正式路徑由監督者經
    /// [`ADMIN_TOKEN_ENV`] 給子行程）。格式不對的權杖視同未設定。
    pub fn set_admin_token(&mut self, token: Option<String>) {
        lock(&self.shared).admin_token =
            token.filter(|token| ht_transport::is_admin_token_format(token));
    }

    /// 設定這條連線的對端身分（測試用；正式路徑由 pipe listener 在
    /// accept 時經 [`Connection::set_peer_identity`] 設定）。
    pub fn set_peer_identity(&mut self, peer: ht_transport::PeerIdentity) {
        self.peer = Some(peer);
    }

    /// 這條連線已註冊的中斷回呼（watchdog 中斷逾期限連線用）。
    fn connection_disconnect(&self) -> Option<DisconnectFn> {
        lock(&self.shared).disconnects.get(&self.conn).cloned()
    }

    /// 本行程身分；pipe listener accept 時比對對端用。
    pub fn own_identity(&self) -> ht_transport::PeerIdentity {
        lock(&self.shared).own_identity.clone()
    }

    /// 註冊 accept 迴圈空閒 pipe instance 的中斷回呼（Windows 用）。
    pub fn set_listener_disconnect(&self, disconnect: DisconnectFn) {
        lock(&self.shared).listener_disconnect = Some(disconnect);
    }

    /// 空閒 pipe 已連上使用者，清掉中斷回呼，避免誤砍 worker 的 I/O。
    pub fn clear_listener_disconnect(&self) {
        lock(&self.shared).listener_disconnect = None;
    }

    /// 連線結束：把這條連線所有 session 的學習合併回共用 store 並存檔。
    pub fn finish_connection(&mut self) {
        let ids: Vec<u64> = {
            let mut registry = lock(&self.shared);
            registry
                .owned
                .remove(&self.conn)
                .map(|set| set.into_iter().collect())
                .unwrap_or_default()
        };
        for id in ids {
            self.flush_session(id);
            self.local.sessions.remove(&id);
            self.local.personal_baseline.remove(&id);
            let mut registry = lock(&self.shared);
            registry.current.remove(&self.conn);
            registry.meta.remove(&id);
        }
        lock(&self.shared).disconnects.remove(&self.conn);
        self.save_global();
        self.close_connection = true;
    }

    /// 目前的組字字串；沒有 session 時回空字串。
    pub fn composition(&self) -> String {
        let id = lock(&self.shared).current.get(&self.conn).copied();
        match id.and_then(|id| self.local.sessions.get(&id)) {
            Some(session) => session.preedit(),
            None => String::new(),
        }
    }

    /// 目前 session 的輸入模式；沒有 session 時回 `Mixed`。
    ///
    /// 核心只剩 `Mode::Mixed`，所以這個查詢目前恆為 `Mixed`；中英切換由外殼
    /// 保存。保留它是為了既有 API，Stage E 會隨 `Mode` 一起移除。
    pub fn mode(&self) -> Mode {
        let id = lock(&self.shared).current.get(&self.conn).copied();
        match id.and_then(|id| self.local.sessions.get(&id)) {
            Some(session) => session.mode(),
            None => Mode::Mixed,
        }
    }

    /// 目前連線持有的 session id；診斷與 replay 用。
    pub fn session_ids(&self) -> Vec<u64> {
        let registry = lock(&self.shared);
        registry
            .owned
            .get(&self.conn)
            .map(|set| set.iter().copied().collect())
            .unwrap_or_default()
    }

    /// 讀取一個 session 的請求 log（replay 載體）；別條連線讀不到。
    pub fn session_log(&self, session: u64) -> Vec<Request> {
        let registry = lock(&self.shared);
        match registry.meta.get(&session) {
            Some(meta) if meta.owner == self.conn => meta.log.iter().cloned().collect(),
            _ => Vec::new(),
        }
    }

    /// 把來源 session 的 log 重播到同連線的另一個 session，回傳每個請求的回應。
    ///
    /// 重播是跨連線搬移組字狀態：直接從 registry 拿 log，不走 [`Self::session_log`]
    /// 的連線歸屬檢查。歸屬檢查只擋外部讀取，不擋引擎自己把 log 放進新 session。
    pub fn replay_into(&mut self, from: u64, to: u64) -> Vec<Response> {
        let log: Vec<Request> = {
            let registry = lock(&self.shared);
            registry
                .meta
                .get(&from)
                .map(|meta| meta.log.iter().cloned().collect())
                .unwrap_or_default()
        };
        let keymap = lock(&self.shared).settings_keymap.clone();
        log.into_iter()
            .map(|request| {
                let logged = request.clone();
                // 快捷鍵先查 keymap：命中就由引擎執行 action，與 live 共用
                // 同一個入口；沒命中才交給 `apply` 處理按鍵。
                let action = match &logged {
                    Request::Key { key } => config_watch::chord_of_key(key)
                        .and_then(|chord| keymap.get(&chord).copied()),
                    _ => None,
                };
                // Host／Toggle 由 HostSession 自己維護 presented（blocked 欄位
                // 是空畫面）；重播後不得用核心快照回寫，否則 Probe／Select 會
                // 在密碼欄位露出引擎端保留的組字。舊 Request op 仍要同步，
                // 讓後續 Host 事件看到正確畫面。
                let sync_presented = !matches!(&request, Request::Host { .. } | Request::Toggle);
                self.apply_to_session(to, Some(request), sync_presented, |session| match action {
                    Some(action) => apply_keymap(session.core_mut(), action, Apply::replay()),
                    None => match logged {
                        Request::Host { event } => replay_host(session, event),
                        Request::Toggle => {
                            session.toggle();
                            Response::Acknowledged { session: 0 }
                        }
                        other => apply(session.core_mut(), other, Apply::replay()),
                    },
                })
            })
            .collect()
    }

    /// 這一條連線是否該收掉（版本不符、`Shutdown`、drain 完成）。
    pub fn is_closing(&self) -> bool {
        self.close_connection || lock(&self.shared).closing
    }

    /// 是否收到 `Shutdown`，整個行程要結束。
    pub fn is_shutdown(&self) -> bool {
        lock(&self.shared).shutdown
    }

    /// drain 是否已完成存檔並斷開所有連線；accept 迴圈據此結束。
    pub fn is_drain_done(&self) -> bool {
        lock(&self.shared).drain_done
    }

    /// 這條連線目前的 session id；還沒握手時為 0。慢請求 log 用。
    pub fn current_session(&self) -> u64 {
        lock(&self.shared)
            .current
            .get(&self.conn)
            .copied()
            .unwrap_or(0)
    }

    /// 記下最近一次慢請求：寫一行 log，並放進共用的 health 快照。
    fn note_slow_request(&self, op: &str, elapsed: Duration, input_len: usize) {
        let slow = SlowRequest {
            op: op.to_string(),
            ms: elapsed.as_millis() as u64,
            input_len,
            at: SystemTime::now(),
        };
        log::warn!(
            "慢請求 op={} session={} 耗時={}ms 輸入長度={} 時間={:?}",
            slow.op,
            self.current_session(),
            slow.ms,
            slow.input_len,
            slow.at
        );
        lock(&self.shared).last_slow = Some(slow);
    }

    /// 清除單一連線的握手狀態並重置它目前的 session。
    ///
    /// `Shutdown` 是全行程旗標，不會被清掉；`closing` 只是「這條連線要收掉」的
    /// 旗標，重置後這條連線重新可握手，所以一併清掉。
    pub fn reset_session(&mut self) {
        self.hello = false;
        lock(&self.shared).closing = false;
        let id = lock(&self.shared).current.get(&self.conn).copied();
        if let Some(id) = id {
            if let Some(session) = self.local.sessions.get_mut(&id) {
                session.core_mut().reset();
                session.sync_presented();
            }
            let mut registry = lock(&self.shared);
            if let Some(meta) = registry.meta.get_mut(&id) {
                meta.log.clear();
                meta.composing = false;
            }
        }
        self.close_connection = false;
    }

    /// 處理一個請求。任何請求都會得到一個回應。
    pub fn handle(&mut self, request: Request) -> Response {
        self.handle_with_token(request, None)
    }

    /// 同 [`Self::handle`]，另外帶破壞性 op 的管理權杖（envelope 欄位）。
    pub fn handle_with_token(&mut self, request: Request, admin_token: Option<&str>) -> Response {
        self.sync_epoch();
        self.sync_settings();
        if self.last_personal_flush.elapsed() >= PERSONAL_FLUSH_INTERVAL {
            self.last_personal_flush = Instant::now();
            self.flush_all();
        }
        // 未握手只能做 hello／ping／health／unknown。其他 op（含會清學習資料
        // 與關引擎的破壞性操作）一律在同一個地方擋掉；哪些 op 例外由
        // `Request::requires_hello` 單獨維護，不要在各分支重複一套規則。
        if !self.hello && request.requires_hello() {
            let op = request_op(&request);
            return not_handshaked(&op);
        }
        // SEC-2：對端身分授權。Windows pipe 連線在 accept 時已驗過一次，
        // 這裡再依 op 分級驗：輸入只要求同使用者同 session（AppContainer
        // 可輸入），破壞性 op 額外要求非低完整性或管理權杖。受信任本機
        // 傳輸（peer=None）直接放行。
        if let Some(peer) = self.peer.as_ref() {
            let (own, expected_token) = {
                let registry = lock(&self.shared);
                (registry.own_identity.clone(), registry.admin_token.clone())
            };
            let has_token =
                ht_transport::admin_token_matches(admin_token, expected_token.as_deref());
            if let Err(reason) =
                ht_transport::authorize(self.peer.as_ref(), &own, op_class(&request), has_token)
            {
                log::warn!(
                    "拒絕未授權請求 op={} pid={:?} image={:?} 原因={}",
                    request_op(&request),
                    peer.pid,
                    peer.image_name(),
                    reason.describe()
                );
                return Response::error(ErrorCode::Ownership, "未授權的操作");
            }
        }

        match request {
            Request::Hello { protocol, client } => {
                if protocol != PROTOCOL_VERSION {
                    self.close_connection = true;
                    return Response::error(
                        ErrorCode::VersionMismatch,
                        format!("協定版本不符：客戶端 {protocol}，引擎 {PROTOCOL_VERSION}"),
                    );
                }
                self.hello = true;
                self.open_session();
                log::info!("客戶端 {} 完成握手（協定 {protocol}）", client);
                // 把實際配置的 id 回給 adapter；它記住後用在同一連線的 Close。
                let (session, bindings) = {
                    let registry = lock(&self.shared);
                    (
                        registry.current.get(&self.conn).copied().unwrap_or(0),
                        registry.settings_bindings.clone(),
                    )
                };
                Response::Ready {
                    protocol: PROTOCOL_VERSION,
                    engine: engine_label(),
                    session,
                    bindings,
                }
            }
            Request::Host { event } => {
                // 新協定：原始 host 事件交給這條 session 的 HostSession（與舊
                // Request op 共用同一個核心 Session，不另存第二份會漂移的狀態）。
                // Probe 不改狀態、不進 replay log；其餘事件照舊 op 的規則寫進
                // log，重連時才能在 HostSession 上重建同一段組字。
                let record = match event {
                    HostEvent::Probe(_) => Record::Nothing,
                    _ => Record::Request(Request::Host { event }),
                };
                let response = self.with_current_host(record, |host| {
                    let frame = host.handle(event);
                    Response::Host {
                        frame: Box::new(frame.into_host_frame()),
                    }
                });
                // debug build 的錄製器：只有 `Response::Host`（真的進了 host
                // frontend）才記；握手前被擋掉的錯誤回應沒有 frame，不錄。
                #[cfg(debug_assertions)]
                if let Response::Host { frame } = &response {
                    self.note_host_event(event, frame);
                }
                response
            }
            Request::Toggle => self.with_current_host(Record::Request(Request::Toggle), |host| {
                // 舊 wrapper 的 toggle：委派到同一個 HostSession 切換中英。
                host.toggle().state
            }),
            Request::Key { key } => {
                // 快捷鍵先查 keymap：命中就由引擎執行 action，外殼只負責轉發。
                if key.ctrl || key.alt || key.shift {
                    let action = config_watch::chord_of_key(&key)
                        .and_then(|chord| lock(&self.shared).settings_keymap.get(&chord).copied());
                    if let Some(action) = action {
                        return self
                            .with_current(Record::Request(Request::Key { key }), |session| {
                                apply_keymap(session.core_mut(), action, Apply::live())
                            });
                    }
                }
                // Alt 組合鍵是新的快捷鍵空間；沒命中就明確說沒處理，讓外殼放行。
                // 不要先 press：Ctrl+Alt+, 之類的組合若還有 Ctrl 標點副作用，
                // 會變成「引擎沒處理」但字元已插入，與放行語意矛盾。
                if key.alt {
                    return self.with_current(Record::Input, |session| {
                        // Alt 是外殼的快捷鍵空間；即使沒命中也不進 `press()`，
                        // 日文 lane grace 不能跨過這個非羅馬字事件。
                        let session = session.core_mut();
                        session.clear_ja_lane_grace();
                        applied_state_with_handled(session.snapshot(), false, Apply::live())
                    });
                }
                self.with_current(Record::Request(Request::Key { key }), |session| {
                    apply(session.core_mut(), Request::Key { key }, Apply::live())
                })
            }
            Request::Literal { text, session: _ } => {
                if let Some(response) = check_len("literal", text.len(), MAX_LITERAL_BYTES) {
                    return response;
                }
                self.with_current(
                    Record::Request(Request::Literal {
                        text: text.clone(),
                        session: 0,
                    }),
                    |session| {
                        apply(
                            session.core_mut(),
                            Request::Literal { text, session: 0 },
                            Apply::live(),
                        )
                    },
                )
            }
            Request::Idle { session: id } => {
                self.with_current(Record::Request(Request::Idle { session: id }), |session| {
                    apply(
                        session.core_mut(),
                        Request::Idle { session: id },
                        Apply::live(),
                    )
                })
            }
            Request::Snapshot => self.with_current(Record::Nothing, |session| {
                apply(session.core_mut(), Request::Snapshot, Apply::live())
            }),
            Request::Commit => self.with_current(Record::Request(Request::Commit), |session| {
                apply(session.core_mut(), Request::Commit, Apply::live())
            }),
            Request::Select { index } => self
                .with_current(Record::Request(Request::Select { index }), |session| {
                    apply(session.core_mut(), Request::Select { index }, Apply::live())
                }),
            Request::OutputSimplified { on } => self.with_current(
                Record::Request(Request::OutputSimplified { on }),
                |session| {
                    apply(
                        session.core_mut(),
                        Request::OutputSimplified { on },
                        Apply::live(),
                    )
                },
            ),
            Request::Close { session } => self.close_session(session),
            Request::Ping => Response::Acknowledged { session: 0 },
            Request::Health => Response::Health {
                info: self.health(),
            },
            Request::ApplySettings { settings } => {
                log::info!("收到 {} 項設定；立即從設定檔重讀並套用", settings.len());
                if let Err(err) = self.reload_settings() {
                    log::warn!("套用設定失敗：{err}");
                }
                Response::Health {
                    info: self.health(),
                }
            }
            Request::Drain => {
                self.flush_all();
                self.begin_drain();
                Response::Health {
                    info: self.health(),
                }
            }
            Request::ResetPersonal => {
                {
                    let mut registry = lock(&self.shared);
                    registry.personal_epoch += 1;
                }
                self.sync_epoch();
                Response::Acknowledged { session: 0 }
            }
            Request::Shutdown => {
                self.flush_all();
                self.begin_shutdown();
                // 關閉時回空快照：保留 rows／columns，不帶組字與候選。
                // 完整 snapshot 在候選多時可達 19KB，pipe 只有 8KB 時會讓
                // 不讀回應的關閉端死鎖（見 idle_keep_data 的 shutdown()）。
                self.with_current(Record::Nothing, |session| {
                    let current = session.core().snapshot();
                    state(ht_core::Snapshot {
                        rows: current.rows,
                        columns: current.columns,
                        ..ht_core::Snapshot::from_preedit("")
                    })
                })
            }
            Request::Unknown => Response::error(ErrorCode::UnknownOp, "未知的操作"),
            // 0c 的 vocab 等 op 在 T6 接手前回明確的「不支援」，讓 adapter
            // 能區分協定不認識與引擎尚未實作。
            other => Response::error(ErrorCode::Unsupported, format!("ht 尚未支援 {other:?}")),
        }
    }

    /// debug 錄製器：把這一則 `Request::Host { event }` 與回傳的 `HostFrame`
    /// 寫進 trace JSONL（`HT_TRACE_PATH`）。未設定環境變數時只做一個 bool 檢查，
    /// 不開檔、不鎖 registry 讀設定。
    #[cfg(debug_assertions)]
    fn note_host_event(&mut self, event: HostEvent, frame: &ht_proto::HostFrame) {
        if !self.recorder.enabled() {
            return;
        }
        let session = self.current_session();
        let settings = {
            let registry = lock(&self.shared);
            match registry.settings_effective.as_ref() {
                Some(effective) => recorder::HeaderSettings {
                    neural: Some(effective.neural),
                    learning: effective.learning,
                },
                None => recorder::HeaderSettings::default(),
            }
        };
        self.recorder.record_host(session, event, frame, settings);
    }

    /// 為這條連線開一個 session；已有 current session 時直接沿用。
    ///
    /// id 從 1 開始，並由 [`Request::Hello`] 的 Ready 回給 adapter。第一條連線
    /// 拿到 1（與舊引擎相容），第二條以後拿到 2、3…；adapter 記住自己的 id 後
    /// 用在同一連線的 Close。key／toggle／commit 請求不帶 id，一律走 current。
    fn open_session(&mut self) {
        let mut registry = lock(&self.shared);
        if let Some(id) = registry.current.get(&self.conn).copied() {
            if registry
                .meta
                .get(&id)
                .is_some_and(|meta| meta.owner == self.conn)
            {
                return;
            }
        }
        let id = registry.next_session;
        registry.next_session += 1;
        let seed = registry
            .personal_store
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone();
        let mut session = (registry.factory)();
        session.set_personal_store(seed.clone());
        session.set_output_simplified(registry.default_output_simplified);
        let host_config = match registry.settings_effective.clone() {
            Some(effective) => {
                let config = config::session_config(session.config_snapshot(), &effective);
                session.apply_config(config);
                host::HostConfig::from_effective(&effective)
            }
            None => host::HostConfig::from_session_config(&session.config_snapshot()),
        };
        self.local.personal_baseline.insert(id, seed);
        self.local
            .sessions
            .insert(id, host::HostSession::new(session, host_config));
        registry.owned.entry(self.conn).or_default().insert(id);
        registry.current.insert(self.conn, id);
        registry.meta.insert(
            id,
            SessionMeta {
                owner: self.conn,
                composing: false,
                last_active: Instant::now(),
                log: VecDeque::new(),
            },
        );
    }

    /// 關閉一個 session；別條連線的 id 回 error（0c `server.go:322-324`）。
    fn close_session(&mut self, session: u64) -> Response {
        {
            let registry = lock(&self.shared);
            let Some(meta) = registry.meta.get(&session) else {
                return ownership_error();
            };
            if meta.owner != self.conn {
                return ownership_error();
            }
        }
        self.flush_session(session);
        self.local.sessions.remove(&session);
        self.local.personal_baseline.remove(&session);
        {
            let mut registry = lock(&self.shared);
            registry.meta.remove(&session);
            if let Some(owned) = registry.owned.get_mut(&self.conn) {
                owned.remove(&session);
            }
            if registry.current.get(&self.conn) == Some(&session) {
                registry.current.remove(&self.conn);
            }
        }
        self.save_global();
        Response::Acknowledged { session }
    }

    /// 對這條連線目前的 session 套用 `f`。不持任何共享 Mutex 計算。
    ///
    /// `last_key` 與 replay log 只由 `record` 決定，呼叫端不自行更新。
    fn with_current<F>(&mut self, record: Record, f: F) -> Response
    where
        F: FnOnce(&mut host::HostSession) -> Response,
    {
        self.with_current_inner(record, true, f)
    }

    /// 新 host 事件的入口：`HostSession` 自己維護 `presented`（例如被擋下的
    /// 欄位畫面是空的），結束後不得用核心快照回寫，否則 fail-closed 畫面會被
    /// 下一次請求的同步覆蓋。
    fn with_current_host<F>(&mut self, record: Record, f: F) -> Response
    where
        F: FnOnce(&mut host::HostSession) -> Response,
    {
        self.with_current_inner(record, false, f)
    }

    fn with_current_inner<F>(&mut self, record: Record, sync_presented: bool, f: F) -> Response
    where
        F: FnOnce(&mut host::HostSession) -> Response,
    {
        let id = match lock(&self.shared).current.get(&self.conn).copied() {
            Some(id) => id,
            None => return not_handshaked("current"),
        };
        let request = match record {
            Record::Nothing => None,
            Record::Input => {
                lock(&self.shared).last_key = Some(Instant::now());
                None
            }
            Record::Request(request) => {
                if is_user_input(&request) {
                    lock(&self.shared).last_key = Some(Instant::now());
                }
                Some(request)
            }
        };
        self.apply_to_session(id, request, sync_presented, f)
    }

    /// 對指定 session 套用 `f`；shared Mutex 只做歸屬檢查、active 加減與 metadata 更新。
    fn apply_to_session<F>(
        &mut self,
        id: u64,
        request: Option<Request>,
        sync_presented: bool,
        f: F,
    ) -> Response
    where
        F: FnOnce(&mut host::HostSession) -> Response,
    {
        {
            let registry = lock(&self.shared);
            if !registry
                .meta
                .get(&id)
                .is_some_and(|meta| meta.owner == self.conn)
            {
                return ownership_error();
            }
        }
        {
            let mut registry = lock(&self.shared);
            registry.active += 1;
        }
        let _active = ActiveGuard(Arc::clone(&self.shared));
        let Some(session) = self.local.sessions.get_mut(&id) else {
            return ownership_error();
        };
        if let Some(request) = request {
            let mut registry = lock(&self.shared);
            let log = &mut registry.meta.get_mut(&id).expect("歸屬檢查已通過").log;
            if log.len() == SESSION_LOG_CAPACITY {
                log.pop_front();
            }
            log.push_back(request);
        }
        // State 要帶這條 session 目前的字形開關；引擎是唯一權威，外殼不必
        // 再從 health 猜。其他回應由 `with_output_simplified` 原樣返回。
        let response = f(session).with_output_simplified(session.output_simplified());
        // 舊 Request op 直接動核心 Session；把 HostSession 的 presented 對齊，
        // 避免同一個 session 之後走 Host 事件時看到過期畫面。Host 事件自己
        // 維護 presented，不走這裡（被擋下欄位的空畫面不能被核心快照蓋回去）。
        if sync_presented {
            session.sync_presented();
        }
        let composing = !session.preedit().is_empty();
        {
            let mut registry = lock(&self.shared);
            if let Some(meta) = registry.meta.get_mut(&id) {
                meta.composing = composing;
                meta.last_active = Instant::now();
            }
        }
        response
    }

    /// 發現 personal epoch 改變時，清空共用資料，並用 factory 重建自己的 session。
    fn sync_epoch(&mut self) {
        let (epoch, factory, effective, default_simplified) = {
            let registry = lock(&self.shared);
            (
                registry.personal_epoch,
                Arc::clone(&registry.factory),
                registry.settings_effective.clone(),
                registry.default_output_simplified,
            )
        };
        if epoch == self.local.epoch {
            return;
        }
        self.local.epoch = epoch;
        {
            let mut registry = lock(&self.shared);
            *registry
                .personal_store
                .lock()
                .unwrap_or_else(|err| err.into_inner()) = PersonalStore::new();
            registry.personal_loaded = false;
        }
        let ids: Vec<u64> = self.local.sessions.keys().copied().collect();
        for id in ids {
            let mut session = factory();
            // factory 綁的是啟動時設定；重建後要再套一次最新設定，
            // 否則 ja_only／primary_language／rules 會退回預設。
            session.set_output_simplified(default_simplified);
            let host_config = match &effective {
                Some(effective) => {
                    let config = config::session_config(session.config_snapshot(), effective);
                    session.apply_config(config);
                    host::HostConfig::from_effective(effective)
                }
                None => host::HostConfig::from_session_config(&session.config_snapshot()),
            };
            self.local
                .sessions
                .insert(id, host::HostSession::new(session, host_config));
            self.local
                .personal_baseline
                .insert(id, PersonalStore::new());
            let mut registry = lock(&self.shared);
            if let Some(meta) = registry.meta.get_mut(&id) {
                meta.log.clear();
                meta.composing = false;
            }
        }
        self.save_global();
    }

    /// 補上外殼需要的能力旗標；`main` 依生效設定呼叫一次。
    ///
    /// 寫進共用的 Registry，所有連線的 Health 都看得到。
    pub fn set_extra_caps(&mut self, caps: BTreeMap<String, bool>) {
        lock(&self.shared).extra_caps = caps;
    }

    /// 安裝啟動時的設定與熱重載來源。
    ///
    /// `base` 保留資料依賴（詞典、模型），熱重載只換由設定檔決定的欄位。
    pub fn set_settings(
        &mut self,
        effective: config::EffectiveSettings,
        path: Option<PathBuf>,
        goos: &str,
        overrides: config::Overrides,
    ) {
        let keymap = effective.keybinds.chords().unwrap_or_default();
        let bindings = effective.bindings.clone();
        let stamp = path.as_deref().and_then(config_watch::stamp);
        {
            let mut registry = lock(&self.shared);
            registry.settings_keymap = keymap;
            registry.settings_bindings = bindings;
            registry.settings_effective = Some(effective);
            registry.settings_path = path;
            registry.settings_goos = goos.to_string();
            registry.settings_overrides = overrides;
            registry.settings_stamp = stamp;
        }
        // 已經有 session 的嵌入端要立刻套用；一般啟動時還沒開 session。
        self.local.settings_revision = u64::MAX;
        self.sync_settings();
    }

    /// 設定 watcher 的起始戳記。
    ///
    /// `main` 在 `config::load` 當下就記下戳記；資料載入可能花十幾秒，若用
    /// `set_settings` 當下的 stat 當基準，啟動期間的變更會被 watcher 漏掉。
    pub fn set_settings_stamp(&self, stamp: Option<(u64, u64)>) {
        lock(&self.shared).settings_stamp = stamp;
    }

    /// 啟動每秒 stat 設定檔的 watcher；沒有設定檔時什麼都不做。
    pub fn watch_settings(&self) {
        config_watch::spawn(Arc::clone(&self.shared));
    }

    /// 立刻從檔案重讀設定並套用到這條 worker 的 session。
    pub fn reload_settings(&mut self) -> Result<u64, String> {
        let revision = config_watch::reload(&self.shared)?;
        self.sync_settings();
        Ok(revision)
    }

    /// 目前成功套用的設定版次；診斷與測試用。
    pub fn settings_revision(&self) -> u64 {
        lock(&self.shared).settings_revision
    }

    /// 把共用 registry 的最新設定套用到這條 worker 的 session。
    ///
    /// `Session` 不跨 thread，所以其他 worker 會在自己的下一次請求進來時套用。
    fn sync_settings(&mut self) {
        let (revision, effective) = {
            let registry = lock(&self.shared);
            (
                registry.settings_revision,
                registry.settings_effective.clone(),
            )
        };
        if revision == self.local.settings_revision {
            return;
        }
        self.local.settings_revision = revision;
        let Some(effective) = effective else {
            return;
        };
        for session in self.local.sessions.values_mut() {
            let config = config::session_config(session.config_snapshot(), &effective);
            session.core_mut().apply_config(config);
            session.set_config(host::HostConfig::from_effective(&effective));
        }
    }

    /// 設定開機模式；外殼從 health 的 `start_mode` 判斷是否直接英文。
    pub fn set_start_mode(&mut self, mode: impl Into<String>) {
        lock(&self.shared).start_mode = Some(mode.into());
    }

    /// 設定新 session 的簡體輸出預設值；`main` 依生效設定與轉換器可用性呼叫一次。
    pub fn set_default_output_simplified(&mut self, on: bool) {
        lock(&self.shared).default_output_simplified = on;
    }

    /// 實際健康數值，對應 0c `Reply.Info`。
    fn health(&self) -> HealthInfo {
        let registry = lock(&self.shared);
        let sessions = registry.meta.len();
        let composing = registry.meta.values().filter(|meta| meta.composing).count();
        let mut capabilities = BTreeMap::new();
        capabilities.insert("personal_shared".to_string(), true);
        capabilities.insert("personal_persist".to_string(), self.personal_dir.is_some());
        capabilities.insert("personal_loaded".to_string(), registry.personal_loaded);
        capabilities.extend(registry.extra_caps.clone());
        let output_simplified = registry
            .current
            .get(&self.conn)
            .and_then(|id| self.local.sessions.get(id))
            .map_or(registry.default_output_simplified, |session| {
                session.output_simplified()
            });
        let english_words = registry
            .current
            .get(&self.conn)
            .and_then(|id| self.local.sessions.get(id))
            .map_or(0, |session| session.english_words());
        let last_slow = registry.last_slow.as_ref();
        HealthInfo {
            draining: registry.draining || registry.closing,
            // conn 0 是 stdio／測試用，不計入實際 socket 連線。
            connections: registry.owned.len().saturating_sub(1),
            idle_seconds: registry.last_key.map(|at| at.elapsed().as_secs()),
            sessions,
            composing,
            pid: Some(std::process::id()),
            output_simplified,
            english_words,
            // 0c 把 personal_reset 當成「支援清除學習紀錄」的能力旗標；
            // 這份引擎有 reset 指令且會把空白寫回檔案，所以回 true。
            personal_reset: true,
            start_mode: registry.start_mode.clone(),
            capabilities,
            last_slow_op: last_slow.map(|slow| slow.op.clone()),
            last_slow_ms: last_slow.map(|slow| slow.ms),
            last_slow_input_len: last_slow.map(|slow| slow.input_len),
            bindings: registry.settings_bindings.clone(),
            settings_revision: registry.settings_revision,
            settings_error: registry.settings_error.clone(),
        }
    }

    /// drain：標記 draining，接著由背景 watcher 等 composing／active 歸零。
    ///
    /// 成立時先中斷所有連線；worker 結束時各自存檔個人資料。外殼重連時接到
    /// 新版引擎並重播 log。若外殼不重連，accept 迴圈在自己的中斷回呼下醒來。
    fn begin_drain(&self) {
        {
            let mut registry = lock(&self.shared);
            if registry.draining || registry.shutdown {
                return;
            }
            registry.draining = true;
        }
        let shared = Arc::clone(&self.shared);
        let spawned = std::thread::Builder::new()
            .name("ht-engine-drain".into())
            .spawn(move || {
                loop {
                    let ready = {
                        let registry = lock(&shared);
                        registry.shutdown
                            || (registry.active == 0
                                && registry.meta.values().all(|meta| !meta.composing))
                    };
                    if ready {
                        break;
                    }
                    std::thread::sleep(DRAIN_POLL);
                }
                let disconnects = {
                    let mut registry = lock(&shared);
                    registry.closing = true;
                    registry.drain_done = true;
                    registry.broadcast_disconnects()
                };
                for disconnect in disconnects {
                    disconnect();
                }
                log::info!("drain 完成：已中斷所有連線");
            });
        if let Err(err) = spawned {
            log::warn!("啟動 drain watcher 失敗：{err}");
            lock(&self.shared).draining = false;
        }
    }

    /// shutdown：全行程廣播，立刻中斷所有連線；worker 結束時各自存檔。
    fn begin_shutdown(&self) {
        let disconnects = {
            let mut registry = lock(&self.shared);
            if registry.shutdown {
                return;
            }
            registry.shutdown = true;
            registry.closing = true;
            registry.broadcast_disconnects()
        };
        for disconnect in disconnects {
            disconnect();
        }
    }

    /// 把一條 session 相對基準的學習增量合併回共用 store，並前進基準。
    ///
    /// 只在這條 worker thread 內讀 session，Mutex 只包住短暫的合併，沒有
    /// `engineDo` 長計算。基準前進很重要：下一次週期或 Close 不再重複加同一筆。
    fn flush_session(&mut self, id: u64) {
        let Some(session) = self.local.sessions.get(&id) else {
            return;
        };
        let Some(baseline) = self.local.personal_baseline.get(&id).cloned() else {
            return;
        };
        let learned = session.personal().clone();
        let shared = Arc::clone(&self.shared);
        let global = Arc::clone(&lock(&shared).personal_store);
        {
            let mut store = global.lock().unwrap_or_else(|err| err.into_inner());
            personal_merge::merge_learning(&mut store, &baseline, &learned);
        }
        if let Some(current) = self.local.personal_baseline.get_mut(&id) {
            *current = learned;
        }
    }

    /// 把這條連線所有 session 的學習合併回共用 store 並存檔。
    fn flush_all(&mut self) {
        let ids: Vec<u64> = self.local.sessions.keys().copied().collect();
        for id in ids {
            self.flush_session(id);
        }
        self.save_global();
    }

    /// 把共用 store 寫到前綴對應的單一檔案，原子替換由 `Store::save` 處理。
    ///
    /// `personal.json` 只有 engine 會寫；不提供跨行程鎖，單一 writer 就是
    /// 互斥契約。CLI 的評測模式使用自己的 `--user-data`，不參與產品路徑。
    fn save_global(&self) {
        if lock(&self.shared).personal_write_blocked {
            log::warn!("個人資料拒寫中（損壞未隔離或格式較新），跳過存檔");
            return;
        }
        let Some(path) = self.personal_path() else {
            return;
        };
        let shared = Arc::clone(&self.shared);
        let global = Arc::clone(&lock(&shared).personal_store);
        let store = global.lock().unwrap_or_else(|err| err.into_inner()).clone();
        if let Err(err) = store.save(&path) {
            log::warn!("存檔個人資料 {} 失敗：{err}", path.display());
        }
    }
}

/// live 與 replay 共用的分派政策。
///
/// 兩條路徑對 session 的內部影響必須相同；差異只能由這裡表達：
/// `replay` 表示沒有外殼，不回 `State`（重播只需要重建組字狀態）；
/// `learn` 表示是否允許寫入個人學習資料。
#[derive(Debug, Clone, Copy)]
struct Apply {
    replay: bool,
    learn: bool,
}

impl Apply {
    /// 正常使用者輸入。
    const fn live() -> Self {
        Self {
            replay: false,
            learn: true,
        }
    }

    /// 升級重播：重建畫面，不學習、也不回外殼用的 State。
    const fn replay() -> Self {
        Self {
            replay: true,
            learn: false,
        }
    }
}

/// 依 policy 包住一次 session 操作：`learn=false` 時暫停學習，結束後還原。
///
/// 先存回原值，避免 replay 巢狀或呼叫端原本就抑制學習時被永久改寫。
fn with_learning<T>(session: &mut Session, policy: Apply, f: impl FnOnce(&mut Session) -> T) -> T {
    let previous = if policy.learn {
        None
    } else {
        Some(session.set_suppress_learn(true))
    };
    let value = f(session);
    if let Some(previous) = previous {
        session.set_suppress_learn(previous);
    }
    value
}

/// 對 session 套用一個請求。`handle` 與 `replay_into` 都走這一條路徑，
/// 各 op 的語意只這裡維護一份。
fn apply(session: &mut Session, request: Request, policy: Apply) -> Response {
    with_learning(session, policy, |session| {
        apply_request(session, request, policy)
    })
}

fn apply_request(session: &mut Session, request: Request, policy: Apply) -> Response {
    match request {
        Request::Key { key } => match host::apply_key(session, key) {
            host::KeyOutcome::Committed { text } => committed_response(session, text),
            host::KeyOutcome::Handled { snapshot, handled } => {
                applied_state_with_handled(*snapshot, handled, policy)
            }
        },
        Request::Literal { text, .. } => {
            if let Some(response) = check_len("literal", text.len(), MAX_LITERAL_BYTES) {
                return response;
            }
            session.clear_ja_lane_grace();
            applied_state(session.literal(&text), policy)
        }
        Request::Idle { .. } => {
            let (snapshot, handled) = host::apply_idle(session);
            applied_state_with_handled(snapshot, handled, policy)
        }
        Request::Snapshot => applied_state(session.snapshot(), policy),
        Request::Commit => {
            let text = session.commit();
            committed_response(session, text)
        }
        Request::Select { index } => match host::apply_select(session, index) {
            // 選單與一次插入的候選已排進待提交區；Select 本身就要把字送出去，
            // 不能留給下一個按鍵。
            host::SelectOutcome::Committed { text } => committed_response(session, text),
            host::SelectOutcome::Applied { snapshot, handled } => {
                applied_state_with_handled(*snapshot, handled, policy)
            }
        },
        Request::OutputSimplified { on } => {
            session.set_output_simplified(on);
            applied_state(session.snapshot(), policy)
        }
        other => {
            if policy.replay {
                log::debug!("replay 略過非組字請求：{other:?}");
                Response::Acknowledged { session: 0 }
            } else {
                Response::error(ErrorCode::Unsupported, format!("ht 尚未支援 {other:?}"))
            }
        }
    }
}

/// 快捷鍵命中：live 與 replay 都執行同一個 action，再依 policy 決定回應。
///
/// 這條路徑不經 `apply_request`，但同樣要遵守 `Apply::learn`；否則 replay
/// 的快捷鍵會繞過學習抑制。
fn apply_keymap(session: &mut Session, action: &'static str, policy: Apply) -> Response {
    with_learning(session, policy, |session| {
        session.clear_ja_lane_grace();
        if !session.command(action) {
            log::debug!("快捷鍵 action {action} 未被 session 接受");
        }
        applied_state_with_handled(session.snapshot(), true, policy)
    })
}

/// 一次 commit 的回應：文字加上 commit 後的完整 State。
///
/// `session` 必須已經呼叫過 `commit()`；`post_state` 直接取目前的快照，
/// 外殼不需要自己把 preedit 清空或猜候選窗是否關閉。
fn committed_response(session: &Session, text: String) -> Response {
    Response::committed(text, session.snapshot())
}

/// 成功套用後的 State；replay 沒有外殼，改回 Ack。
///
/// 新引擎的每個 State 都要明確說這一鍵被吃掉了；不能留 `None` 讓外殼用
/// preedit 推斷（刪到空組字、候選窗開著時 preedit 也可能是空）。
fn applied_state(snapshot: Snapshot, policy: Apply) -> Response {
    if policy.replay {
        Response::Acknowledged { session: 0 }
    } else {
        Response::state_with_handled(snapshot, Some(true))
    }
}

/// 成功套用後的 State + handled；replay 沒有外殼，改回 Ack。
fn applied_state_with_handled(snapshot: Snapshot, handled: bool, policy: Apply) -> Response {
    if policy.replay {
        Response::Acknowledged { session: 0 }
    } else {
        Response::state_with_handled(snapshot, Some(handled))
    }
}

/// 未握手請求的統一錯誤；`op` 只寫進 log，回應格式與其他錯誤相同。
/// 請求的授權等級（SEC-2）：會清資料、關引擎、換設定或 drain 的是破壞性。
fn op_class(request: &Request) -> ht_transport::OpClass {
    match request {
        Request::Shutdown
        | Request::ResetPersonal
        | Request::Drain
        | Request::ApplySettings { .. } => ht_transport::OpClass::Destructive,
        _ => ht_transport::OpClass::Input,
    }
}

fn not_handshaked(op: &str) -> Response {
    log::warn!("拒絕未握手請求 op={op}：尚未完成握手");
    Response::error(ErrorCode::NotHandshaked, "尚未完成握手")
}

/// 輸入長度上限檢查；超過上限時回 `BadFrame`，訊息帶實際長度。
fn check_len(op: &str, len: usize, max: usize) -> Option<Response> {
    if len > max {
        return Some(Response::error(
            ErrorCode::BadFrame,
            format!("{op} 超過 {max} bytes：{len}"),
        ));
    }
    None
}

/// 這次請求是否算一次使用者輸入（health 的 `idle_seconds` 用）。
fn is_user_input(request: &Request) -> bool {
    matches!(
        request,
        Request::Key { .. }
            | Request::Literal { .. }
            | Request::Host {
                event: HostEvent::Key(_) | HostEvent::KeyUp(_)
            }
    )
}

/// 在 HostSession 上重播一個 host 事件。
///
/// 重播不學習（`Apply::replay` 的 `learn=false`），回應也只保留實際送出的
/// `Committed`（與舊 op 的 replay 形狀一致），其餘回 Ack。
fn replay_host(session: &mut host::HostSession, event: HostEvent) -> Response {
    let previous = session.core_mut().set_suppress_learn(true);
    let frame = session.handle(event);
    session.core_mut().set_suppress_learn(previous);
    match frame.state {
        Response::Committed { .. } => frame.state,
        _ => Response::Acknowledged { session: 0 },
    }
}

fn ownership_error() -> Response {
    Response::error(ErrorCode::Ownership, "session 不存在或不屬於這個連線")
}

/// 把核心快照轉成協定回應；這個 helper 只用在成功的 State。
fn state(snapshot: Snapshot) -> Response {
    Response::state_with_handled(snapshot, Some(true))
}

/// 請求的 op 名稱，慢請求與未握手 log 用。
///
/// 直接讀 serde 產生的 `op` tag，不再手寫第三份 `Request` → 名稱清單；
/// 新增變體只要 serde 的 `rename_all` 生效就會自動跟上。
fn request_op(request: &Request) -> String {
    let value = match serde_json::to_value(request) {
        Ok(value) => value,
        Err(err) => {
            log::warn!("序列化請求失敗，op 以 unknown 記錄：{err}");
            return "unknown".to_string();
        }
    };
    value
        .get("op")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown")
        .to_string()
}

/// 從原始訊框內容取出 serde `op` tag。只給慢請求路徑用。
fn request_op_from_wire(wire: &[u8]) -> String {
    let value = match serde_json::from_slice::<serde_json::Value>(wire) {
        Ok(value) => value,
        Err(err) => {
            log::warn!("解析慢請求失敗，op 以 unknown 記錄：{err}");
            return "unknown".to_string();
        }
    };
    value
        .get("op")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown")
        .to_string()
}

/// 協定錯誤的統一收尾：寫出錯誤回應並結束連線。
fn write_protocol_error<W: Write>(
    output: &mut W,
    err: ProtoError,
    max_frame: usize,
) -> Result<(), ServeError> {
    log::warn!("協定錯誤，結束連線：{err}");
    let response = Response::error(err.code(), err.to_string());
    write_message(output, &response, max_frame)?;
    Ok(())
}

/// 連線期限（ST-16）：握手與閒置都有上限，避免連上不說話的 client
/// 永久佔住 worker 與連線名額。
#[derive(Debug, Clone, Copy)]
pub struct ServeLimits {
    /// 連上後完成 Hello 的期限。
    pub handshake_timeout: Duration,
    /// 握手後無任何請求的閒置上限；TIP 長連線閒置超過就斷線重連。
    pub idle_timeout: Duration,
    /// 握手前允許的請求數上限（ping／health 探測用）。
    pub max_pre_hello_requests: usize,
}

impl Default for ServeLimits {
    fn default() -> Self {
        Self {
            handshake_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(30 * 60),
            max_pre_hello_requests: 8,
        }
    }
}

/// 連線是否已逾期限（純函式，測試鎖住邊界）。
fn connection_expired(
    limits: &ServeLimits,
    connected_at: Instant,
    last_activity: Instant,
    hello_done: bool,
    now: Instant,
) -> bool {
    if !hello_done && now.duration_since(connected_at) >= limits.handshake_timeout {
        return true;
    }
    now.duration_since(last_activity) >= limits.idle_timeout
}

/// 服務一條連線直到 EOF、`Shutdown`、drain 或協定錯誤。
///
/// 版本 6：請求以 [`RequestEnvelope`] 讀入（帶外殼配發的 `id`），處理結果
/// 包成 [`ResponseEnvelope`] 寫回，`id` 原樣回帶；外殼據此丟棄遲到的回應，
/// 逾時不必關連線。沒有請求背景的協定錯誤（[`write_protocol_error`]）沒有
/// `id`，呼叫端應直接關線。
pub fn serve<R: Read, W: Write>(
    engine: &mut Engine,
    input: &mut R,
    output: &mut W,
    max_frame: usize,
) -> Result<(), ServeError> {
    serve_with_limits(engine, input, output, max_frame, ServeLimits::default())
}

/// 同 [`serve`]，期限可注入（測試用短期限）。
pub fn serve_with_limits<R: Read, W: Write>(
    engine: &mut Engine,
    input: &mut R,
    output: &mut W,
    max_frame: usize,
    limits: ServeLimits,
) -> Result<(), ServeError> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    let connected_at = Instant::now();
    // watchdog 與 serve 迴圈共享的活動狀態：Windows pipe 的同步 ReadFile
    // 不會自己逾時，期限到了要靠 disconnect 回呼 CancelIoEx 中斷；
    // unix socket 有 receive timeout，迴圈自己檢查即可，watchdog 是備援。
    let done = Arc::new(AtomicBool::new(false));
    let hello_done = Arc::new(AtomicBool::new(engine.hello));
    let last_activity_ms = Arc::new(AtomicU64::new(0));
    if let Some(disconnect) = engine.connection_disconnect() {
        let done = Arc::clone(&done);
        let hello_done = Arc::clone(&hello_done);
        let last_activity_ms = Arc::clone(&last_activity_ms);
        let spawned = std::thread::Builder::new()
            .name("ht-engine-conn-watchdog".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(250));
                if done.load(Ordering::Relaxed) {
                    return;
                }
                let now = Instant::now();
                let last =
                    connected_at + Duration::from_millis(last_activity_ms.load(Ordering::Relaxed));
                if connection_expired(
                    &limits,
                    connected_at,
                    last,
                    hello_done.load(Ordering::Relaxed),
                    now,
                ) {
                    log::warn!("連線逾期限（握手或閒置），中斷連線");
                    disconnect();
                    return;
                }
            });
        if spawned.is_err() {
            log::warn!("無法建立連線 watchdog，期限只靠讀取逾時檢查");
        }
    }
    let result = serve_loop(
        engine,
        input,
        output,
        max_frame,
        &limits,
        connected_at,
        &hello_done,
        &last_activity_ms,
    );
    done.store(true, Ordering::Relaxed);
    result
}

#[allow(clippy::too_many_arguments)]
fn serve_loop<R: Read, W: Write>(
    engine: &mut Engine,
    input: &mut R,
    output: &mut W,
    max_frame: usize,
    limits: &ServeLimits,
    connected_at: Instant,
    hello_done: &std::sync::atomic::AtomicBool,
    last_activity_ms: &std::sync::atomic::AtomicU64,
) -> Result<(), ServeError> {
    use std::sync::atomic::Ordering;

    // 這條 reader 必須活過整個連線：socket 的接收逾時會讓 read 回
    // WouldBlock，已讀的前綴與 payload 進度要留在這裡，下一輪才能接續。
    let mut frames = FrameReader::new(max_frame);
    let mut last_activity = connected_at;
    let mut pre_hello_requests = 0usize;
    loop {
        // 直接讀原始 payload：一般請求只需要長度，慢請求才從同一份 bytes
        // 解析 op。不要在每個按鍵重跑 serde_json::to_value。
        match frames.read_payload(input) {
            Ok(None) => return Ok(()),
            Ok(Some(payload)) => {
                let envelope = match serde_json::from_slice::<RequestEnvelope>(&payload) {
                    Ok(envelope) => envelope,
                    Err(err) => {
                        return write_protocol_error(output, err.into(), max_frame);
                    }
                };
                if !engine.hello {
                    pre_hello_requests += 1;
                    if pre_hello_requests > limits.max_pre_hello_requests {
                        log::warn!("握手前請求超過上限，結束連線");
                        return Ok(());
                    }
                }
                let input_len = payload.len();
                let started = Instant::now();
                let response =
                    engine.handle_with_token(envelope.request, envelope.admin_token.as_deref());
                let elapsed = started.elapsed();
                if elapsed > SLOW_REQUEST {
                    let op = request_op_from_wire(&payload);
                    engine.note_slow_request(&op, elapsed, input_len);
                }
                last_activity = Instant::now();
                last_activity_ms.store(
                    last_activity.duration_since(connected_at).as_millis() as u64,
                    Ordering::Relaxed,
                );
                hello_done.store(engine.hello, Ordering::Relaxed);
                // 所有回應都帶回同一個請求 id；id 為 0（舊訊框）時不寫進
                // JSON，線格式與版本 5 相同。
                let envelope = ResponseEnvelope {
                    id: envelope.id,
                    response,
                };
                write_message(output, &envelope, max_frame)?;
                if engine.is_closing() {
                    return Ok(());
                }
            }
            // socket 模式設了 receive timeout，用來取代跨 thread shutdown：
            // 逾時時先看全域收線旗標，還沒收線就繼續等下一個訊框。`frames`
            // 保留已讀進度，所以殘缺的訊框不會被當成下一個訊框的前綴。
            // 同一個醒來點也檢查握手／閒置期限（ST-16）。
            Err(err) if err.is_timeout() => {
                if engine.is_closing() {
                    return Ok(());
                }
                if connection_expired(
                    limits,
                    connected_at,
                    last_activity,
                    engine.hello,
                    Instant::now(),
                ) {
                    log::warn!("連線逾期限（握手或閒置），結束連線");
                    return Ok(());
                }
                continue;
            }
            Err(err) => return write_protocol_error(output, err, max_frame),
        }
    }
}

/// 迴圈層級的錯誤。
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// 回應寫不出去。
    #[error("寫出回應失敗：{0}")]
    Write(#[from] ProtoError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use ht_core::learn::writer::{self, HierarchyKind, LearnOp};
    use ht_core::{Key, KeyCode};
    use ht_proto::message::read_message;
    use std::io::Cursor;

    fn hello(engine: &mut Engine) {
        let response = engine.handle(Request::Hello {
            protocol: PROTOCOL_VERSION,
            client: "test".into(),
        });
        assert!(matches!(response, Response::Ready { .. }));
    }

    /// 用標準鍵盤把一個注音讀音送進引擎。
    fn type_syllable(engine: &mut Engine, reading: &str) {
        let keyboard = ht_core::zh::keyboard::Keyboard::standard();
        for syllable in ht_core::zh::syllable::parse_reading(reading) {
            let keys = keyboard.keys(&syllable).expect("音節應該有對應按鍵");
            for ch in keys.chars() {
                engine.handle(Request::Key {
                    key: Key::char(ch, false),
                });
            }
        }
    }

    fn state_of(preedit: &str) -> Response {
        // 引擎回應一律帶目前 session 的字形開關；這裡的 session 沒有轉換器，
        // 所以是明確的 `false`，不是「沒回報」。
        // `Snapshot.segments` 必須覆蓋整段 preedit（I-5），預期值也照同一份
        // 字串切段，才不會把新的覆蓋行為誤判成回歸。
        let segments = ht_core::segment::split(preedit)
            .into_iter()
            .map(|mut segment| {
                if segment.mode == ht_core::Lang::Mixed {
                    segment.mode = ht_core::Lang::En;
                }
                segment
            })
            .collect();
        Response::state_with_handled(
            Snapshot {
                rows: ht_core::candidate_layout::DEFAULT_ROWS,
                columns: ht_core::candidate_layout::VERTICAL_COLUMNS,
                segments,
                ..Snapshot::from_preedit(preedit)
            },
            Some(true),
        )
        .with_output_simplified(false)
    }

    /// commit 後的預期回應：post_state 是清空組字、帶目前字形開關的 State。
    fn committed(text: &str) -> Response {
        committed_with_simplified(text, false)
    }

    /// `apply()` 直接產生的回應不經過 engine 的 output_simplified 補值。
    fn committed_raw(text: &str) -> Response {
        Response::committed(
            text,
            Snapshot {
                rows: ht_core::candidate_layout::DEFAULT_ROWS,
                columns: ht_core::candidate_layout::VERTICAL_COLUMNS,
                ..Snapshot::from_preedit("")
            },
        )
    }

    fn committed_with_simplified(text: &str, on: bool) -> Response {
        Response::committed(
            text,
            Snapshot {
                rows: ht_core::candidate_layout::DEFAULT_ROWS,
                columns: ht_core::candidate_layout::VERTICAL_COLUMNS,
                ..Snapshot::from_preedit("")
            },
        )
        .with_output_simplified(on)
    }

    #[test]
    fn version_mismatch_closes_after_error() {
        let mut engine = Engine::new();
        let response = engine.handle(Request::Hello {
            protocol: PROTOCOL_VERSION + 1,
            client: "old".into(),
        });
        assert_eq!(
            response,
            Response::error(
                ErrorCode::VersionMismatch,
                format!(
                    "協定版本不符：客戶端 {}，引擎 {}",
                    PROTOCOL_VERSION + 1,
                    PROTOCOL_VERSION
                )
            )
        );
        assert!(engine.is_closing());
        assert!(!engine.is_shutdown());
    }

    #[test]
    fn hello_rejects_old_protocol_and_accepts_current() {
        let mut old = Engine::new();
        assert_eq!(
            old.handle(Request::Hello {
                protocol: 3,
                client: "old".into(),
            }),
            Response::error(ErrorCode::VersionMismatch, "協定版本不符：客戶端 3，引擎 8")
        );
        assert!(old.is_closing(), "舊版握手要收線");

        // 版本 5 的引擎不會回帶請求 id，新外殼無法比對回應：同樣拒絕。
        let mut v5 = Engine::new();
        assert_eq!(
            v5.handle(Request::Hello {
                protocol: 5,
                client: "v5".into(),
            }),
            Response::error(ErrorCode::VersionMismatch, "協定版本不符：客戶端 5，引擎 8")
        );
        assert!(v5.is_closing(), "版本 5 握手要收線");

        // 版本 6 有 `id` 但還有 `restore` op：同樣拒絕，握手只接受 8。
        let mut v6 = Engine::new();
        assert_eq!(
            v6.handle(Request::Hello {
                protocol: 6,
                client: "v6".into(),
            }),
            Response::error(ErrorCode::VersionMismatch, "協定版本不符：客戶端 6，引擎 8")
        );
        assert!(v6.is_closing(), "版本 6 握手要收線");

        let mut current = Engine::new();
        let response = current.handle(Request::Hello {
            protocol: PROTOCOL_VERSION,
            client: "current".into(),
        });
        assert!(
            matches!(
                response,
                Response::Ready {
                    protocol: PROTOCOL_VERSION,
                    ..
                }
            ),
            "v{PROTOCOL_VERSION} 握手應回 Ready：{response:?}"
        );
    }

    #[test]
    fn key_edits_composition_and_commit_takes_it() {
        let mut engine = Engine::new();
        hello(&mut engine);
        engine.handle(Request::Key {
            key: Key::char('ㄇ', false),
        });
        engine.handle(Request::Key {
            key: Key::char('ㄚ', false),
        });
        assert_eq!(engine.handle(Request::Snapshot), state_of("ㄇㄚ"));
        assert_eq!(engine.handle(Request::Commit), committed("ㄇㄚ"));
        assert_eq!(engine.composition(), "");
        assert_eq!(engine.handle(Request::Snapshot), state_of(""));
    }

    #[test]
    fn state_and_committed_fill_handled_and_post_state() {
        let mut engine = Engine::new();
        hello(&mut engine);

        let Response::State {
            committed, handled, ..
        } = engine.handle(Request::Key {
            key: Key::char('ㄇ', false),
        })
        else {
            panic!("按鍵應回 State");
        };
        assert_eq!(committed, "", "一般按鍵沒有送出文字");
        assert_eq!(handled, Some(true), "一般按鍵要明確標成 handled");

        let Response::Committed { text, post_state } = engine.handle(Request::Commit) else {
            panic!("Commit 應回 Committed");
        };
        assert_eq!(text, "ㄇ");
        let Some(post_state) = post_state else {
            panic!("v5 的 Committed 一定要帶 post_state");
        };
        let Response::State {
            committed,
            preedit,
            handled,
            ..
        } = *post_state
        else {
            panic!("post_state 應是 State");
        };
        assert_eq!(committed, "ㄇ", "post_state 要帶這次送出的文字");
        assert_eq!(preedit, "", "commit 後組字要清空");
        assert_eq!(handled, Some(true));

        let Response::State {
            committed, handled, ..
        } = engine.handle(Request::Snapshot)
        else {
            panic!("Snapshot 應回 State");
        };
        assert_eq!(committed, "");
        assert_eq!(handled, Some(true));
    }

    /// 停頓觸發在沒有日文組字時只回目前快照，不改狀態。
    #[test]
    fn idle_without_japanese_composition_is_a_noop() {
        let mut engine = Engine::new();
        hello(&mut engine);
        engine.handle(Request::Key {
            key: Key::char('ㄇ', false),
        });
        let before = engine.handle(Request::Snapshot);
        assert_eq!(engine.handle(Request::Idle { session: 0 }), before);
    }

    #[test]
    fn literal_appends_without_candidates_and_rejects_oversize() {
        let mut engine = Engine::new();
        hello(&mut engine);
        engine.handle(Request::Key {
            key: Key::char('ㄇ', false),
        });
        engine.handle(Request::Key {
            key: Key::char('ㄚ', false),
        });
        let response = engine.handle(Request::Literal {
            text: "hello".into(),
            session: 0,
        });
        let Response::State {
            preedit,
            candidates,
            suggestion,
            ..
        } = response
        else {
            panic!("literal 要回 State");
        };
        assert_eq!(preedit, "ㄇㄚhello");
        assert!(candidates.is_empty());
        assert!(suggestion.is_none());

        let too_long = "a".repeat(ht_proto::MAX_LITERAL_BYTES + 1);
        let response = engine.handle(Request::Literal {
            text: too_long,
            session: 0,
        });
        let Response::Error { code, message } = response else {
            panic!("超長 literal 要回錯誤");
        };
        assert_eq!(code, ErrorCode::BadFrame);
        assert!(
            message.contains(&(ht_proto::MAX_LITERAL_BYTES + 1).to_string()),
            "訊息要帶實際長度：{message}"
        );
        assert_eq!(engine.composition(), "ㄇㄚhello");
    }

    #[test]
    fn backspace_removes_one_character() {
        let mut engine = Engine::new();
        hello(&mut engine);
        for ch in "注音".chars() {
            engine.handle(Request::Key {
                key: Key::char(ch, false),
            });
        }
        engine.handle(Request::Key {
            key: Key::new(KeyCode::Backspace, None, false),
        });
        assert_eq!(engine.composition(), "注");
    }

    #[test]
    fn test_backspace_emptying_composition_is_still_handled() {
        let mut engine = Engine::new();
        hello(&mut engine);
        engine.handle(Request::Literal {
            text: "ab".into(),
            session: 0,
        });
        assert_eq!(engine.composition(), "ab");

        let Response::State {
            preedit, handled, ..
        } = engine.handle(Request::Key {
            key: Key::new(KeyCode::Backspace, None, false),
        })
        else {
            panic!("組字中 Backspace 應回 State");
        };
        assert_eq!(preedit, "a");
        assert_eq!(handled, Some(true), "組字中按 Backspace 要明確回 handled");

        let Response::State {
            preedit, handled, ..
        } = engine.handle(Request::Key {
            key: Key::new(KeyCode::Backspace, None, false),
        })
        else {
            panic!("組字中 Backspace 應回 State");
        };
        assert_eq!(preedit, "");
        assert_eq!(handled, Some(true), "刪掉最後一個字元的那一鍵仍是 handled");
        assert_eq!(engine.composition(), "");

        let Response::State { handled, .. } = engine.handle(Request::Key {
            key: Key::new(KeyCode::Backspace, None, false),
        }) else {
            panic!("沒有組字時 Backspace 應回 State");
        };
        assert_ne!(handled, Some(true), "沒有組字時不能搶應用程式的刪除鍵");
    }

    #[test]
    fn test_delete_emptying_composition_is_still_handled() {
        let mut engine = Engine::new();
        hello(&mut engine);
        type_syllable(&mut engine, "ㄨㄛˇ");
        type_syllable(&mut engine, "ㄊㄞˊ");
        assert_eq!(engine.composition(), "ㄨㄛˇㄊㄞˊ");

        // Delete 刪游標後的字；先把游標移到兩個音節之間。
        engine.handle(Request::Key {
            key: Key::new(KeyCode::ArrowLeft, None, false),
        });
        let Response::State {
            preedit, handled, ..
        } = engine.handle(Request::Key {
            key: Key::new(KeyCode::Delete, None, false),
        })
        else {
            panic!("組字中 Delete 應回 State");
        };
        // 游標一次移動一個 unit：刪掉右側的聲調符號 ˊ。
        assert_eq!(preedit, "ㄨㄛˇㄊㄞ");
        assert_eq!(handled, Some(true), "組字中按 Delete 要明確回 handled");

        // 再按 Backspace 逐符號刪到空；每一鍵仍是 handled。
        for _ in 0..8 {
            let Response::State {
                preedit, handled, ..
            } = engine.handle(Request::Key {
                key: Key::new(KeyCode::Backspace, None, false),
            })
            else {
                panic!("組字中 Backspace 應回 State");
            };
            assert_eq!(handled, Some(true), "刪除顯示字元的每一鍵都是 handled");
            if preedit.is_empty() {
                break;
            }
        }
        assert_eq!(engine.composition(), "");

        let Response::State { handled, .. } = engine.handle(Request::Key {
            key: Key::new(KeyCode::Delete, None, false),
        }) else {
            panic!("沒有組字時 Delete 應回 State");
        };
        assert_ne!(handled, Some(true), "沒有組字時不能搶應用程式的刪除鍵");
    }

    #[test]
    fn test_backspace_closes_menu_without_deleting_document_text() {
        let mut engine = engine_with_settings(None);
        hello(&mut engine);
        let response = engine.handle(Request::Key {
            key: Key::char(';', false).with_ctrl().with_alt(),
        });
        assert_eq!(handled(&response), Some(true));
        let Response::State {
            preedit,
            candidates,
            ..
        } = &response
        else {
            panic!("開選單應回 State");
        };
        assert_eq!(preedit, "", "選單開著時 preedit 是空的");
        assert!(!candidates.is_empty(), "選單要有候選");
        let id = engine.current_session();
        assert!(
            engine.local.sessions[&id].menu_tab().is_some(),
            "引擎要真的開選單"
        );

        let response = engine.handle(Request::Key {
            key: Key::new(KeyCode::Backspace, None, false),
        });
        assert_eq!(
            handled(&response),
            Some(true),
            "選單開著時的 Backspace 是輸入法吃掉的一鍵"
        );
        let Response::State {
            preedit,
            candidates,
            ..
        } = response
        else {
            panic!("關選單應回 State");
        };
        assert_eq!(preedit, "", "關選單不能改動 preedit");
        assert!(candidates.is_empty(), "Backspace 應關掉選單");
        assert!(
            engine.local.sessions[&id].menu_tab().is_none(),
            "Backspace 後選單要關閉"
        );
    }

    #[test]
    fn test_delete_closes_menu_without_forward_delete() {
        let mut engine = engine_with_settings(None);
        hello(&mut engine);
        let response = engine.handle(Request::Key {
            key: Key::char(';', false).with_ctrl().with_alt(),
        });
        assert_eq!(handled(&response), Some(true));
        let Response::State {
            preedit,
            candidates,
            ..
        } = &response
        else {
            panic!("開選單應回 State");
        };
        assert_eq!(preedit, "");
        assert!(!candidates.is_empty());
        let id = engine.current_session();
        assert!(engine.local.sessions[&id].menu_tab().is_some());

        let response = engine.handle(Request::Key {
            key: Key::new(KeyCode::Delete, None, false),
        });
        assert_eq!(
            handled(&response),
            Some(true),
            "選單開著時的 Delete 是輸入法吃掉的一鍵"
        );
        let Response::State {
            preedit,
            candidates,
            ..
        } = response
        else {
            panic!("關選單應回 State");
        };
        assert_eq!(preedit, "", "關選單不能改動 preedit");
        assert!(candidates.is_empty(), "Delete 應關掉選單");
        assert!(
            engine.local.sessions[&id].menu_tab().is_none(),
            "Delete 後選單要關閉"
        );
    }

    #[test]
    fn test_backspace_without_composition_or_menu_is_not_handled() {
        let mut engine = engine_with_settings(None);
        hello(&mut engine);
        assert_eq!(engine.composition(), "");
        let response = engine.handle(Request::Key {
            key: Key::new(KeyCode::Backspace, None, false),
        });
        assert_ne!(
            handled(&response),
            Some(true),
            "沒有組字也沒有選單時不能搶應用程式的刪除鍵"
        );
    }

    #[test]
    fn mixed_tab_without_english_completion_is_not_handled() {
        let dir = temp_data_dir("tab-no-completion");
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"english_autocomplete":true}"#).unwrap();
        let mut engine = engine_with_settings(Some(path));
        hello(&mut engine);
        for ch in "zzzz".chars() {
            engine.handle(Request::Key {
                key: Key::char(ch, false),
            });
        }
        let response = engine.handle(Request::Key {
            key: Key::new(KeyCode::Tab, None, false),
        });
        assert_eq!(
            handled(&response),
            Some(false),
            "混合英文沒有補全時 Tab 要交還應用程式"
        );
    }

    #[test]
    fn requests_before_hello_are_rejected() {
        let mut engine = Engine::new();
        assert_eq!(
            engine.handle(Request::Commit),
            Response::error(ErrorCode::NotHandshaked, "尚未完成握手")
        );
        assert_eq!(engine.composition(), "");
    }

    /// `Close` 之後這條連線已經沒有 current session；下一個按鍵走
    /// `with_current` 的「沒有 current」分支，回 `NotHandshaked`，外殼才知道
    /// 要重新握手，而不是把引擎當成壞掉。
    #[test]
    fn key_after_close_is_not_handshaked() {
        let mut engine = Engine::new();
        hello(&mut engine);
        let id = engine.session_ids()[0];
        assert_eq!(
            engine.handle(Request::Close { session: id }),
            Response::Acknowledged { session: id }
        );
        assert_eq!(
            engine.handle(Request::Key {
                key: Key::char('a', false),
            }),
            Response::error(ErrorCode::NotHandshaked, "尚未完成握手")
        );
    }

    /// 握手前的 allowlist 只有 hello／ping／health／unknown；其餘 op 一律回
    /// 同一個錯誤。這份清單現在由 `Request::requires_hello` 單獨維護。
    #[test]
    fn pre_hello_allowlist_matches_dispatch() {
        for (request, op) in [
            (
                Request::Key {
                    key: Key::char('a', false),
                },
                "key",
            ),
            (
                Request::Literal {
                    text: "a".into(),
                    session: 0,
                },
                "literal",
            ),
            (Request::Snapshot, "snapshot"),
            (Request::Commit, "commit"),
            (Request::Select { index: 0 }, "select"),
            (Request::Idle { session: 0 }, "idle"),
            (Request::OutputSimplified { on: true }, "output_simplified"),
            (
                Request::ApplySettings {
                    settings: BTreeMap::new(),
                },
                "apply_settings",
            ),
            (Request::Drain, "drain"),
            (
                Request::Vocab {
                    directive: "status".into(),
                    vocab: None,
                },
                "vocab",
            ),
            (Request::ResetPersonal, "reset_personal"),
            (Request::Close { session: 0 }, "close"),
            (Request::Shutdown, "shutdown"),
        ] {
            let mut engine = Engine::new();
            assert_eq!(
                engine.handle(request),
                Response::error(ErrorCode::NotHandshaked, "尚未完成握手"),
                "{op} 未握手應被拒絕"
            );
            assert!(!engine.is_closing(), "{op} 未握手不得關閉連線");
            assert!(!engine.is_shutdown(), "{op} 未握手不得關引擎");
        }

        let mut engine = Engine::new();
        assert_eq!(
            engine.handle(Request::Ping),
            Response::Acknowledged { session: 0 }
        );
        assert!(matches!(
            engine.handle(Request::Health),
            Response::Health { .. }
        ));
        assert_eq!(
            engine.handle(Request::Unknown),
            Response::error(ErrorCode::UnknownOp, "未知的操作")
        );
        assert!(matches!(
            engine.handle(Request::Hello {
                protocol: PROTOCOL_VERSION,
                client: "test".into(),
            }),
            Response::Ready { .. }
        ));
    }

    #[test]
    fn reset_personal_before_hello_keeps_learning() {
        let dir = temp_data_dir("prehello-reset");
        make_store("保留詞")
            .save(&dir.join("personal.json"))
            .unwrap();
        let mut engine = Engine::with_factory(
            Arc::new(|| Session::new(SessionConfig::default())),
            Some(dir),
        );
        engine.load_personal();
        assert!(engine.personal_store().is_learned("保留詞"));

        assert_eq!(
            engine.handle(Request::ResetPersonal),
            Response::error(ErrorCode::NotHandshaked, "尚未完成握手")
        );
        assert!(
            engine.personal_store().is_learned("保留詞"),
            "未握手的 reset_personal 不得清學習資料"
        );
        assert!(!engine.is_closing());

        hello(&mut engine);
        assert_eq!(
            engine.handle(Request::ResetPersonal),
            Response::Acknowledged { session: 0 }
        );
        assert!(!engine.personal_store().is_learned("保留詞"));
    }

    #[test]
    fn shutdown_before_hello_is_rejected() {
        let mut engine = Engine::new();
        assert_eq!(
            engine.handle(Request::Shutdown),
            Response::error(ErrorCode::NotHandshaked, "尚未完成握手")
        );
        assert!(!engine.is_shutdown(), "未握手不得關引擎");
        assert!(!engine.is_closing());

        hello(&mut engine);
        engine.handle(Request::Shutdown);
        assert!(engine.is_shutdown(), "握手後才允許關引擎");
    }

    #[test]
    fn drain_and_apply_settings_before_hello_are_rejected() {
        let mut engine = Engine::new();
        assert_eq!(
            engine.handle(Request::Drain),
            Response::error(ErrorCode::NotHandshaked, "尚未完成握手")
        );
        assert_eq!(
            engine.handle(Request::ApplySettings {
                settings: BTreeMap::new(),
            }),
            Response::error(ErrorCode::NotHandshaked, "尚未完成握手")
        );
        assert!(!engine.is_drain_done());
        assert!(!engine.is_shutdown());
    }

    #[test]
    fn connection_limit_rejects_new_connections() {
        let mut engine = Engine::new();
        engine.set_max_connections(1);
        let first = engine.try_accept().expect("第一條連線應被接受");
        assert!(engine.try_accept().is_none(), "超過上限要拒絕");
        // 尚未交給 worker 就 drop（thread spawn 失敗）也要釋放名額。
        drop(first);
        assert!(engine.try_accept().is_some(), "drop 後要能再接受");

        let mut first = engine
            .try_accept()
            .expect("第二條連線應被接受")
            .into_engine();
        first.finish_connection();
        assert!(engine.try_accept().is_some(), "既有連線結束後要能再接受");
    }

    #[test]
    fn key_produces_converted_candidates() {
        use ht_core::lattice::{InMemoryLexicon, LexEntry};

        let mut lexicon = InMemoryLexicon::new();
        lexicon.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        let config = SessionConfig {
            zh_lexicon: Some(std::sync::Arc::new(lexicon)),
            ..Default::default()
        };
        let mut engine = Engine::with_session(Session::new(config));
        hello(&mut engine);

        for ch in "ji3".chars() {
            engine.handle(Request::Key {
                key: Key::char(ch, false),
            });
        }
        let snapshot = engine.handle(Request::Snapshot);
        let Response::State {
            preedit,
            cursor,
            cursor_rune,
            candidates,
            ..
        } = snapshot
        else {
            panic!("快照應是 State");
        };
        assert_eq!(preedit, "我");
        assert_eq!(cursor, 1);
        assert_eq!(cursor_rune, 1);
        assert_eq!(candidates.first().map(String::as_str), Some("我"));
        assert_eq!(engine.handle(Request::Commit), committed("我"));
    }

    /// 建一個只認得「我」的引擎，讓 `ji3` 打出單一候選。
    fn engine_with_wo_lexicon() -> Engine {
        use ht_core::lattice::{InMemoryLexicon, LexEntry};

        let mut lexicon = InMemoryLexicon::new();
        lexicon.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        let config = SessionConfig {
            zh_lexicon: Some(Arc::new(lexicon)),
            ..Default::default()
        };
        Engine::with_session(Session::new(config))
    }

    fn type_wo(engine: &mut Engine) {
        for ch in "ji3".chars() {
            engine.handle(Request::Key {
                key: Key::char(ch, false),
            });
        }
    }

    fn press_enter(engine: &mut Engine) -> Response {
        engine.handle(Request::Key {
            key: Key::new(KeyCode::Enter, None, false),
        })
    }

    fn press_down(engine: &mut Engine) -> Response {
        engine.handle(Request::Key {
            key: Key::new(KeyCode::Down, None, false),
        })
    }

    #[test]
    fn test_enter_in_candidate_window_does_not_commit() {
        let mut engine = engine_with_wo_lexicon();
        hello(&mut engine);
        type_wo(&mut engine);
        press_down(&mut engine);
        let Response::State {
            preedit,
            candidates,
            navigating,
            ..
        } = engine.handle(Request::Snapshot)
        else {
            panic!("快照應是 State");
        };
        assert_eq!(preedit, "我");
        assert!(!candidates.is_empty(), "↓ 要開候選窗");
        assert!(navigating, "↓ 要進入選取模式");

        let response = press_enter(&mut engine);
        let Response::State {
            preedit, handled, ..
        } = response
        else {
            panic!("候選窗的第一次 Enter 應回 State，得到 {response:?}");
        };
        assert_eq!(handled, Some(true), "候選窗的 Enter 是輸入法吃掉的一鍵");
        assert_eq!(preedit, "我", "Enter 只套用高亮候選，不能送出整段");
        assert_eq!(engine.composition(), "我", "組字要留著");
    }

    #[test]
    fn test_second_enter_commits_after_candidate_applied() {
        let mut engine = engine_with_wo_lexicon();
        hello(&mut engine);
        type_wo(&mut engine);
        press_down(&mut engine);
        let first = press_enter(&mut engine);
        assert!(matches!(first, Response::State { .. }));
        let applied = engine.composition();
        assert_eq!(applied, "我", "第一次 Enter 要套用高亮候選");

        let response = press_enter(&mut engine);
        let Response::Committed { text, .. } = response else {
            panic!("候選套用後再按 Enter 應送出，得到 {response:?}");
        };
        assert_eq!(text, applied, "第二次 Enter 要送出套用後的字");
        assert_eq!(engine.composition(), "");
    }

    #[test]
    fn test_enter_without_candidate_window_commits() {
        let mut engine = engine_with_wo_lexicon();
        hello(&mut engine);
        type_wo(&mut engine);
        assert_eq!(engine.composition(), "我");

        let response = press_enter(&mut engine);
        let Response::Committed { text, .. } = response else {
            panic!("沒有候選窗時 Enter 應直接送出，得到 {response:?}");
        };
        assert_eq!(text, "我");
        assert_eq!(engine.composition(), "");
    }

    #[test]
    fn prefix_symbol_commits_on_first_enter() {
        let mut engine = engine_with_wo_lexicon();
        hello(&mut engine);
        for ch in "`;`[".chars() {
            engine.handle(Request::Key {
                key: Key::char(ch, false),
            });
        }
        assert_eq!(engine.composition(), "；［");

        let response = press_enter(&mut engine);
        let Response::Committed { text, .. } = response else {
            panic!("字面組字的 Enter 應直接送出，得到 {response:?}");
        };
        assert_eq!(text, "；［", "前導符號不能吃掉第一次 Enter");
        assert_eq!(engine.composition(), "");
    }

    #[test]
    fn health_reports_the_last_slow_request() {
        let mut engine = Engine::new();
        let Response::Health { info } = engine.handle(Request::Health) else {
            panic!("health 應回 Health");
        };
        assert_eq!(info.last_slow_op, None);
        assert_eq!(info.last_slow_ms, None);
        assert_eq!(info.last_slow_input_len, None);

        engine.note_slow_request("key", Duration::from_millis(412), 37);
        let Response::Health { info } = engine.handle(Request::Health) else {
            panic!("health 應回 Health");
        };
        assert_eq!(info.last_slow_op.as_deref(), Some("key"));
        assert_eq!(info.last_slow_ms, Some(412));
        assert_eq!(info.last_slow_input_len, Some(37));
    }

    #[test]
    fn output_simplified_switches_commit_and_health() {
        use ht_core::lattice::{InMemoryLexicon, LexEntry};

        // 引擎生產路徑用編進 ht-core 的 tw2s，不讀資料根目錄的 opencc/。
        let converter = ht_core::zhconv::tw2s_embedded().expect("內建 tw2s 字典");
        let mut lexicon = InMemoryLexicon::new();
        lexicon.push(LexEntry::new("台", "ㄊㄞˊ", 0, 0));
        lexicon.push(LexEntry::new("灣", "ㄨㄢ", 0, 0));
        let config = SessionConfig {
            zh_lexicon: Some(std::sync::Arc::new(lexicon)),
            simplified: Some(converter),
            ..Default::default()
        };
        let mut engine = Engine::with_session(Session::new(config));
        hello(&mut engine);

        // 預設關閉：health 不帶 output_simplified。
        let Response::Health { info } = engine.handle(Request::Health) else {
            panic!("health 應回 Health");
        };
        assert!(!info.as_info().contains_key("output_simplified"));

        let response = engine.handle(Request::OutputSimplified { on: true });
        let Response::State {
            output_simplified, ..
        } = response
        else {
            panic!("output_simplified 應回 State");
        };
        assert_eq!(
            output_simplified,
            Some(true),
            "切換後的回覆要帶引擎目前的字形開關"
        );
        // 下一次 State 也要是同一份權威值，外殼不必等 health。
        let Response::State {
            output_simplified, ..
        } = engine.handle(Request::Snapshot)
        else {
            panic!("snapshot 應回 State");
        };
        assert_eq!(output_simplified, Some(true));
        let Response::Health { info } = engine.handle(Request::Health) else {
            panic!("health 應回 Health");
        };
        assert_eq!(
            info.as_info().get("output_simplified").map(String::as_str),
            Some("true")
        );

        for reading in ["ㄊㄞˊ", "ㄨㄢ"] {
            type_syllable(&mut engine, reading);
        }
        assert_eq!(
            engine.handle(Request::Commit),
            committed_with_simplified("台湾", true)
        );

        let Response::State {
            output_simplified, ..
        } = engine.handle(Request::OutputSimplified { on: false })
        else {
            panic!("output_simplified 應回 State");
        };
        assert_eq!(output_simplified, Some(false), "關閉也要明確回報 false");
        for reading in ["ㄊㄞˊ", "ㄨㄢ"] {
            type_syllable(&mut engine, reading);
        }
        assert_eq!(engine.handle(Request::Commit), committed("台灣"));
    }

    #[test]
    fn output_simplified_before_hello_is_rejected() {
        let mut engine = Engine::new();
        assert_eq!(
            engine.handle(Request::OutputSimplified { on: true }),
            Response::error(ErrorCode::NotHandshaked, "尚未完成握手")
        );
    }

    #[test]
    fn snapshot_keeps_core_in_mixed_and_preserves_composition() {
        let config = SessionConfig::new(ht_core::Mode::Mixed);
        let mut engine = Engine::with_session(Session::new(config));
        hello(&mut engine);
        type_syllable(&mut engine, "ㄨㄛˇ");
        let before = engine.handle(Request::Snapshot);
        assert!(matches!(before, Response::State { .. }));
        assert_eq!(engine.mode(), ht_core::Mode::Mixed);
        assert!(matches!(
            engine.handle(Request::Snapshot),
            Response::State { .. }
        ));
        assert_eq!(engine.mode(), ht_core::Mode::Mixed, "切英文由外殼處理");
        assert_eq!(engine.handle(Request::Commit), committed("ㄨㄛˇ"));
    }

    #[test]
    fn snapshot_before_hello_is_rejected() {
        let mut engine = Engine::new();
        assert_eq!(
            engine.handle(Request::Snapshot),
            Response::error(ErrorCode::NotHandshaked, "尚未完成握手")
        );
    }

    #[test]
    fn unknown_op_reports_unknown_op() {
        let mut engine = Engine::new();
        let request: Request = serde_json::from_str(r#"{"op":"nope"}"#).unwrap();
        assert_eq!(
            engine.handle(request),
            Response::error(ErrorCode::UnknownOp, "未知的操作")
        );
    }

    #[test]
    fn select_applies_candidate_and_commits_pending_text() {
        use ht_core::lattice::{InMemoryLexicon, LexEntry};

        let mut lexicon = InMemoryLexicon::new();
        lexicon.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        lexicon.push(LexEntry::new("窩", "ㄨㄛˇ", 20, 0));
        let config = SessionConfig {
            zh_lexicon: Some(std::sync::Arc::new(lexicon)),
            ..Default::default()
        };
        let mut engine = Engine::with_session(Session::new(config));
        hello(&mut engine);
        type_syllable(&mut engine, "ㄨㄛˇ");

        let Response::State { candidates, .. } = engine.handle(Request::Snapshot) else {
            panic!("快照應是 State");
        };
        let index = candidates
            .iter()
            .position(|candidate| candidate == "窩")
            .expect("候選要有窩");

        // 一次插入的候選在 Select 就送出：pending 不能跨到下一個按鍵。
        assert_eq!(
            engine.handle(Request::Select { index }),
            committed("窩"),
            "select 要真的換字，不能只移動高亮"
        );
        assert_eq!(
            engine.handle(Request::Commit),
            committed(""),
            "Select 已取走 pending，再 commit 不得重送"
        );
        assert!(!engine.is_closing());
    }

    #[test]
    fn select_out_of_range_keeps_composition_and_reports_not_handled() {
        use ht_core::lattice::{InMemoryLexicon, LexEntry};

        let mut lexicon = InMemoryLexicon::new();
        lexicon.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        let config = SessionConfig {
            zh_lexicon: Some(std::sync::Arc::new(lexicon)),
            ..Default::default()
        };
        let mut engine = Engine::with_session(Session::new(config));
        hello(&mut engine);
        type_syllable(&mut engine, "ㄨㄛˇ");

        let before = engine.handle(Request::Snapshot);
        let response = engine.handle(Request::Select { index: 99 });
        let Response::State {
            committed,
            preedit,
            candidates,
            handled,
            ..
        } = response
        else {
            panic!("越界應回 State，得到 {response:?}");
        };
        assert_eq!(handled, Some(false), "越界要明確回 handled=false");
        assert_eq!(committed, "", "越界沒有送出文字");
        assert_eq!(preedit, "我", "越界不得清掉組字");
        assert!(!candidates.is_empty(), "越界不得清掉候選");
        assert_eq!(
            engine.handle(Request::Snapshot),
            before,
            "越界不得改變組字狀態"
        );
        assert!(!engine.is_closing(), "越界不得斷線");
    }

    #[test]
    fn select_before_hello_is_rejected() {
        let mut engine = Engine::new();
        assert_eq!(
            engine.handle(Request::Select { index: 0 }),
            Response::error(ErrorCode::NotHandshaked, "尚未完成握手")
        );
    }

    #[test]
    fn shutdown_marks_process_exit() {
        let mut engine = Engine::new();
        hello(&mut engine);
        engine.handle(Request::Shutdown);
        assert!(engine.is_shutdown());
        assert!(engine.is_closing());
        engine.reset_session();
        assert!(engine.is_shutdown(), "reset_session 不該清掉 Shutdown");
        assert!(!engine.is_closing());
    }

    #[test]
    fn session_ownership_is_checked_across_connections() {
        let engine = Engine::new();
        let mut first = engine.accept().into_engine();
        hello(&mut first);
        let id = first.session_ids()[0];
        let mut second = engine.accept().into_engine();
        hello(&mut second);
        assert_eq!(
            second.handle(Request::Close { session: id }),
            ownership_error()
        );
        assert!(first.session_ids().contains(&id), "別條連線不能關掉這個 id");
    }

    #[test]
    fn health_reports_session_english_words() {
        let dict = ht_core::mixed::Dictionary::new([
            ht_core::mixed::Word::new("hello", 3.0),
            ht_core::mixed::Word::new("configuration", 2.0),
            ht_core::mixed::Word::new("small", 1.0),
        ]);
        let config = SessionConfig {
            english: Some(Arc::new(ht_core::mixed::English::new(Some(dict)))),
            ..SessionConfig::default()
        };
        let mut engine = Engine::with_session(Session::new(config));
        hello(&mut engine);
        let Response::Health { info } = engine.handle(Request::Health) else {
            panic!("health 應回 Health");
        };
        assert_eq!(info.english_words, 3);
        assert_eq!(
            info.as_info().get("english_words").map(String::as_str),
            Some("3")
        );
    }

    #[test]
    fn health_reports_registry_numbers() {
        let engine = Engine::new();
        let mut conn = engine.accept().into_engine();
        conn.handle(Request::Ping);
        let Response::Health { info } = conn.handle(Request::Health) else {
            panic!("health 應回 Health");
        };
        assert_eq!(info.sessions, 0);
        assert_eq!(info.composing, 0);
        assert!(!info.draining);
        assert!(info.pid.is_some());
        assert!(info.personal_reset);
        hello(&mut conn);
        let Response::Health { info } = conn.handle(Request::Health) else {
            panic!("health 應回 Health");
        };
        assert_eq!(info.sessions, 1);
    }

    /// health 要把外殼需要的能力旗標帶出去。
    ///
    /// 少了 `left_shift`，ht-tsf 的 `ShiftConfig::from_info` 會退回
    /// `left_shift=false`，左 Shift 就完全不切中英。
    #[test]
    fn health_reports_shell_capabilities() {
        let mut engine = Engine::new();
        engine.set_extra_caps(
            [
                ("left_shift".to_string(), true),
                ("right_shift".to_string(), true),
            ]
            .into_iter()
            .collect(),
        );
        let mut conn = engine.accept().into_engine();
        hello(&mut conn);
        let Response::Health { info } = conn.handle(Request::Health) else {
            panic!("health 應回 Health");
        };
        let map = info.as_info();
        assert_eq!(map.get("left_shift").map(String::as_str), Some("true"));
        assert_eq!(map.get("right_shift").map(String::as_str), Some("true"));
    }

    #[test]
    fn replay_log_is_carried_in_registry() {
        let mut engine = Engine::new();
        hello(&mut engine);
        engine.handle(Request::Key {
            key: Key::char('ㄇ', false),
        });
        engine.handle(Request::Key {
            key: Key::char('ㄚ', false),
        });
        let from = engine.session_ids()[0];
        let log = engine.session_log(from);
        assert_eq!(log.len(), 2);
        let mut conn = engine.accept().into_engine();
        hello(&mut conn);
        let to = conn.session_ids()[0];
        let replies = conn.replay_into(from, to);
        assert_eq!(replies.len(), 2);
        // 第一條連線的 log 對第二條不可見（歸屬檢查）。
        assert!(conn.session_log(from).is_empty());
    }

    /// 長時間連線的請求 log 不能無限成長；只保留最近 `SESSION_LOG_CAPACITY` 筆。
    #[test]
    fn session_log_is_bounded() {
        let mut engine = Engine::new();
        hello(&mut engine);
        for _ in 0..(SESSION_LOG_CAPACITY + 16) {
            engine.handle(Request::Key {
                key: Key::char('a', false),
            });
        }
        let id = engine.session_ids()[0];
        assert_eq!(engine.session_log(id).len(), SESSION_LOG_CAPACITY);
    }

    /// 建一個 replay 測試用的 session 工廠；所有 session 共用同一份注音詞典。
    fn replay_session_factory() -> SessionFactory {
        use ht_core::lattice::{InMemoryLexicon, LexEntry};

        let mut lexicon = InMemoryLexicon::new();
        lexicon.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        let lexicon = Arc::new(lexicon);
        Arc::new(move || {
            let config = SessionConfig {
                zh_lexicon: Some(Arc::clone(&lexicon)),
                ..Default::default()
            };
            Session::new(config)
        })
    }

    /// 建一個 replay 測試用的引擎；所有連線共用同一份注音詞典。
    fn engine_for_replay() -> Engine {
        Engine::with_factory(replay_session_factory(), None)
    }

    /// 只比較組字／提交狀態，不比較學習資料：replay 依設計抑制學習。
    #[derive(Debug, PartialEq)]
    struct SessionView {
        snapshot: Snapshot,
        preedit: String,
        committed: String,
        pending_commit: bool,
        output_simplified: bool,
        mode: Mode,
    }

    fn session_view(session: &Session) -> SessionView {
        SessionView {
            snapshot: session.snapshot(),
            preedit: session.preedit(),
            committed: session.committed().to_string(),
            pending_commit: session.has_pending_commit(),
            output_simplified: session.output_simplified(),
            mode: session.mode(),
        }
    }

    /// 對兩個全新 session 套同一串請求（一個 live、一個 replay），比較最後
    /// 的 session 狀態；回傳兩邊的狀態與逐筆回應，讓個別測試再驗證回應形狀。
    fn run_live_and_replay(
        case: &str,
        requests: &[Request],
    ) -> (SessionView, SessionView, Vec<Response>, Vec<Response>) {
        let factory = replay_session_factory();
        let mut live = factory();
        let mut replay = factory();
        let mut live_replies = Vec::with_capacity(requests.len());
        let mut replay_replies = Vec::with_capacity(requests.len());
        for request in requests {
            live_replies.push(apply(&mut live, request.clone(), Apply::live()));
            replay_replies.push(apply(&mut replay, request.clone(), Apply::replay()));
        }
        let live_view = session_view(&live);
        let replay_view = session_view(&replay);
        assert_eq!(
            replay_view, live_view,
            "{case}: live 與 replay 之後的 session 狀態要相同"
        );
        (live_view, replay_view, live_replies, replay_replies)
    }

    /// 把注音讀音轉成標準鍵盤會送出的按鍵請求。
    fn syllable_requests(reading: &str) -> Vec<Request> {
        let keyboard = ht_core::zh::keyboard::Keyboard::standard();
        let mut requests = Vec::new();
        for syllable in ht_core::zh::syllable::parse_reading(reading) {
            let keys = keyboard.keys(&syllable).expect("音節應該有對應按鍵");
            for ch in keys.chars() {
                requests.push(Request::Key {
                    key: Key::char(ch, false),
                });
            }
        }
        requests
    }

    fn key_request(code: KeyCode) -> Request {
        Request::Key {
            key: Key::new(code, None, false),
        }
    }

    #[test]
    fn apply_select_out_of_range_matches_live_and_replay() {
        let mut requests = syllable_requests("ㄨㄛˇ");
        requests.push(Request::Select { index: 999 });
        let (live, _, live_replies, replay_replies) = run_live_and_replay("select 越界", &requests);

        assert!(!live.snapshot.candidates.is_empty(), "越界前要有候選可點");
        assert!(live.snapshot.composing(), "越界不得清掉組字");
        assert_eq!(live.committed, "", "越界不得送出文字");
        assert!(
            matches!(
                live_replies.last(),
                Some(Response::State {
                    handled: Some(false),
                    ..
                })
            ),
            "live 要明確回 handled=false：{:?}",
            live_replies.last()
        );
        assert!(
            matches!(replay_replies.last(), Some(Response::Acknowledged { .. })),
            "replay 沒有外殼，不回 State：{:?}",
            replay_replies.last()
        );
    }

    #[test]
    fn apply_select_commits_the_same_text_in_live_and_replay() {
        let mut requests = syllable_requests("ㄨㄛˇ");
        requests.push(Request::Select { index: 0 });
        let (live, _, live_replies, replay_replies) = run_live_and_replay("select 正常", &requests);

        assert_eq!(live.committed, "我");
        assert!(!live.pending_commit, "Select 送出後不得留下 pending");
        assert!(live.snapshot.is_empty(), "送出後組字要清空");
        assert_eq!(
            live_replies.last(),
            Some(&committed_raw("我")),
            "live Select 要直接送出"
        );
        assert_eq!(
            replay_replies.last(),
            Some(&committed_raw("我")),
            "replay 也要送出同一段文字"
        );
    }

    #[test]
    fn apply_enter_with_pending_commit_matches_live_and_replay() {
        let mut requests = syllable_requests("ㄨㄛˇ");
        requests.push(key_request(KeyCode::Enter));
        let (live, _, live_replies, replay_replies) =
            run_live_and_replay("Enter 有 pending commit", &requests);

        assert_eq!(live.committed, "我");
        assert!(!live.pending_commit, "Enter 取走 pending 後不得殘留");
        assert_eq!(
            live_replies.last(),
            Some(&committed_raw("我")),
            "Enter 要把 stage 出來的 pending 送出"
        );
        assert_eq!(
            replay_replies.last(),
            Some(&committed_raw("我")),
            "replay 的 Enter 也要送出同一段文字"
        );
    }

    #[test]
    fn apply_enter_without_pending_commit_matches_live_and_replay() {
        let requests = [key_request(KeyCode::Enter)];
        let (live, _, live_replies, replay_replies) =
            run_live_and_replay("Enter 無 pending commit", &requests);

        assert_eq!(live.committed, "");
        assert!(!live.pending_commit);
        assert!(live.snapshot.is_empty());
        assert!(
            matches!(live_replies.last(), Some(Response::State { .. })),
            "live 的空 Enter 只回目前畫面：{:?}",
            live_replies.last()
        );
        assert!(
            matches!(replay_replies.last(), Some(Response::Acknowledged { .. })),
            "replay 沒有外殼，不回 State：{:?}",
            replay_replies.last()
        );
    }

    #[test]
    fn apply_oversized_literal_is_rejected_in_live_and_replay() {
        let requests = [Request::Literal {
            text: "a".repeat(MAX_LITERAL_BYTES + 1),
            session: 0,
        }];
        let (live, _, live_replies, replay_replies) =
            run_live_and_replay("literal 超長", &requests);

        assert!(live.snapshot.is_empty());
        assert_eq!(live.committed, "");
        let live_error = match live_replies.last() {
            Some(Response::Error { code, message }) => (*code, message.clone()),
            other => panic!("live 超長 literal 要回 BadFrame，得到 {other:?}"),
        };
        assert_eq!(live_error.0, ErrorCode::BadFrame);
        assert!(
            live_error.1.contains(&(MAX_LITERAL_BYTES + 1).to_string()),
            "錯誤訊息要帶實際長度：{}",
            live_error.1
        );
        assert_eq!(
            replay_replies.last(),
            Some(&Response::Error {
                code: live_error.0,
                message: live_error.1,
            }),
            "replay 的長度檢查要回同一個錯誤"
        );
    }

    /// end-to-end：真正的 `replay_into` 也要和 live 走同一個 `apply`。
    #[test]
    fn replay_into_enter_matches_live_session_state() {
        let engine = engine_for_replay();
        let mut source = engine.accept().into_engine();
        hello(&mut source);
        type_syllable(&mut source, "ㄨㄛˇ");
        let reply = source.handle(key_request(KeyCode::Enter));
        assert_eq!(reply, committed("我"));
        let from = source.session_ids()[0];
        let live = session_view(&source.local.sessions[&from]);

        let mut target = engine.accept().into_engine();
        hello(&mut target);
        let to = target.session_ids()[0];
        let replies = target.replay_into(from, to);
        let replayed = session_view(&target.local.sessions[&to]);
        assert_eq!(replayed, live, "replay_into 的 Enter 要與 live 狀態相同");
        assert_eq!(replies.last(), Some(&committed("我")));
    }

    /// end-to-end：新 host 協定的 key 事件重播後，核心狀態要與 live 相同。
    #[test]
    fn replay_into_host_keys_matches_live_session_state() {
        let engine = engine_for_replay();
        let mut source = engine.accept().into_engine();
        hello(&mut source);
        for ch in "ji3".chars() {
            source.handle(Request::Host {
                event: HostEvent::Key(host::HostKey::char(ch)),
            });
        }
        let reply = source.handle(Request::Host {
            event: HostEvent::Key(host::HostKey::named(host::NamedKey::Enter)),
        });
        let Response::Host { frame } = &reply else {
            panic!("host Enter 應回 Host，得到 {reply:?}");
        };
        assert_eq!(frame.committed(), Some("我"));
        let from = source.session_ids()[0];
        let live = session_view(&source.local.sessions[&from]);

        let mut target = engine.accept().into_engine();
        hello(&mut target);
        let to = target.session_ids()[0];
        let replies = target.replay_into(from, to);
        let replayed = session_view(&target.local.sessions[&to]);
        assert_eq!(replayed, live, "Host 事件 replay 後的組字狀態要相同");
        assert_eq!(
            replies.last(),
            Some(&committed("我")),
            "Host Enter 的 replay 要保留送出的文字"
        );
    }

    /// 重播 host 的 blocked focus 後，Probe／Select 仍必須 fail-closed。
    #[test]
    fn replay_into_host_blocked_focus_stays_fail_closed() {
        let engine = engine_for_replay();
        let mut source = engine.accept().into_engine();
        hello(&mut source);
        source.handle(Request::Host {
            event: HostEvent::Key(host::HostKey::char('j')),
        });
        let blocked = source.handle(Request::Host {
            event: HostEvent::Focus(host::FocusObs {
                field: host::FieldClass::Blocked,
                secure: false,
                focused: true,
            }),
        });
        let Response::Host { frame } = &blocked else {
            panic!("Focus 應回 Host，得到 {blocked:?}");
        };
        assert_eq!(frame.preedit(), "", "live blocked 畫面必須是空的");
        let revision = frame.revision;
        let from = source.session_ids()[0];

        let mut target = engine.accept().into_engine();
        hello(&mut target);
        let to = target.session_ids()[0];
        target.replay_into(from, to);
        let replayed = &target.local.sessions[&to];
        assert_eq!(
            replayed.presented().preedit,
            "",
            "replay 不得把核心組字放回 blocked 的 presented"
        );

        let probe = target.handle(Request::Host {
            event: HostEvent::Probe(host::HostKey::char('j')),
        });
        let Response::Host { frame } = &probe else {
            panic!("Probe 應回 Host，得到 {probe:?}");
        };
        assert_eq!(frame.action, host::HostAction::Pass);
        assert_eq!(frame.handled(), Some(false));
        assert_eq!(frame.preedit(), "", "blocked 欄位的 Probe 不得露出組字");

        let select = target.handle(Request::Host {
            event: HostEvent::Select { revision, id: 0 },
        });
        let Response::Host { frame } = &select else {
            panic!("Select 應回 Host，得到 {select:?}");
        };
        assert_eq!(frame.action, host::HostAction::Pass);
        assert_eq!(frame.handled(), Some(false));
        assert_eq!(frame.preedit(), "", "blocked 欄位的 Select 不得露出組字");
    }

    /// `with_learning` 本身要開啟抑制，並在離開時還原。
    #[test]
    fn with_learning_suppresses_and_restores() {
        let factory = replay_session_factory();
        let mut session = factory();

        let suppressed_during =
            with_learning(&mut session, Apply::replay(), |s| s.suppress_learn());
        assert!(suppressed_during, "replay 執行期間要暫停學習");
        assert!(!session.suppress_learn(), "with_learning 結束後要還原");

        let suppressed_during = with_learning(&mut session, Apply::live(), |s| s.suppress_learn());
        assert!(!suppressed_during, "live 不得暫停學習");

        // 呼叫端原本已抑制時，結束後要維持原本的 true，不能改成 false。
        session.set_suppress_learn(true);
        with_learning(&mut session, Apply::replay(), |_| {});
        assert!(session.suppress_learn(), "巢狀 replay 要還原成原本的 true");
    }

    /// keymap 命中的 replay 也要走 `Apply::learn=false`。
    ///
    /// 目前 keymap action 只有 `symbol_menu`／`emoji_palette`，兩者都不寫
    /// personal，所以這條只驗「選單在 replay 會開」與學習統計不變；沒有
    /// 端到端證明 keymap 分支會擋 personal。未來新增會學習的 keymap action
    /// 時，要在這裡補 personal 斷言（或另加對應的端到端測試）。
    #[test]
    fn replaying_keymap_action_suppresses_learning() {
        let engine = engine_with_settings(None);
        let mut source = engine.accept().into_engine();
        hello(&mut source);
        let chord = Request::Key {
            key: Key::char(';', false).with_ctrl().with_alt(),
        };
        let response = source.handle(chord);
        assert_eq!(handled(&response), Some(true));
        let from = source.session_ids()[0];
        assert!(source.local.sessions[&from].menu_tab().is_some());

        let mut target = engine.accept().into_engine();
        hello(&mut target);
        let to = target.session_ids()[0];
        let baseline = target.local.sessions[&to].personal().clone();
        let before_events = target.local.sessions[&to].learn_events();
        target.replay_into(from, to);

        let replayed = &target.local.sessions[&to];
        assert_eq!(replayed.learn_events(), before_events);
        assert_eq!(replayed.personal(), &baseline);
        assert!(replayed.menu_tab().is_some(), "replay 也要開同一個選單");
    }

    #[test]
    fn request_op_is_derived_from_serde_tag() {
        // 編譯期守門：Request 新增變體時，這個 match 沒補就會編譯失敗。
        fn every_variant(request: &Request) {
            match request {
                Request::Hello { .. }
                | Request::Key { .. }
                | Request::Literal { .. }
                | Request::Idle { .. }
                | Request::Snapshot
                | Request::Commit
                | Request::Select { .. }
                | Request::Shutdown
                | Request::Ping
                | Request::Health
                | Request::ApplySettings { .. }
                | Request::Drain
                | Request::Vocab { .. }
                | Request::ResetPersonal
                | Request::Close { .. }
                | Request::OutputSimplified { .. }
                | Request::Host { .. }
                | Request::Toggle
                | Request::Unknown => {}
            }
        }

        let requests = [
            (
                Request::Hello {
                    protocol: PROTOCOL_VERSION,
                    client: "test".into(),
                },
                "hello",
            ),
            (
                Request::Key {
                    key: Key::char('a', false),
                },
                "key",
            ),
            (
                Request::Literal {
                    text: "a".into(),
                    session: 0,
                },
                "literal",
            ),
            (Request::Idle { session: 0 }, "idle"),
            (Request::Snapshot, "snapshot"),
            (Request::Commit, "commit"),
            (Request::Select { index: 0 }, "select"),
            (
                Request::Host {
                    event: HostEvent::Idle,
                },
                "host",
            ),
            (Request::Toggle, "toggle"),
            (Request::Shutdown, "shutdown"),
            (Request::Ping, "ping"),
            (Request::Health, "health"),
            (
                Request::ApplySettings {
                    settings: BTreeMap::new(),
                },
                "apply_settings",
            ),
            (Request::Drain, "drain"),
            (
                Request::Vocab {
                    directive: "status".into(),
                    vocab: None,
                },
                "vocab",
            ),
            (Request::ResetPersonal, "reset_personal"),
            (Request::Close { session: 0 }, "close"),
            (Request::OutputSimplified { on: true }, "output_simplified"),
            (Request::Unknown, "unknown"),
        ];
        for (request, expected) in requests {
            every_variant(&request);
            let value = serde_json::to_value(&request).expect("請求要能序列化");
            assert_eq!(
                value.get("op").and_then(serde_json::Value::as_str),
                Some(expected),
                "wire tag 不得改變：{request:?}"
            );
            assert_eq!(request_op(&request), expected, "{request:?}");
            let wire = serde_json::to_vec(&request).expect("請求要能序列化");
            assert_eq!(
                request_op_from_wire(&wire),
                expected,
                "慢請求路徑的 op 也要相同：{request:?}"
            );
        }
    }

    /// 把來源 log 重播一次與兩次，兩邊都不該寫 personal，且結果相同。
    fn assert_replay_learns_nothing(engine: &Engine, from: u64, case: &str) {
        let (once, once_id, baseline) = {
            let mut conn = engine.accept().into_engine();
            hello(&mut conn);
            let id = conn.session_ids()[0];
            let baseline = conn.local.sessions[&id].personal().clone();
            conn.replay_into(from, id);
            (conn, id, baseline)
        };
        let (twice, twice_id) = {
            let mut conn = engine.accept().into_engine();
            hello(&mut conn);
            let id = conn.session_ids()[0];
            conn.replay_into(from, id);
            conn.replay_into(from, id);
            (conn, id)
        };

        for (label, session) in [
            ("once", &once.local.sessions[&once_id]),
            ("twice", &twice.local.sessions[&twice_id]),
        ] {
            assert_eq!(
                session.personal(),
                &baseline,
                "{case} {label} replay 不得寫 personal"
            );
            assert_eq!(session.learn_events(), 0, "{case} {label} 不得累加學習統計");
        }
        assert_eq!(
            once.local.sessions[&once_id].personal(),
            twice.local.sessions[&twice_id].personal(),
            "{case} 重播一次與兩次的統計要相同"
        );
    }

    #[test]
    fn replaying_a_select_request_does_not_learn_again() {
        let source = engine_for_replay();
        let mut conn = source.accept().into_engine();
        hello(&mut conn);
        type_syllable(&mut conn, "ㄨㄛˇ");
        conn.handle(Request::Key {
            key: Key::new(KeyCode::Down, None, false),
        });
        let from = conn.session_ids()[0];
        let before = conn.local.sessions[&from].personal().clone();
        conn.handle(Request::Select { index: 0 });
        assert_ne!(
            conn.local.sessions[&from].personal(),
            &before,
            "來源的 Select 要先真的學習"
        );
        assert_replay_learns_nothing(&source, from, "select");
    }

    #[test]
    fn replaying_a_digit_window_choice_does_not_learn_again() {
        let source = engine_for_replay();
        let mut conn = source.accept().into_engine();
        hello(&mut conn);
        type_syllable(&mut conn, "ㄨㄛˇ");
        conn.handle(Request::Key {
            key: Key::new(KeyCode::Down, None, false),
        });
        let from = conn.session_ids()[0];
        let before = conn.local.sessions[&from].personal().clone();
        conn.handle(Request::Key {
            key: Key::char('1', false),
        });
        assert_ne!(
            conn.local.sessions[&from].personal(),
            &before,
            "來源的數字鍵要先真的學習"
        );
        assert_replay_learns_nothing(&source, from, "digit");
    }

    #[test]
    fn replaying_an_english_correction_does_not_learn_again() {
        let source = engine_for_replay();
        let mut conn = source.accept().into_engine();
        hello(&mut conn);
        for ch in "recieve".chars() {
            conn.handle(Request::Key {
                key: Key::char(ch, false),
            });
        }
        // 拼字修正在 Tab 開候選窗時才算；一般按鍵路徑沒有 receive。
        conn.handle(Request::Key {
            key: Key::new(KeyCode::Tab, None, false),
        });
        let Response::State { candidates, .. } = conn.handle(Request::Snapshot) else {
            panic!("快照應是 State");
        };
        let index = candidates
            .iter()
            .position(|candidate| candidate == "receive")
            .expect("receive 候選");
        let from = conn.session_ids()[0];
        let before = conn.local.sessions[&from].personal().clone();
        conn.handle(Request::Select { index });
        assert_ne!(
            conn.local.sessions[&from].personal(),
            &before,
            "來源的英文修正要先真的學習"
        );
        assert_replay_learns_nothing(&source, from, "english");
    }

    /// SEC-2：AppContainer 對端可輸入、不可破壞；權杖或中完整性才放行。
    #[test]
    fn app_container_peer_can_input_but_not_destroy() {
        let mut engine = Engine::new();
        // 測試環境沒有 Windows 身分，手動把自身身分設成已知值。
        {
            let mut registry = lock(&engine.shared);
            registry.own_identity = ht_transport::PeerIdentity {
                pid: Some(1),
                sid: Some("S-1-5-21-1-2-3-1001".into()),
                session_id: Some(1),
                integrity_rid: Some(ht_transport::INTEGRITY_MEDIUM),
                app_container: false,
                image_path: Some("ht-engine.exe".into()),
            };
        }
        engine.set_admin_token(Some("ab".repeat(32)));
        engine.set_peer_identity(ht_transport::PeerIdentity {
            pid: Some(2),
            sid: Some("S-1-5-21-1-2-3-1001".into()),
            session_id: Some(1),
            integrity_rid: Some(ht_transport::INTEGRITY_LOW),
            app_container: true,
            image_path: Some("store-app.exe".into()),
        });
        hello(&mut engine);
        assert!(matches!(
            engine.handle(Request::Snapshot),
            Response::State { .. }
        ));
        assert_eq!(
            engine.handle(Request::ResetPersonal),
            Response::error(ErrorCode::Ownership, "未授權的操作")
        );
        assert_eq!(
            engine.handle(Request::Shutdown),
            Response::error(ErrorCode::Ownership, "未授權的操作")
        );
        assert!(!engine.is_shutdown());
        // 出示管理權杖後破壞性 op 放行。
        assert_eq!(
            engine.handle_with_token(Request::ResetPersonal, Some(&"ab".repeat(32))),
            Response::Acknowledged { session: 0 }
        );
        // 錯的權杖不放行。
        assert_eq!(
            engine.handle_with_token(Request::ResetPersonal, Some(&"ac".repeat(32))),
            Response::error(ErrorCode::Ownership, "未授權的操作")
        );
    }

    #[test]
    fn other_session_peer_is_rejected_even_for_hello() {
        let mut engine = Engine::new();
        {
            let mut registry = lock(&engine.shared);
            registry.own_identity.sid = Some("S-1-5-21-1-2-3-1001".into());
            registry.own_identity.session_id = Some(1);
        }
        engine.set_peer_identity(ht_transport::PeerIdentity {
            pid: Some(2),
            sid: Some("S-1-5-21-1-2-3-1001".into()),
            session_id: Some(2),
            integrity_rid: Some(ht_transport::INTEGRITY_MEDIUM),
            app_container: false,
            image_path: None,
        });
        assert_eq!(
            engine.handle(Request::Hello {
                protocol: PROTOCOL_VERSION,
                client: "other-session".into(),
            }),
            Response::error(ErrorCode::Ownership, "未授權的操作")
        );
    }

    /// ST-16：握手前請求超過上限就結束連線，不無限服務探測。
    #[test]
    fn serve_closes_after_too_many_pre_hello_requests() {
        let mut engine = Engine::new();
        let mut input = Vec::new();
        for _ in 0..10 {
            write_message(&mut input, &Request::Ping, ht_proto::DEFAULT_MAX_FRAME).unwrap();
        }
        let mut reader = Cursor::new(input);
        let mut output = Vec::new();
        serve_with_limits(
            &mut engine,
            &mut reader,
            &mut output,
            ht_proto::DEFAULT_MAX_FRAME,
            ServeLimits {
                max_pre_hello_requests: 3,
                ..ServeLimits::default()
            },
        )
        .unwrap();
        let mut responses = Cursor::new(output);
        let mut count = 0;
        while read_message::<_, Response>(&mut responses, ht_proto::DEFAULT_MAX_FRAME)
            .unwrap()
            .is_some()
        {
            count += 1;
        }
        assert_eq!(count, 3, "只回上限內的探測，之後關線");
    }

    #[test]
    fn connection_expiry_boundaries() {
        let limits = ServeLimits {
            handshake_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(60),
            max_pre_hello_requests: 8,
        };
        let start = Instant::now();
        assert!(!connection_expired(
            &limits,
            start,
            start,
            false,
            start + Duration::from_secs(4)
        ));
        assert!(connection_expired(
            &limits,
            start,
            start,
            false,
            start + Duration::from_secs(5)
        ));
        // 握手後只看閒置，不看連線年齡。
        assert!(!connection_expired(
            &limits,
            start,
            start + Duration::from_secs(3600),
            true,
            start + Duration::from_secs(3659)
        ));
        assert!(connection_expired(
            &limits,
            start,
            start + Duration::from_secs(3600),
            true,
            start + Duration::from_secs(3660)
        ));
    }

    #[test]
    fn serve_returns_after_clean_eof() {
        let mut engine = Engine::new();
        let mut input = Cursor::new(Vec::<u8>::new());
        let mut output = Vec::new();
        serve(
            &mut engine,
            &mut input,
            &mut output,
            ht_proto::DEFAULT_MAX_FRAME,
        )
        .unwrap();
        assert!(output.is_empty(), "沒有請求就不該有回應");
    }

    #[test]
    fn serve_answers_version_mismatch_then_stops() {
        let mut engine = Engine::new();
        let mut input = Vec::new();
        write_message(
            &mut input,
            &Request::Hello {
                protocol: PROTOCOL_VERSION + 1,
                client: "test".into(),
            },
            ht_proto::DEFAULT_MAX_FRAME,
        )
        .unwrap();
        write_message(&mut input, &Request::Shutdown, ht_proto::DEFAULT_MAX_FRAME).unwrap();

        let mut output = Vec::new();
        serve(
            &mut engine,
            &mut Cursor::new(input),
            &mut output,
            ht_proto::DEFAULT_MAX_FRAME,
        )
        .unwrap();

        let mut replies = Cursor::new(output);
        let reply: Response = read_message(&mut replies, ht_proto::DEFAULT_MAX_FRAME)
            .unwrap()
            .unwrap();
        assert!(matches!(
            reply,
            Response::Error {
                code: ErrorCode::VersionMismatch,
                ..
            }
        ));
        assert!(
            read_message::<_, Response>(&mut replies, ht_proto::DEFAULT_MAX_FRAME)
                .unwrap()
                .is_none(),
            "只能有一個回應"
        );
    }

    #[test]
    fn serve_reports_bad_frame_and_closes() {
        let mut engine = Engine::new();
        hello(&mut engine);
        let mut input = Vec::new();
        write_message(&mut input, &Request::Snapshot, ht_proto::DEFAULT_MAX_FRAME).unwrap();
        input.extend_from_slice(&5u32.to_le_bytes());
        input.extend_from_slice(b"nope!");

        let mut output = Vec::new();
        serve(
            &mut engine,
            &mut Cursor::new(input),
            &mut output,
            ht_proto::DEFAULT_MAX_FRAME,
        )
        .unwrap();

        let mut replies = Cursor::new(output);
        let first: Response = read_message(&mut replies, ht_proto::DEFAULT_MAX_FRAME)
            .unwrap()
            .unwrap();
        assert!(matches!(first, Response::State { .. }));
        let second: Response = read_message(&mut replies, ht_proto::DEFAULT_MAX_FRAME)
            .unwrap()
            .unwrap();
        match second {
            Response::Error { code, .. } => assert_eq!(code, ErrorCode::BadFrame),
            other => panic!("壞訊框應回 BadFrame，收到 {other:?}"),
        }
    }

    /// 版本 6：每個回應都帶回請求的 `id`，外殼才能把遲到的回應認出來丟棄。
    #[test]
    fn serve_echoes_the_request_id_on_every_response() {
        let mut engine = Engine::new();
        let mut input = Vec::new();
        write_message(
            &mut input,
            &RequestEnvelope {
                id: 41,
                admin_token: None,
                request: Request::Hello {
                    protocol: PROTOCOL_VERSION,
                    client: "test".into(),
                },
            },
            ht_proto::DEFAULT_MAX_FRAME,
        )
        .unwrap();
        write_message(
            &mut input,
            &RequestEnvelope {
                id: 42,
                admin_token: None,
                request: Request::Key {
                    key: Key::char('ㄇ', false),
                },
            },
            ht_proto::DEFAULT_MAX_FRAME,
        )
        .unwrap();
        write_message(
            &mut input,
            &RequestEnvelope {
                id: 43,
                admin_token: None,
                request: Request::Snapshot,
            },
            ht_proto::DEFAULT_MAX_FRAME,
        )
        .unwrap();

        let mut output = Vec::new();
        serve(
            &mut engine,
            &mut Cursor::new(input),
            &mut output,
            ht_proto::DEFAULT_MAX_FRAME,
        )
        .unwrap();

        let mut replies = Cursor::new(output);
        let ready = read_message::<_, ResponseEnvelope>(&mut replies, ht_proto::DEFAULT_MAX_FRAME)
            .unwrap()
            .unwrap();
        assert_eq!(ready.id, 41, "Ready 也要帶回請求 id");
        assert!(matches!(ready.response, Response::Ready { .. }));

        let state = read_message::<_, ResponseEnvelope>(&mut replies, ht_proto::DEFAULT_MAX_FRAME)
            .unwrap()
            .unwrap();
        assert_eq!(state.id, 42, "State 也要帶回請求 id");
        assert!(matches!(state.response, Response::State { .. }));

        let snapshot =
            read_message::<_, ResponseEnvelope>(&mut replies, ht_proto::DEFAULT_MAX_FRAME)
                .unwrap()
                .unwrap();
        assert_eq!(snapshot.id, 43);
        assert!(matches!(snapshot.response, Response::State { .. }));
    }

    /// 沒有 `id` 的舊訊框：回應的 `id` 是 0，線格式與版本 5 相同（不寫 id 鍵）。
    #[test]
    fn serve_keeps_idless_requests_byte_identical() {
        let mut engine = Engine::new();
        hello(&mut engine);
        let mut input = Vec::new();
        write_message(&mut input, &Request::Snapshot, ht_proto::DEFAULT_MAX_FRAME).unwrap();

        let mut output = Vec::new();
        serve(
            &mut engine,
            &mut Cursor::new(input),
            &mut output,
            ht_proto::DEFAULT_MAX_FRAME,
        )
        .unwrap();

        let envelope = read_message::<_, ResponseEnvelope>(
            &mut Cursor::new(&output),
            ht_proto::DEFAULT_MAX_FRAME,
        )
        .unwrap()
        .unwrap();
        assert_eq!(envelope.id, 0);
        assert!(
            !String::from_utf8_lossy(&output).contains("\"id\":"),
            "id 為 0 時不寫進 JSON：{}",
            String::from_utf8_lossy(&output)
        );
    }

    /// 握手拒絕版本 5：舊引擎不會回帶 `id`，新外殼無法比對回應。
    #[test]
    fn serve_rejects_protocol_five_hello() {
        let mut engine = Engine::new();
        let mut input = Vec::new();
        write_message(
            &mut input,
            &RequestEnvelope {
                id: 1,
                admin_token: None,
                request: Request::Hello {
                    protocol: 5,
                    client: "old-tsf".into(),
                },
            },
            ht_proto::DEFAULT_MAX_FRAME,
        )
        .unwrap();

        let mut output = Vec::new();
        serve(
            &mut engine,
            &mut Cursor::new(input),
            &mut output,
            ht_proto::DEFAULT_MAX_FRAME,
        )
        .unwrap();

        let reply = read_message::<_, ResponseEnvelope>(
            &mut Cursor::new(&output),
            ht_proto::DEFAULT_MAX_FRAME,
        )
        .unwrap()
        .unwrap();
        assert_eq!(reply.id, 1, "版本錯誤的回應也要帶回請求 id");
        assert!(
            matches!(
                reply.response,
                Response::Error {
                    code: ErrorCode::VersionMismatch,
                    ..
                }
            ),
            "應拒絕版本 5：{reply:?}"
        );
    }

    fn temp_data_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ht-t12c-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_store(word: &str) -> PersonalStore {
        let mut store = PersonalStore::new();
        writer::commit(
            &mut store,
            &[LearnOp::Seed {
                word: word.to_string(),
                units: 1.0,
            }],
        );
        store
    }

    #[test]
    fn personal_loads_only_the_prefixed_file() {
        let dir = temp_data_dir("isolate");
        make_store("舊詞").save(&dir.join("personal.json")).unwrap();
        make_store("新詞")
            .save(&dir.join("custom-personal.json"))
            .unwrap();

        let mut engine = Engine::with_factory(
            Arc::new(|| Session::new(SessionConfig::default())),
            Some(dir.clone()),
        );
        engine.set_personal_prefix("custom-personal");
        engine.load_personal();
        assert!(engine.personal_store().is_learned("新詞"));
        assert!(!engine.personal_store().is_learned("舊詞"));

        let mut old_engine = Engine::with_factory(
            Arc::new(|| Session::new(SessionConfig::default())),
            Some(dir),
        );
        old_engine.set_personal_prefix("personal");
        old_engine.load_personal();
        assert!(old_engine.personal_store().is_learned("舊詞"));
        assert!(!old_engine.personal_store().is_learned("新詞"));
    }

    #[test]
    fn corrupt_personal_is_quarantined_and_new_file_written() {
        let dir = temp_data_dir("corrupt");
        std::fs::write(dir.join("personal.json"), b"{not json").unwrap();
        let mut engine = Engine::with_factory(
            Arc::new(|| Session::new(SessionConfig::default())),
            Some(dir.clone()),
        );
        engine.load_personal();
        assert!(!engine.personal_store().is_learned("舊詞"));
        // 原檔已改名隔離，內容原樣保留；新寫入不會覆蓋它。
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert_eq!(backups.len(), 1, "損壞檔要隔離成一份備份");
        assert_eq!(std::fs::read(backups[0].path()).unwrap(), b"{not json");
        assert!(!dir.join("personal.json").exists(), "隔離後原路徑應不存在");
        engine.save_global();
        assert!(dir.join("personal.json").exists(), "隔離成功後可寫新檔");
        assert_eq!(std::fs::read(backups[0].path()).unwrap(), b"{not json");
    }

    #[test]
    fn newer_format_personal_is_not_overwritten() {
        let dir = temp_data_dir("newer");
        let raw = br#"{"format":999}"#;
        std::fs::write(dir.join("personal.json"), raw).unwrap();
        let mut engine = Engine::with_factory(
            Arc::new(|| Session::new(SessionConfig::default())),
            Some(dir.clone()),
        );
        engine.load_personal();
        engine.save_global();
        assert_eq!(
            std::fs::read(dir.join("personal.json")).unwrap(),
            raw,
            "新版格式原檔不得被覆蓋"
        );
    }

    #[test]
    fn personal_seed_applies_to_all_connections() {
        let dir = temp_data_dir("seed");
        make_store("全域詞")
            .save(&dir.join("personal.json"))
            .unwrap();
        let mut engine = Engine::with_factory(
            Arc::new(|| Session::new(SessionConfig::default())),
            Some(dir),
        );
        engine.load_personal();

        let mut first = engine.accept().into_engine();
        let mut second = engine.accept().into_engine();
        hello(&mut first);
        hello(&mut second);
        for conn in [&first, &second] {
            let id = conn.session_ids()[0];
            assert!(conn.local.sessions[&id].personal().is_learned("全域詞"));
        }
    }

    #[test]
    fn personal_merge_adds_only_the_delta() {
        let mut global = make_store("基準詞");
        let baseline = global.clone();
        let mut session = baseline.clone();
        writer::commit(
            &mut session,
            &[
                LearnOp::Seed {
                    word: "基準詞".to_string(),
                    units: 0.5,
                },
                LearnOp::Seed {
                    word: "新詞".to_string(),
                    units: 1.0,
                },
            ],
        );

        personal_merge::merge_learning(&mut global, &baseline, &session);
        assert_eq!(global.uni.get("基準詞").copied(), Some(1.5));
        assert_eq!(global.uni.get("新詞").copied(), Some(1.0));

        // 基準前進後再合一次，同一筆學習不該重複累加。
        let advanced = session.clone();
        personal_merge::merge_learning(&mut global, &advanced, &session);
        assert_eq!(global.uni.get("基準詞").copied(), Some(1.5));
        assert_eq!(global.uni.get("新詞").copied(), Some(1.0));
    }

    #[test]
    fn personal_merge_keeps_language_tombstones() {
        use ht_core::personal::LanguageId;

        let mut global = make_store("基準詞");
        let baseline = global.clone();
        let mut session = baseline.clone();
        assert!(
            writer::commit(
                &mut session,
                &[LearnOp::Forget {
                    language: LanguageId::Zh,
                    word: "基準詞".to_string(),
                }],
            )
            .forget_changed
        );
        personal_merge::merge_learning(&mut global, &baseline, &session);
        assert!(global.forgotten(LanguageId::Zh, "基準詞"));
        assert!(
            !global.forgotten(LanguageId::Ja, "基準詞"),
            "zh tombstone 不跨語言"
        );

        let base = global.clone();
        let mut session = global.clone();
        assert!(
            writer::commit(
                &mut session,
                &[LearnOp::Forget {
                    language: LanguageId::Ja,
                    word: "日詞".to_string(),
                }],
            )
            .forget_changed
        );
        personal_merge::merge_learning(&mut global, &base, &session);
        assert!(global.forgotten(LanguageId::Ja, "日詞"));
        assert!(!global.forgotten(LanguageId::Zh, "日詞"));
    }

    #[test]
    fn shift_delete_forget_survives_close_and_reopen() {
        use ht_core::lattice::{InMemoryLexicon, LexEntry};
        use ht_core::personal::LanguageId;
        use ht_core::zh::keyboard::Keyboard;

        let dir = temp_data_dir("forget-persist");
        let mut lexicon = InMemoryLexicon::new();
        lexicon.push(LexEntry::new("井", "ㄐㄧㄥˇ", 5, 0));
        lexicon.push(LexEntry::new("景", "ㄐㄧㄥˇ", 0, 0));
        let lexicon = Arc::new(lexicon);
        let factory_lexicon = Arc::clone(&lexicon);
        let mut engine = Engine::with_factory(
            Arc::new(move || {
                Session::new(SessionConfig {
                    zh_lexicon: Some(Arc::clone(&factory_lexicon)),
                    ..Default::default()
                })
            }),
            Some(dir.clone()),
        );
        engine.load_personal();
        hello(&mut engine);
        let id = engine.session_ids()[0];

        // 模擬這一節 session 內剛學到「井」；共用 store 仍是空的，
        // baseline 因此沒有 uni，Close 後檔案只會留下 tombstone。
        {
            let session = engine.local.sessions.get_mut(&id).unwrap();
            let mut store = session.personal().clone();
            writer::commit(
                &mut store,
                &[LearnOp::Hierarchy {
                    surface: "井".to_string(),
                    reading: "ㄐㄧㄥˇ".to_string(),
                    syllables: 1,
                    kind: HierarchyKind::Manual,
                }],
            );
            session.set_personal_store(store);
        }

        let keyboard = Keyboard::standard();
        for syllable in ht_core::zh::syllable::parse_reading("ㄐㄧㄥˇ") {
            for ch in keyboard.keys(&syllable).expect("音節有按鍵").chars() {
                engine.handle(Request::Key {
                    key: Key::char(ch, false),
                });
            }
        }
        engine.handle(Request::Key {
            key: Key::new(KeyCode::Down, None, false),
        });
        let Response::State { candidates, .. } = engine.handle(Request::Snapshot) else {
            panic!("Snapshot 應回 State");
        };
        assert_eq!(
            candidates.first().map(String::as_str),
            Some("井"),
            "學過的井要先出現才忘得掉"
        );
        engine.handle(Request::Key {
            key: Key::new(KeyCode::Delete, None, true),
        });
        let Response::State {
            preedit,
            candidates,
            ..
        } = engine.handle(Request::Snapshot)
        else {
            panic!("Snapshot 應回 State");
        };
        assert_eq!(preedit, "景", "忘記後畫面回到系統詞頻");
        assert_eq!(
            candidates.first().map(String::as_str),
            Some("景"),
            "被忘記的井不能再排第一"
        );
        engine.handle(Request::Close { session: id });

        let saved = PersonalStore::load(&dir.join("personal.json")).unwrap();
        assert!(
            saved.forgotten(LanguageId::Zh, "井"),
            "Close 後 personal.json 要留下 zh tombstone"
        );
        assert!(!saved.forgotten(LanguageId::Ja, "井"), "zh forget 不跨語言");
        assert!(!saved.uni.contains_key("井"), "忘記後不該留 uni 權重");
        assert!(!saved.is_learned("井"));

        // 重開只讀 personal.json；新 session 拿到的 seed 已有 tombstone。
        let reopen_lexicon = Arc::clone(&lexicon);
        let mut reopened = Engine::with_factory(
            Arc::new(move || {
                Session::new(SessionConfig {
                    zh_lexicon: Some(Arc::clone(&reopen_lexicon)),
                    ..Default::default()
                })
            }),
            Some(dir),
        );
        reopened.load_personal();
        assert!(reopened.personal_store().forgotten(LanguageId::Zh, "井"));
        assert!(!reopened.personal_store().is_learned("井"));
    }

    #[test]
    fn personal_flush_writes_prefixed_file_on_close() {
        let dir = temp_data_dir("close");
        let mut engine = Engine::with_factory(
            Arc::new(|| Session::new(SessionConfig::default())),
            Some(dir.clone()),
        );
        engine.set_personal_prefix("custom-personal");
        engine.load_personal();
        hello(&mut engine);
        let id = engine.session_ids()[0];
        {
            let session = engine.local.sessions.get_mut(&id).unwrap();
            let mut store = session.personal().clone();
            writer::commit(
                &mut store,
                &[LearnOp::Seed {
                    word: "關閉詞".to_string(),
                    units: 2.0,
                }],
            );
            session.set_personal_store(store);
        }
        engine.handle(Request::Close { session: id });

        let saved = PersonalStore::load(&dir.join("custom-personal.json")).unwrap();
        assert_eq!(saved.uni.get("關閉詞").copied(), Some(2.0));
    }

    #[test]
    fn health_reports_real_personal_state() {
        let dir = temp_data_dir("health");
        make_store("讀回詞")
            .save(&dir.join("personal.json"))
            .unwrap();
        let mut engine = Engine::with_factory(
            Arc::new(|| Session::new(SessionConfig::default())),
            Some(dir),
        );
        engine.load_personal();
        let Response::Health { info } = engine.handle(Request::Health) else {
            panic!("health 應回 Health");
        };
        assert!(info.personal_reset);
        assert_eq!(info.capabilities.get("personal_shared"), Some(&true));
        assert_eq!(info.capabilities.get("personal_persist"), Some(&true));
        assert_eq!(info.capabilities.get("personal_loaded"), Some(&true));
    }

    fn engine_with_settings(path: Option<PathBuf>) -> Engine {
        let goos = "linux";
        let loaded = config::load(path.as_deref(), None, goos);
        let effective = config::effective(&loaded.settings, &config::Overrides::default(), goos);
        let mut engine = Engine::new();
        engine.set_settings(effective, path, goos, config::Overrides::default());
        engine
    }

    /// ResetPersonal 重建 session 後要再套一次最新設定，不能退回啟動值。
    #[test]
    fn rebuilt_session_keeps_hot_reloaded_config() {
        let dir = temp_data_dir("epoch-config");
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"primary_language":"zh"}"#).unwrap();
        let mut engine = engine_with_settings(Some(path.clone()));
        hello(&mut engine);
        for ch in ['k', 'a'] {
            engine.handle(Request::Key {
                key: Key::char(ch, false),
            });
        }
        assert_ne!(engine.composition(), "か", "啟動設定是中文");

        // 真正熱重載：改檔案後 reload，再 ResetPersonal 重建 session。
        std::fs::write(&path, r#"{"primary_language":"ja"}"#).unwrap();
        engine.reload_settings().expect("熱重載設定");
        engine.handle(Request::ResetPersonal);
        for ch in ['k', 'a'] {
            engine.handle(Request::Key {
                key: Key::char(ch, false),
            });
        }
        assert_eq!(
            engine.composition(),
            "か",
            "重建 session 要套用熱重載後的 ja_only 設定"
        );
    }

    fn write_keybinds(path: &PathBuf, symbol: &str, emoji: &str) {
        let body =
            format!(r#"{{"keybinds":{{"symbol_menu":"{symbol}","emoji_palette":"{emoji}"}}}}"#);
        std::fs::write(path, body).unwrap();
    }

    fn handled(response: &Response) -> Option<bool> {
        match response {
            Response::State { handled, .. } => *handled,
            other => panic!("應該回 State，收到 {other:?}"),
        }
    }

    #[test]
    fn ctrl_alt_semicolon_opens_symbol_menu_through_keymap() {
        let mut engine = engine_with_settings(None);
        hello(&mut engine);
        let response = engine.handle(Request::Key {
            key: Key::char(';', false).with_ctrl().with_alt(),
        });
        assert_eq!(handled(&response), Some(true));
        let id = engine.current_session();
        assert!(
            engine.local.sessions[&id].menu_tab().is_some(),
            "引擎要真的開符號選單"
        );
    }

    #[test]
    fn unbound_alt_chord_is_not_handled() {
        let mut engine = engine_with_settings(None);
        hello(&mut engine);
        type_syllable(&mut engine, "ㄇㄚ");
        assert_eq!(engine.composition(), "ㄇㄚ");
        let response = engine.handle(Request::Key {
            key: Key::char('x', false).with_ctrl().with_alt(),
        });
        assert_eq!(handled(&response), Some(false));
        assert_eq!(
            engine.composition(),
            "ㄇㄚ",
            "未命中的 Alt 組合鍵不得改動組字"
        );
    }

    #[test]
    fn settings_reload_updates_revision_keymap_and_keeps_composition() {
        let dir = temp_data_dir("reload");
        let path = dir.join("settings.json");
        write_keybinds(&path, "ctrl+alt+,", "ctrl+alt+.");
        let mut engine = engine_with_settings(Some(path.clone()));
        hello(&mut engine);
        type_syllable(&mut engine, "ㄇㄚ");
        assert_eq!(engine.composition(), "ㄇㄚ");

        write_keybinds(&path, "ctrl+alt+s", "ctrl+alt+.");
        let revision = engine.reload_settings().expect("重載設定");
        assert_eq!(revision, 1);
        assert_eq!(engine.composition(), "ㄇㄚ", "熱重載不得清掉組字");

        let old = engine.handle(Request::Key {
            key: Key::char(',', false).with_ctrl().with_alt(),
        });
        assert_ne!(handled(&old), Some(true), "舊綁定不該再命中");
        let new = engine.handle(Request::Key {
            key: Key::char('s', false).with_ctrl().with_alt(),
        });
        assert_eq!(handled(&new), Some(true), "新綁定要立刻生效");

        let Response::Health { info } = engine.handle(Request::Health) else {
            panic!("health 應回 Health");
        };
        assert_eq!(info.settings_revision, 1);
        assert_eq!(info.bindings["symbol_menu"], "ctrl+alt+s");
        assert!(info.settings_error.is_none());
    }

    #[test]
    fn apply_settings_reloads_immediately() {
        let dir = temp_data_dir("apply");
        let path = dir.join("settings.json");
        write_keybinds(&path, "ctrl+alt+,", "ctrl+alt+.");
        let mut engine = engine_with_settings(Some(path.clone()));
        hello(&mut engine);

        write_keybinds(&path, "ctrl+alt+p", "ctrl+alt+.");
        let Response::Health { info } = engine.handle(Request::ApplySettings {
            settings: BTreeMap::new(),
        }) else {
            panic!("apply_settings 應回 Health");
        };
        assert_eq!(info.settings_revision, 1);
        assert_eq!(info.bindings["symbol_menu"], "ctrl+alt+p");

        let response = engine.handle(Request::Key {
            key: Key::char('p', false).with_ctrl().with_alt(),
        });
        assert_eq!(handled(&response), Some(true));
    }

    #[test]
    fn corrupt_reload_keeps_old_settings_and_reports_error() {
        let dir = temp_data_dir("reload-error");
        let path = dir.join("settings.json");
        write_keybinds(&path, "ctrl+alt+,", "ctrl+alt+.");
        let mut engine = engine_with_settings(Some(path.clone()));
        hello(&mut engine);
        engine.reload_settings().expect("第一次重載");

        std::fs::write(&path, b"{ not json").unwrap();
        assert!(engine.reload_settings().is_err());
        let Response::Health { info } = engine.handle(Request::Health) else {
            panic!("health 應回 Health");
        };
        assert_eq!(info.settings_revision, 1, "失敗不得 +1");
        assert_eq!(info.bindings["symbol_menu"], "ctrl+alt+,");
        assert!(info.settings_error.is_some());
    }

    #[test]
    fn bad_chord_reload_keeps_old_bindings_and_reports_error() {
        let dir = temp_data_dir("reload-bad-chord");
        let path = dir.join("settings.json");
        write_keybinds(&path, "ctrl+alt+s", "ctrl+alt+.");
        let mut engine = engine_with_settings(Some(path.clone()));
        hello(&mut engine);
        assert_eq!(engine.reload_settings().expect("第一次重載"), 1);

        // 合法 JSON，但 chord 沒有 ctrl／alt；熱重載必須保留舊表。
        write_keybinds(&path, "a", "shift+b");
        assert!(engine.reload_settings().is_err());

        let Response::Health { info } = engine.handle(Request::Health) else {
            panic!("health 應回 Health");
        };
        assert_eq!(info.settings_revision, 1, "失敗不得 +1");
        assert_eq!(info.bindings["symbol_menu"], "ctrl+alt+s");
        assert!(info.settings_error.is_some(), "要回報壞 chord");

        let old = engine.handle(Request::Key {
            key: Key::char('s', false).with_ctrl().with_alt(),
        });
        assert_eq!(handled(&old), Some(true), "舊 chord 仍要可用");
        let bad = engine.handle(Request::Key {
            key: Key::char('a', false),
        });
        assert_eq!(handled(&bad), Some(true), "一般按鍵仍由引擎吃掉");
        let Response::State { menu, .. } = &bad else {
            panic!("按鍵應回 State，得到 {bad:?}");
        };
        assert!(menu.is_none(), "壞 chord 不能被啟用成符號選單");
    }

    #[test]
    fn watcher_picks_up_change_made_during_startup_load() {
        let dir = temp_data_dir("startup-change");
        let path = dir.join("settings.json");
        write_keybinds(&path, "ctrl+alt+,", "ctrl+alt+.");
        // 模擬 main：設定檔在資料載入前先讀，戳記也那時就記下。
        let loaded = config::load(Some(&path), None, "linux");
        let effective = config::effective(&loaded.settings, &config::Overrides::default(), "linux");
        let mut engine = Engine::new();
        engine.set_settings(
            effective,
            Some(path.clone()),
            "linux",
            config::Overrides::default(),
        );
        engine.set_settings_stamp(loaded.stamp);

        // 資料載入的十幾秒內使用者改檔；watcher 起跑後要補上這一次。
        write_keybinds(&path, "ctrl+alt+shift+s", "ctrl+alt+.");
        engine.watch_settings();
        let deadline = Instant::now() + Duration::from_secs(3);
        while engine.settings_revision() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(engine.settings_revision(), 1, "啟動期間的變更不得漏掉");
        engine.handle(Request::Shutdown);
    }

    #[test]
    fn bound_chord_during_composition_opens_menu_without_committing() {
        let mut engine = engine_with_settings(None);
        hello(&mut engine);
        type_syllable(&mut engine, "ㄇㄚ");
        assert_eq!(engine.composition(), "ㄇㄚ");

        let response = engine.handle(Request::Key {
            key: Key::char(';', false).with_ctrl().with_alt(),
        });
        assert_eq!(handled(&response), Some(true));
        assert_eq!(engine.composition(), "ㄇㄚ", "快捷鍵不能先提交組字");
        let id = engine.current_session();
        assert!(engine.local.sessions[&id].menu_tab().is_some());
    }
}
