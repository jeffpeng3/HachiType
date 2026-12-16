//! 引擎連線：真子行程（stdio framing）與 in-process `Engine::handle` 兩種後端。
//!
//! 兩者都走 [`ht_proto::Request`]／[`ht_proto::Response`] 的 JSON 形狀，回應
//! 一律先 `validate()`；差別只在傳輸：
//!
//! - [`ProcessBackend`]：spawn 真 `ht-engine --data <root> --settings <tmp>
//!   --personal-dir <tmp>`，用 [`ht_proto::write_message`]／`read_message`
//!   的 4-byte 長度前綴 JSON 訊框讀寫。引擎啟動參數與 `ht-engine` 正式路徑
//!   相同（`--neural` 也照 fixture settings 傳）。啟動設定（`neural`、
//!   `learning`、`personal_seed`）相同的 case 共用一顆常駐引擎：每個 case
//!   仍走 `Close`→`Hello` 拿新 session、`ResetPersonal` 清學習資料（debug
//!   build 的引擎載入資料要幾十秒，`run-all` 不該每個檔重載）。
//! - [`InProcessBackend`]：同一個行程裡 `ht_engine::loader::load_engine_data`
//!   ＋`Engine::with_factory`＋`Engine::handle`，設定仍經過同一份
//!   `config::load`／`effective`／`session_config`，請求與回應仍做一次
//!   JSON 序列化往返（形狀與 wire 相同）。很快，適合大量 fixture；資料只
//!   載入一次。
//!
//! 兩者都先握手（`Hello`）再依 fixture 設定送 `ResetPersonal`；session 收線
//! 送 `Close`。personal 目錄一律建在暫存目錄（`<tmp>/ht-replay-*`），結束
//! 時刪除，不碰使用者資料或 repo。

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ht_core::session::Session as CoreSession;
use ht_engine::loader::{load_engine_data, EngineData};
use ht_engine::{config, Engine, SessionFactory};
use ht_proto::message::{read_message, write_message};
use ht_proto::{HostEvent, HostFrame, Request, Response, DEFAULT_MAX_FRAME, PROTOCOL_VERSION};
use ht_testdata::token::acquire_engine_token;

use crate::fixture::FixtureSettings;

/// 本行程已建過的暫存目錄序號；目錄名帶 pid，同一台機器多個行程也不會撞。
static CASE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 引擎連線：一個請求換一個回應。
pub trait Transport {
    /// 送一個請求並讀回回應（回應已通過 `validate()`）。
    fn request(&mut self, request: Request) -> Result<Response, String>;
}

/// 一個 case 的暫存目錄：`settings.json`、空白的（或 seed 複製來的）`personal/`。
pub struct CaseDir {
    dir: PathBuf,
    settings: PathBuf,
    personal: PathBuf,
}

impl CaseDir {
    /// 建一個隔離的 case 目錄。
    ///
    /// `settings.json` 是 [`pinned_settings`]：把會影響 host frame 的設定寫
    /// 死（不讀使用者設定檔、也不依平台預設，例如 `toggle_key` 在 Linux 是
    /// `right`、Windows 是 `both`）。`neural` 不在這份檔裡：子行程走
    /// `--neural`、in-process 走 `Overrides.neural`，同一份值。
    /// `seed` 有值時把內容複製進 `personal/`。
    pub fn prepare(
        settings: &FixtureSettings,
        seed: Option<&Path>,
        tag: &str,
    ) -> Result<Self, String> {
        let tag: String = tag
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .take(40)
            .collect();
        let dir = std::env::temp_dir().join(format!(
            "ht-replay-{}-{}-{tag}",
            std::process::id(),
            CASE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)
            .map_err(|err| format!("建不了暫存目錄 {}：{err}", dir.display()))?;
        let personal = dir.join("personal");
        std::fs::create_dir_all(&personal)
            .map_err(|err| format!("建不了個人資料目錄 {}：{err}", personal.display()))?;
        if let Some(seed) = seed {
            copy_dir(seed, &personal)?;
        }
        let settings_path = dir.join("settings.json");
        let json = pinned_settings(settings);
        let text = serde_json::to_string_pretty(&json).expect("settings.json 序列化") + "\n";
        std::fs::write(&settings_path, text)
            .map_err(|err| format!("寫不了 {}：{err}", settings_path.display()))?;
        Ok(Self {
            dir,
            settings: settings_path,
            personal,
        })
    }

    /// `settings.json` 路徑。
    pub fn settings_path(&self) -> &Path {
        &self.settings
    }

    /// 個人資料目錄。
    pub fn personal_dir(&self) -> &Path {
        &self.personal
    }

    /// case 目錄本身。
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for CaseDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 寫進 case `settings.json` 的固定設定。
///
/// 這些欄位決定 host frontend 的行為（路由、中英切換、標點、日文 lane），
/// 兩邊後端都讀同一份 `EffectiveSettings`。常數名稱來自 `ht-settings`，不
/// 另外抄字串；`ja_learning` 依 fixture settings，`neural` 由上層的
/// `--neural`／`Overrides.neural` 決定。
fn pinned_settings(settings: &FixtureSettings) -> serde_json::Value {
    use ht_settings::settings as s;
    serde_json::json!({
        "ja_learning": settings.learning,
        "ja_conversion": s::JA_CONVERSION_LIVE,
        "toggle_key": s::TOGGLE_RIGHT,
        "start_mode": s::START_ZHUYIN,
        "document_context": true,
        "punctuation": false,
        "ctrl_punctuation": true,
        "zhuyin_error_hint": true,
        "cjk_latin_space": false,
        "emoji_shortcut": "equals",
        "shift_symbol_halfwidth": false,
        "all_symbols_halfwidth": false,
        "selection_keys": s::SELECT_DIGITS,
    })
}

/// 遞迴複製目錄內容（personal seed 用）。
fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    let entries =
        std::fs::read_dir(from).map_err(|err| format!("讀不到 {}：{err}", from.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("讀不到 {} 的目錄項目：{err}", from.display()))?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        let kind = entry
            .file_type()
            .map_err(|err| format!("讀不到 {} 的型別：{err}", source.display()))?;
        if kind.is_dir() {
            std::fs::create_dir_all(&target)
                .map_err(|err| format!("建不了 {}：{err}", target.display()))?;
            copy_dir(&source, &target)?;
        } else {
            std::fs::copy(&source, &target)
                .map_err(|err| format!("複製不了 {}：{err}", source.display()))?;
        }
    }
    Ok(())
}

/// 引擎後端：每個 case 開一條新連線。
pub trait Backend {
    /// 依 fixture 設定開一條新連線。
    ///
    /// `seed` 是 `settings.personal_seed` 解析後的目錄；`tag` 用來命名暫存
    /// 目錄（方便除錯）。
    fn open(
        &mut self,
        settings: &FixtureSettings,
        seed: Option<&Path>,
        tag: &str,
    ) -> Result<Box<dyn Transport>, String>;
}

/// 真 `ht-engine` 子行程（依啟動設定共用）。
pub struct ProcessBackend {
    engine: PathBuf,
    data: PathBuf,
    verbose: bool,
    /// 啟動設定 → 常駐子行程。設定相同的 case 共用（每 case 仍是新 session）。
    processes: HashMap<String, Rc<RefCell<EngineProcess>>>,
}

impl Default for ProcessBackend {
    fn default() -> Self {
        Self {
            engine: PathBuf::new(),
            data: PathBuf::new(),
            verbose: false,
            processes: HashMap::new(),
        }
    }
}

impl ProcessBackend {
    /// 用指定的引擎執行檔與資料根目錄。
    pub fn new(engine: PathBuf, data: PathBuf) -> Self {
        Self {
            engine,
            data,
            ..Self::default()
        }
    }

    /// 除錯輸出：開啟時引擎 stderr 直接接到本行程 stderr（預設收進 case 目錄）。
    pub fn set_verbose(&mut self, verbose: bool) {
        self.verbose = verbose;
    }

    /// 引擎執行檔。
    pub fn engine(&self) -> &Path {
        &self.engine
    }

    /// 資料根目錄。
    pub fn data(&self) -> &Path {
        &self.data
    }

    /// 這個 case 的啟動設定 key（只含影響引擎啟動的欄位）。
    fn process_key(settings: &FixtureSettings, seed: Option<&Path>) -> String {
        format!(
            "neural={:?};learning={};seed={}",
            settings.neural,
            settings.learning,
            seed.map(|path| path.display().to_string())
                .unwrap_or_default()
        )
    }

    /// spawn 一顆新引擎（含它自己的 case 目錄）。
    fn spawn_process(
        &self,
        settings: &FixtureSettings,
        seed: Option<&Path>,
        tag: &str,
    ) -> Result<EngineProcess, String> {
        let case = CaseDir::prepare(settings, seed, tag)?;
        let stderr_path = case.dir().join("engine.stderr");
        let stderr: Stdio = if self.verbose {
            Stdio::inherit()
        } else {
            let file = std::fs::File::create(&stderr_path)
                .map_err(|err| format!("開不了 {}：{err}", stderr_path.display()))?;
            Stdio::from(file)
        };
        let mut command = Command::new(&self.engine);
        command
            .arg("--data")
            .arg(&self.data)
            .arg("--settings")
            .arg(case.settings_path())
            .arg("--personal-dir")
            .arg(case.personal_dir());
        if let Some(neural) = settings.neural {
            command
                .arg("--neural")
                .arg(if neural { "on" } else { "off" });
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr);
        let mut token = acquire_engine_token();
        let mut child = command
            .spawn()
            .map_err(|err| format!("啟動引擎失敗（{}）：{err}", self.engine.display()))?;
        token.watch(child.id());
        let stdin = child.stdin.take().ok_or("引擎沒有 stdin")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("引擎沒有 stdout")?);
        Ok(EngineProcess {
            child,
            stdin: Some(stdin),
            stdout,
            stderr: stderr_path,
            _case: case,
            _token: Some(token),
        })
    }
}

/// 一條 `ht-engine` stdio 連線（共用子行程，Rc 由後端持有）。
pub struct EngineProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    /// 引擎 stderr 的落檔位置（case 目錄裡的 `engine.stderr`）。
    stderr: PathBuf,
    /// 子行程結束後才刪的 case 目錄：欄位宣告順序重要——Drop::drop 先收子
    /// 行程，欄位才開始 drop，所以目錄刪除時引擎已經結束。內容不直接讀，
    /// 只靠 Drop 收掉。
    _case: CaseDir,
    /// 引擎令牌：同時活著的引擎數不超過 `HT_TEST_TOKENS`（見
    /// `docs/port/testing.md`）。drop 時等這顆引擎結束才放手。
    _token: Option<ht_testdata::token::EngineToken>,
}

fn engine_bin_name() -> &'static str {
    if cfg!(windows) {
        "ht-engine.exe"
    } else {
        "ht-engine"
    }
}

/// `ht-engine` 執行檔在 workspace 的哪幾個位置。
///
/// `manifest_dir` 是 `crates/ht-replay`（`env!("CARGO_MANIFEST_DIR")`），往上
/// 兩層是 repo 根；`target_dir` 是 `CARGO_TARGET_DIR`（有設就用它，相對路徑
/// 以 repo 根解析）。`debug` 與 `release` 都列；`CARGO_BUILD_TARGET` 有設時
/// 再加上 `<target>/<triple>/{debug,release}`。純函式，單元測試不碰環境。
pub fn workspace_engine_candidates(
    manifest_dir: &Path,
    target_dir: Option<&Path>,
    build_target: Option<&str>,
) -> Vec<PathBuf> {
    let root = match manifest_dir.ancestors().nth(2) {
        Some(root) => root,
        None => manifest_dir,
    };
    let base = match target_dir {
        Some(target) if target.is_absolute() => target.to_path_buf(),
        Some(target) => root.join(target),
        None => root.join("target"),
    };
    let name = engine_bin_name();
    let mut out = Vec::new();
    for profile in ["debug", "release"] {
        out.push(base.join(profile).join(name));
    }
    if let Some(triple) = build_target.filter(|triple| !triple.is_empty()) {
        for profile in ["debug", "release"] {
            out.push(base.join(triple).join(profile).join(name));
        }
    }
    out
}

/// 找 `ht-engine` 執行檔。
///
/// 順序：
/// 1. `explicit`（`--engine <path>`）
/// 2. `HT_ENGINE_BIN`
/// 3. 執行檔往上 8 層的 `<dir>/ht-engine`：標準 cargo 的
///    `target/<profile>/deps/` 與本機 mbx 的
///    `target/<profile>/build/<pkg>/<hash>/out/` 都涵蓋（mbx 會把測試執行檔
///    放到 `build/` 底下，test binary 在 `target/debug/ht-engine` 的五層之下）
/// 4. workspace 的 `target/{debug,release}/ht-engine`（由 `CARGO_MANIFEST_DIR`
///    推 repo 根，`CARGO_TARGET_DIR` 有設就用它）：執行檔不在 target 內時也
///    找得到
///
/// 都找不到才回錯；訊息說清楚要建哪支。
pub fn locate_engine(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        return Err(format!("--engine 指定的執行檔不存在：{}", path.display()));
    }
    if let Some(path) = std::env::var_os("HT_ENGINE_BIN") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!(
            "HT_ENGINE_BIN 指定的執行檔不存在：{}",
            path.display()
        ));
    }
    let name = engine_bin_name();
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(8) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let build_target = std::env::var("CARGO_BUILD_TARGET").ok();
    for candidate in workspace_engine_candidates(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        target_dir.as_deref(),
        build_target.as_deref(),
    ) {
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "找不到 {name}：用 --engine 或 HT_ENGINE_BIN 指定，或先建它（`cargo build -p ht-engine --bin ht-engine`；`cargo nextest run --workspace` 也會建 workspace 的全部 bin）"
    ))
}

/// 共用子行程的連線 handle。
struct SharedProcess {
    process: Rc<RefCell<EngineProcess>>,
}

impl Transport for SharedProcess {
    fn request(&mut self, request: Request) -> Result<Response, String> {
        let mut process = self.process.borrow_mut();
        process.request(request)
    }
}

impl Backend for ProcessBackend {
    fn open(
        &mut self,
        settings: &FixtureSettings,
        seed: Option<&Path>,
        tag: &str,
    ) -> Result<Box<dyn Transport>, String> {
        if !self.data.is_dir() {
            return Err(format!(
                "資料根目錄不存在：{}（--data／HT_TESTDATA／HT_DATA）",
                self.data.display()
            ));
        }
        let key = Self::process_key(settings, seed);
        if let Some(process) = self.processes.get(&key) {
            if process.borrow_mut().alive() {
                return Ok(Box::new(SharedProcess {
                    process: Rc::clone(process),
                }));
            }
            // 子行程已經結束（例如上一個 case 讓它掛了）：收掉重建。
            self.processes.remove(&key);
        }
        let process = Rc::new(RefCell::new(self.spawn_process(settings, seed, tag)?));
        self.processes.insert(key, Rc::clone(&process));
        Ok(Box::new(SharedProcess { process }))
    }
}

impl EngineProcess {
    /// 子行程還在不在（`try_wait` 回 `Ok(None)`）。
    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// 引擎 stderr 的尾端（失敗訊息用）。
    fn stderr_tail(&self) -> String {
        let Ok(bytes) = std::fs::read(&self.stderr) else {
            return String::new();
        };
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        let start = lines.len().saturating_sub(8);
        lines[start..].join(" | ")
    }
}

impl Transport for EngineProcess {
    fn request(&mut self, request: Request) -> Result<Response, String> {
        let stdin = self.stdin.as_mut().ok_or("引擎連線已關閉")?;
        if let Err(err) = write_message(stdin, &request, DEFAULT_MAX_FRAME)
            .and_then(|()| stdin.flush().map_err(Into::into))
        {
            let tail = self.stderr_tail();
            return Err(format!(
                "寫入請求失敗：{err}{}",
                if tail.is_empty() {
                    String::new()
                } else {
                    format!("（引擎 stderr：{tail}）")
                }
            ));
        }
        match read_message::<_, Response>(&mut self.stdout, DEFAULT_MAX_FRAME) {
            Ok(Some(reply)) => {
                reply
                    .validate()
                    .map_err(|err| format!("回應未通過 validate：{err}"))?;
                Ok(reply)
            }
            Ok(None) => {
                let tail = self.stderr_tail();
                Err(format!(
                    "引擎在回應前關閉了連線{}",
                    if tail.is_empty() {
                        String::new()
                    } else {
                        format!("（引擎 stderr：{tail}）")
                    }
                ))
            }
            Err(err) => Err(format!("讀取回應失敗：{err}")),
        }
    }
}

impl Drop for EngineProcess {
    fn drop(&mut self) {
        // 先關 stdin（引擎讀到 EOF 自己收線），等子行程結束，欄位才開始 drop
        // （令牌、case 目錄）。等太久就收掉，不留孤兒行程。
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
    }
}

/// in-process 引擎後端：資料只載入一次，每個 case 新的 `Engine`。
pub struct InProcessBackend {
    data: Arc<EngineData>,
}

impl InProcessBackend {
    /// 載入資料根目錄（同 `ht-engine --data`）。
    pub fn load(data_root: &Path) -> Result<Self, String> {
        let data = load_engine_data(data_root)
            .map_err(|err| format!("載入引擎資料失敗（{}）：{err}", data_root.display()))?;
        Ok(Self {
            data: Arc::new(data),
        })
    }
}

impl Backend for InProcessBackend {
    fn open(
        &mut self,
        settings: &FixtureSettings,
        seed: Option<&Path>,
        tag: &str,
    ) -> Result<Box<dyn Transport>, String> {
        let case = CaseDir::prepare(settings, seed, tag)?;
        // 與 ht-engine main 的 startup 同一份路徑：讀 settings.json、算
        // EffectiveSettings，再由 factory 用 session_config 建 session。
        let goos = config::platform_goos();
        let loaded = config::load(Some(case.settings_path()), None, goos);
        let overrides = config::Overrides {
            neural: settings.neural,
        };
        let effective = config::effective(&loaded.settings, &overrides, goos);
        let data = Arc::clone(&self.data);
        let effective_for_factory = effective.clone();
        let factory: SessionFactory = Arc::new(move || {
            let base = data.session_config(effective_for_factory.mode);
            CoreSession::new(config::session_config(base, &effective_for_factory))
        });
        let mut engine = Engine::with_factory(factory, Some(case.personal_dir().to_path_buf()));
        engine.set_settings(effective, loaded.path.clone(), goos, overrides);
        engine.load_personal();
        Ok(Box::new(InProcessTransport {
            engine,
            _case: case,
        }))
    }
}

/// in-process 引擎的連線：請求與回應都走一次 JSON 往返，形狀與 wire 相同。
pub struct InProcessTransport {
    engine: Engine,
    _case: CaseDir,
}

impl Transport for InProcessTransport {
    fn request(&mut self, request: Request) -> Result<Response, String> {
        let text =
            serde_json::to_string(&request).map_err(|err| format!("請求序列化失敗：{err}"))?;
        let parsed: Request = serde_json::from_str(&text)
            .map_err(|err| format!("協定 Request 反序列化失敗：{err}"))?;
        let response = self.engine.handle(parsed);
        response
            .validate()
            .map_err(|err| format!("回應未通過 validate：{err}"))?;
        let reply_text =
            serde_json::to_string(&response).map_err(|err| format!("回應序列化失敗：{err}"))?;
        serde_json::from_str(&reply_text).map_err(|err| format!("回應 JSON 形狀錯誤：{err}"))
    }
}

/// 一條已握手的引擎 session：負責 `Hello`／`ResetPersonal`／`Close`。
pub struct EngineSession {
    transport: Box<dyn Transport>,
    session_id: u64,
}

impl EngineSession {
    /// 握手（`Hello`），需要時送 `ResetPersonal` 清空學習資料。
    pub fn connect(
        mut transport: Box<dyn Transport>,
        reset_personal: bool,
    ) -> Result<Self, String> {
        let hello = transport
            .request(Request::Hello {
                protocol: PROTOCOL_VERSION,
                client: "ht-replay".to_string(),
            })
            .map_err(|err| format!("握手失敗：{err}"))?;
        let session_id = match hello {
            Response::Ready {
                session, engine, ..
            } => {
                log_verbose(&format!("引擎就緒：{engine}（session {session}）"));
                session
            }
            other => return Err(format!("握手回應不是 Ready：{other:?}")),
        };
        let mut session = Self {
            transport,
            session_id,
        };
        if reset_personal {
            match session.request(Request::ResetPersonal)? {
                Response::Acknowledged { .. } => {}
                other => return Err(format!("ResetPersonal 回應不是 Acknowledged：{other:?}")),
            }
        }
        Ok(session)
    }

    /// 送一個請求。
    pub fn request(&mut self, request: Request) -> Result<Response, String> {
        self.transport.request(request)
    }

    /// 送一個 host 事件，回傳決策與畫面。
    pub fn host(&mut self, event: HostEvent) -> Result<HostFrame, String> {
        match self.request(Request::Host { event })? {
            Response::Host { frame } => Ok(*frame),
            Response::Error { code, message } => Err(format!("引擎回錯誤 {code:?}：{message}")),
            other => Err(format!("host 事件得到非 Host 回應：{other:?}")),
        }
    }
}

impl Drop for EngineSession {
    fn drop(&mut self) {
        let _ = self.transport.request(Request::Close {
            session: self.session_id,
        });
    }
}

/// `HT_REPLAY_VERBOSE` 開啟時印到 stderr（不進 stdout 報表）。
pub fn log_verbose(line: &str) {
    if std::env::var_os("HT_REPLAY_VERBOSE").is_some() {
        eprintln!("[ht-replay] {line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_engine_candidates_cover_the_repo_target() {
        let manifest = Path::new("/repo/crates/ht-replay");
        let name = engine_bin_name();
        let candidates = workspace_engine_candidates(manifest, None, None);
        assert!(candidates.contains(&PathBuf::from(format!("/repo/target/debug/{name}"))));
        assert!(candidates.contains(&PathBuf::from(format!("/repo/target/release/{name}"))));
        // 標準 cargo：測試執行檔在 target/<profile>/deps/，往上兩層就是候選。
        // mbx：測試執行檔在 target/<profile>/build/<pkg>/<hash>/out/，往上五層。
        let expected = PathBuf::from(format!("/repo/target/debug/{name}"));
        for suffix in [
            "debug/deps/engine_e2e-1234",
            "debug/build/ht-replay/4f90989698fe8d1b/out/engine_e2e-4f90989698fe8d1b",
        ] {
            let exe = PathBuf::from(format!("/repo/target/{suffix}"));
            let mut found = None;
            for dir in exe.ancestors().skip(1).take(8) {
                let candidate = dir.join(name);
                if candidate == expected {
                    found = Some(candidate);
                    break;
                }
            }
            assert!(found.is_some(), "{suffix} 要能往上找到 target/debug/{name}");
        }
    }

    #[test]
    fn workspace_engine_candidates_honor_the_target_env() {
        let manifest = Path::new("/repo/crates/ht-replay");
        let name = engine_bin_name();
        let absolute = workspace_engine_candidates(manifest, Some(Path::new("/elsewhere/t")), None);
        assert_eq!(
            absolute.first().map(PathBuf::as_path),
            Some(Path::new(&format!("/elsewhere/t/debug/{name}")))
        );
        let relative = workspace_engine_candidates(manifest, Some(Path::new("out-target")), None);
        assert_eq!(
            relative.first().map(PathBuf::as_path),
            Some(Path::new(&format!("/repo/out-target/debug/{name}")))
        );
        let triple = workspace_engine_candidates(manifest, None, Some("x86_64-unknown-linux-gnu"));
        assert!(triple.contains(&PathBuf::from(format!(
            "/repo/target/x86_64-unknown-linux-gnu/debug/{name}"
        ))));
    }

    #[test]
    fn this_worktree_manifest_points_at_a_repo_root() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(
            manifest.ends_with("crates/ht-replay"),
            "{}",
            manifest.display()
        );
        let candidates = workspace_engine_candidates(manifest, None, None);
        let first = candidates.first().expect("至少一個候選");
        assert!(
            first.ends_with(Path::new("target").join("debug").join(engine_bin_name())),
            "{}",
            first.display()
        );
        assert!(first.starts_with(manifest.ancestors().nth(2).unwrap()));
    }
}
