//! 引擎行程：stdio 或跨平台 local socket（Windows named pipe／Unix domain socket）。
//! 這是唯一的長期執行核心，wrapper 只透過 `ht-proto` 與它溝通。
//!
//! 用法：
//!
//! ```text
//! ht-engine --data <dir> [--settings <path>]
//!           [--neural <on|off>] [--socket <path>] [--max-frame <bytes>]
//!           [--max-connections <n>] [--personal-prefix <name>]
//! ht-engine --supervise [--socket <name>] [--supervisor-log <path>]
//!           [--instance <name>]
//! ```
//!
//! Windows 正式啟動與 autostart 都要用 `--supervise`，且**不帶** `--socket`：
//! 直接伺服模式沒給 `--socket` 會走 stdio，完全不開 pipe；監督模式的
//! `run_supervisor()` → `default_supervisor_socket()` 才會呼叫
//! `ht_transport::resolve_pipe_name()`，從完整 SID＋session 推出 `hachitype-<SID>-s<session>`，與
//! `ht-tsf` 一致。顯式 `--socket` 會跳過 SID 推導；要手動指定，必須同時把
//! `HT_IME_PIPE` 或 `HKCU\Software\hachitype\EnginePipe` 設成同一個值，讓兩端一致。
//!
//! 啟動時讀 `settings.json`（`--settings` 或資料根目錄），轉成
//! `SessionConfig`；CLI 參數優先於檔案。設定檔缺漏或壞掉只記警告，不讓引擎
//! 啟動失敗。`--print-settings` 印出生效後的設定後直接結束。
//!
//! `--supervise` 啟動常駐監督者：用同一支執行檔啟動子行程
//! `ht-engine --socket <name>`，子行程結束後依退避曲線重啟，並用
//! `Local\` 具名 mutex 保證每個使用者只有一個監督者（見 [`ht_engine::supervise`]）。
//!
//! `--allow-empty-data` 跳過資料載入，只用空 session，供協定測試與除錯；
//! 正式啟動仍要求 `--data` 或 `HT_DATA`。
//!
//! stdio 模式在所有平台都能跑。`--socket` 在 Windows 直接走 Win32
//! `CreateNamedPipeW`（見 [`pipe_listener`]），在 unix 走 interprocess 的 unix
//! domain socket；兩端的名稱解析共用 `ht_transport`。其他平台回報尚未實作。

#[cfg(windows)]
mod pipe_listener;

use std::ffi::OsString;
#[cfg(unix)]
use std::io::Write;
use std::io::{self, BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use ht_core::session::{Session, SessionConfig};
use ht_engine::config;
use ht_engine::loader::load_engine_data;
use ht_engine::supervise::{self, SupervisorConfig, SUPERVISOR_MUTEX_NAME};
use ht_engine::{
    engine_label, serve, Engine, SessionFactory, DEFAULT_MAX_CONNECTIONS, DEFAULT_PERSONAL_PREFIX,
};
use ht_proto::{DEFAULT_MAX_FRAME, MAX_FRAME_LIMIT, PROTOCOL_VERSION};
#[cfg(not(windows))]
use interprocess::local_socket::traits::Listener as _;
#[cfg(unix)]
use interprocess::local_socket::ListenerOptions;
#[cfg(unix)]
use interprocess::local_socket::{traits::Stream as _, ListenerNonblockingMode};

/// 啟動方式。
enum Transport {
    /// 標準輸入／輸出，開發期與整合測試用。
    Stdio,
    /// local socket：unix domain socket 或 named pipe，一次服務一個連線。
    Socket(PathBuf),
}

/// 選項是否吃一個值。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Arity {
    Flag,
    Value,
}

/// 命令列值的型別與解析方式。
trait ArgKind {
    type Value;
    const ARITY: Arity;

    fn parse(args: &[String], index: &mut usize, flag: &str) -> Result<Self::Value, String>;
    fn to_arg(value: &Self::Value) -> OsString;
    fn synopsis(flag: &str) -> String;

    fn help_line(flag: &str, help: &str) -> String {
        format!("{:<28} {}", Self::synopsis(flag), help)
    }
}

struct FlagKind;
impl ArgKind for FlagKind {
    type Value = bool;
    const ARITY: Arity = Arity::Flag;

    fn parse(_args: &[String], _index: &mut usize, _flag: &str) -> Result<bool, String> {
        Ok(true)
    }

    fn to_arg(_value: &bool) -> OsString {
        OsString::new()
    }

    fn synopsis(flag: &str) -> String {
        flag.to_string()
    }
}

struct PathKind;
impl ArgKind for PathKind {
    type Value = Option<PathBuf>;
    const ARITY: Arity = Arity::Value;

    fn parse(args: &[String], index: &mut usize, flag: &str) -> Result<Self::Value, String> {
        Ok(Some(PathBuf::from(value_of(args, index, flag)?)))
    }

    fn to_arg(value: &Self::Value) -> OsString {
        value
            .as_ref()
            .expect("轉給 child 的路徑必須有值")
            .as_os_str()
            .to_os_string()
    }

    fn synopsis(flag: &str) -> String {
        format!("{flag} <path>")
    }
}

struct SocketKind;
impl ArgKind for SocketKind {
    type Value = Option<PathBuf>;
    const ARITY: Arity = Arity::Value;

    fn parse(args: &[String], index: &mut usize, flag: &str) -> Result<Self::Value, String> {
        Ok(Some(PathBuf::from(value_of(args, index, flag)?)))
    }

    fn to_arg(value: &Self::Value) -> OsString {
        value
            .as_ref()
            .expect("轉給 child 的路徑必須有值")
            .as_os_str()
            .to_os_string()
    }

    fn synopsis(flag: &str) -> String {
        format!("{flag} <{}>", socket_value_name())
    }
}

struct OnOffKind;
impl ArgKind for OnOffKind {
    type Value = Option<bool>;
    const ARITY: Arity = Arity::Value;

    fn parse(args: &[String], index: &mut usize, flag: &str) -> Result<Self::Value, String> {
        let value = value_of(args, index, flag)?;
        Ok(Some(match value.as_str() {
            "on" => true,
            "off" => false,
            other => return Err(format!("--neural 只接受 on 或 off，收到 {other}")),
        }))
    }

    fn to_arg(value: &Self::Value) -> OsString {
        match value {
            Some(true) => "on".into(),
            _ => "off".into(),
        }
    }

    fn synopsis(flag: &str) -> String {
        format!("{flag} <on|off>")
    }
}

struct PrefixKind;
impl ArgKind for PrefixKind {
    type Value = String;
    const ARITY: Arity = Arity::Value;

    fn parse(args: &[String], index: &mut usize, flag: &str) -> Result<Self::Value, String> {
        let value = value_of(args, index, flag)?;
        if value.is_empty() || value.contains('/') || value.contains('\\') {
            return Err(format!(
                "--personal-prefix 必須是非空白的檔名前綴，收到 {value}"
            ));
        }
        Ok(value)
    }

    fn to_arg(value: &Self::Value) -> OsString {
        value.clone().into()
    }

    fn synopsis(flag: &str) -> String {
        format!("{flag} <name>")
    }
}

struct InstanceKind;
impl ArgKind for InstanceKind {
    type Value = String;
    const ARITY: Arity = Arity::Value;

    fn parse(args: &[String], index: &mut usize, flag: &str) -> Result<Self::Value, String> {
        let value = value_of(args, index, flag)?;
        if value.is_empty() || value.contains('/') || value.contains('\\') {
            return Err(format!("--instance 必須是非空白的實例名，收到 {value}"));
        }
        Ok(value)
    }

    fn to_arg(value: &Self::Value) -> OsString {
        value.clone().into()
    }

    fn synopsis(flag: &str) -> String {
        format!("{flag} <name>")
    }
}

struct MaxFrameKind;
impl ArgKind for MaxFrameKind {
    type Value = usize;
    const ARITY: Arity = Arity::Value;

    fn parse(args: &[String], index: &mut usize, flag: &str) -> Result<Self::Value, String> {
        let value = value_of(args, index, flag)?;
        let parsed: usize = value
            .parse()
            .map_err(|_| format!("--max-frame 需要正整數，收到 {value}"))?;
        if parsed == 0 || parsed > MAX_FRAME_LIMIT {
            return Err(format!(
                "--max-frame 必須介於 1 與 {MAX_FRAME_LIMIT} 之間，收到 {parsed}"
            ));
        }
        Ok(parsed)
    }

    fn to_arg(value: &Self::Value) -> OsString {
        value.to_string().into()
    }

    fn synopsis(flag: &str) -> String {
        format!("{flag} <bytes>")
    }
}

struct MaxConnectionsKind;
impl ArgKind for MaxConnectionsKind {
    type Value = usize;
    const ARITY: Arity = Arity::Value;

    fn parse(args: &[String], index: &mut usize, flag: &str) -> Result<Self::Value, String> {
        let value = value_of(args, index, flag)?;
        let parsed: usize = value
            .parse()
            .map_err(|_| format!("--max-connections 需要正整數，收到 {value}"))?;
        if parsed == 0 {
            return Err("--max-connections 必須大於 0".into());
        }
        Ok(parsed)
    }

    fn to_arg(value: &Self::Value) -> OsString {
        value.to_string().into()
    }

    fn synopsis(flag: &str) -> String {
        format!("{flag} <n>")
    }
}

/// 命令列選項表：`Options`、解析、child 轉發與 help 都由這份清單產生。
macro_rules! option_table {
    ($(
        $(#[$meta:meta])*
        $field:ident : $flag:literal, $kind:ty, $default:expr, $forward:expr, $help:expr;
    )*) => {
        struct Options {
            $(
                $(#[$meta])*
                $field: <$kind as ArgKind>::Value,
            )*
        }

        impl Default for Options {
            fn default() -> Self {
                Self {
                    $( $field: $default, )*
                }
            }
        }

        enum ParsedOptions {
            Options(Box<Options>),
            Help,
            Version,
        }

        impl Options {
            fn parse(args: &[String]) -> Result<ParsedOptions, String> {
                let mut options = Self::default();
                let mut index = 0;
                while index < args.len() {
                    let arg = args[index].as_str();
                    match arg {
                        "-h" | "--help" => return Ok(ParsedOptions::Help),
                        "-V" | "--version" => return Ok(ParsedOptions::Version),
                        $(
                            $flag => {
                                options.$field =
                                    <$kind as ArgKind>::parse(args, &mut index, $flag)?;
                            }
                        )*
                        other => return Err(format!("不認得的參數 {other}")),
                    }
                    index += 1;
                }
                Ok(ParsedOptions::Options(Box::new(options)))
            }
        }

        fn child_args(options: &Options, socket: &Path) -> Vec<OsString> {
            let mut args: Vec<OsString> = Vec::new();
            $(
                if $forward(options) {
                    args.push($flag.into());
                    if <$kind as ArgKind>::ARITY == Arity::Value {
                        args.push(<$kind as ArgKind>::to_arg(&options.$field));
                    }
                }
            )*
            args.push("--socket".into());
            args.push(socket.as_os_str().to_os_string());
            args
        }

        fn print_option_help() {
            $(
                println!("  {}", <$kind as ArgKind>::help_line($flag, $help));
            )*
        }
    };
}

option_table! {
    /// 資料根目錄；未指定時讀 `HT_DATA`。
    data: "--data", PathKind, None,
        |options: &Options| options.data.is_some(),
        "資料根目錄；未指定時讀 HT_DATA";
    /// 設定檔路徑。
    settings: "--settings", PathKind, None,
        |options: &Options| options.settings.is_some(),
        "設定檔；未指定時讀資料根目錄的 settings.json";
    /// 日文神經轉換開關。
    neural: "--neural", OnOffKind, None,
        |options: &Options| options.neural.is_some(),
        "日文神經轉換；預設由設定檔的 ja_neural_mode 決定";
    /// 跳過資料載入。
    allow_empty_data: "--allow-empty-data", FlagKind, false,
        |options: &Options| options.allow_empty_data,
        "不載入資料，只用空 session（測試／除錯用）";
    /// 個人學習資料目錄。
    personal_dir: "--personal-dir", PathKind, None,
        |options: &Options| options.personal_dir.is_some(),
        "個人學習資料目錄；預設同 --settings 的目錄";
    /// 個人資料檔名前綴。
    personal_prefix: "--personal-prefix", PrefixKind, DEFAULT_PERSONAL_PREFIX.to_string(),
        |options: &Options| options.personal_prefix != DEFAULT_PERSONAL_PREFIX,
        "個人資料檔名前綴，預設 personal";
    /// 單一訊框上限。
    max_frame: "--max-frame", MaxFrameKind, DEFAULT_MAX_FRAME,
        |_options: &Options| true,
        MAX_FRAME_HELP;
    /// 同時連線數上限。
    max_connections: "--max-connections", MaxConnectionsKind, DEFAULT_MAX_CONNECTIONS,
        |options: &Options| options.max_connections != DEFAULT_MAX_CONNECTIONS,
        "同時連線上限，預設 64";
    /// local socket 路徑或 pipe 名稱。
    socket: "--socket", SocketKind, None,
        |_options: &Options| false,
        SOCKET_HELP_TEXT;
    /// 印出生效後的設定後結束。
    print_settings: "--print-settings", FlagKind, false,
        |_options: &Options| false,
        "印出生效後的設定（JSON）後結束";
    /// 常駐監督者。
    supervise: "--supervise", FlagKind, false,
        |_options: &Options| false,
        "常駐監督子行程，結束後依退避曲線重啟";
    /// 監督者 log 路徑。
    supervisor_log: "--supervisor-log", PathKind, None,
        |_options: &Options| false,
        "監督者 log 路徑（預設 %LOCALAPPDATA%\\hachitype\\supervisor.log）";
    /// 監督者實例名。
    instance: "--instance", InstanceKind, DEFAULT_INSTANCE.to_string(),
        |_options: &Options| false,
        "監督者實例名，預設 main（影響鎖與 log 檔名）";
    /// 要求監督者結束。
    stop: "--stop", FlagKind, false,
        |_options: &Options| false,
        "要求目前的監督者結束（升級／反安裝用）";
    /// 驗證執行中的 binary。
    verify_running: "--verify-running", FlagKind, false,
        |_options: &Options| false,
        "確認執行中的監督者與這個執行檔是同一顆 binary";
}

impl Options {
    /// 由 `--socket` 決定傳輸方式；沒給就是 stdio。
    fn transport(&self) -> Transport {
        match &self.socket {
            Some(path) => Transport::Socket(path.clone()),
            None => Transport::Stdio,
        }
    }
}

/// 已發行的預設實例名。非預設值才會改鎖名與 log 檔名。
const DEFAULT_INSTANCE: &str = "main";

/// 監督者的鎖名：實例名＋session（ST-15／ST-17）。
///
/// pipe 名稱已含 session，每個 session 需要自己的監督者與引擎；鎖名
/// 若仍是帳號範圍，第二個 session 的監督者會被第一個擋下、TIP 連到
/// 沒有引擎的 pipe。取不到 session（非 Windows）時不加後綴。
/// 舊版（無 session 後綴）的監督者由 `supervise::run` 的 legacy
/// 接手路徑停止，升級不會留下孤兒。
fn supervisor_lock_name(instance: &str) -> String {
    supervisor_lock_name_for(instance, ht_transport::current_session_id())
}

fn supervisor_lock_name_for(instance: &str, session_id: Option<u32>) -> String {
    let base = if instance == DEFAULT_INSTANCE {
        SUPERVISOR_MUTEX_NAME.to_string()
    } else {
        format!("{SUPERVISOR_MUTEX_NAME}-{instance}")
    };
    match session_id {
        Some(session) => format!("{base}-s{session}"),
        None => base,
    }
}

/// 命令列解析結果。
enum Parsed {
    Run(Box<Options>),
    /// 要求監督者結束，不啟動引擎。
    Stop(Box<Options>),
    /// 驗證執行中的監督者與這個執行檔是同一個 binary。
    Verify(Box<Options>),
    Help,
    Version,
}

fn main() {
    // release profile 是 panic = unwind（DLL 靠 catch_unwind 保宿主，見
    // ht_platform::panic_hook 模組註解）；執行檔 panic 時由 hook 記一行 log
    // 後 abort，不印 backtrace。
    ht_platform::install_panic_hook("ht-engine");

    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = match parse_args(&args) {
        Ok(Parsed::Run(options)) => *options,
        Ok(Parsed::Stop(options)) => {
            if let Err(err) = stop_engine(&options) {
                eprintln!("ht-engine --stop: {err:#}");
                std::process::exit(1);
            }
            return;
        }
        Ok(Parsed::Verify(options)) => {
            if let Err(err) = verify_running(&options) {
                eprintln!("ht-engine --verify-running: {err:#}");
                std::process::exit(1);
            }
            return;
        }
        Ok(Parsed::Help) => {
            print_usage();
            return;
        }
        Ok(Parsed::Version) => {
            println!(
                "ht-engine {}（協定 {}）",
                env!("CARGO_PKG_VERSION"),
                PROTOCOL_VERSION
            );
            return;
        }
        Err(message) => {
            eprintln!("ht-engine: {message}");
            print_usage_to_stderr();
            std::process::exit(2);
        }
    };

    if let Err(err) = run(options) {
        eprintln!("ht-engine: {err:#}");
        std::process::exit(1);
    }
}

/// 外殼需要的能力旗標。
///
/// `output_simplified_live` 只在真的載入 OpenCC tw2s 轉換器時出現；缺席時
/// 不寫入 `false`，讓 ht-tsf 維持預設，不顯示一顆按了沒反應的開關。
/// `has_bigram` 一律回報，安裝 smoke 用它確認載入的是 bigram 資料包。
fn build_shell_caps(
    toggle_key: &str,
    has_zhconv: bool,
    has_bigram: bool,
) -> std::collections::BTreeMap<String, bool> {
    let mut caps = std::collections::BTreeMap::new();
    caps.insert(
        "left_shift".to_string(),
        toggle_key == "both" || toggle_key == "left",
    );
    caps.insert(
        "right_shift".to_string(),
        toggle_key == "both" || toggle_key == "right",
    );
    caps.insert("has_bigram".to_string(), has_bigram);
    // 日文能力：資料包一律含日文解碼器。外殼據此送 F6–F10／Convert，
    // 不必先有 legacy 的 `japanese` 輸入模式。
    caps.insert("japanese".to_string(), true);
    caps.insert("convert_keys".to_string(), true);
    caps.insert("clause_display".to_string(), true);
    caps.insert("live_conversion".to_string(), true);
    if has_zhconv {
        caps.insert("output_simplified_live".to_string(), true);
    }
    caps
}

fn run(options: Options) -> anyhow::Result<()> {
    log::debug!("啟動 {}（協定 {}）", engine_label(), PROTOCOL_VERSION);
    if options.supervise {
        return run_supervisor(&options);
    }
    let goos = config::platform_goos();
    let data_dir = data_dir_from_env(options.data.clone());
    let loaded = config::load(options.settings.as_deref(), data_dir.as_deref(), goos);
    for warning in &loaded.warnings {
        log::warn!("設定：{warning}");
    }
    let overrides = config::Overrides {
        neural: options.neural,
    };
    let effective = config::effective(&loaded.settings, &overrides, goos);
    if options.print_settings {
        println!("{}", loaded.print_json(&effective)?);
        return Ok(());
    }
    log::info!(
        "設定：模式 {}、選字 {}、候選 {}、混打 {}、前文脈 {}",
        config::mode_str(effective.mode),
        if effective.neural {
            "neural"
        } else {
            "statistical"
        },
        effective.max_candidates,
        effective.mixed_input,
        effective.document_context
    );
    // T4：每條連線在 worker thread 裡用自己的 factory 建 Session，避免在
    // thread 間移動非 Send 的 Session／SessionConfig。
    // 個人學習資料要寫在使用者自己的目錄。以前這裡直接用資料根目錄
    // （安裝後是 `C:\ProgramData\hachitype\data`），一般使用者沒有寫入權，
    // 引擎每次載入都回「存取被拒 (os error 5)」，連帶讓請求失敗、連線被關掉。
    let personal_dir = if options.allow_empty_data {
        None
    } else {
        resolve_personal_dir(&options)
    };
    let data_root = if options.allow_empty_data {
        None
    } else {
        Some(data_dir.clone().ok_or_else(missing_data_dir)?)
    };
    // 外殼（ht-tsf）只認 health 的 `info[name] == "true"`。少了這些旗標它會退回
    // 保守預設：左 Shift 不切換（預設 left_shift=false）、狀態列的「輸出簡體字」
    // 按了沒反應（simplified_live=false）。`effective` 之後會被 factory 的
    // closure 移走，所以先在這裡算好。
    let mut shell_caps = build_shell_caps(&effective.toggle_key, false, false);
    let mut default_simplified = false;
    let start_mode = effective.start_mode.clone();
    let factory: SessionFactory = if let Some(dir) = &data_root {
        log::debug!("資料根目錄：{}", dir.display());
        let data = Arc::new(
            load_engine_data(dir).with_context(|| format!("載入資料失敗：{}", dir.display()))?,
        );
        let has_bigram = data.zh.lm.as_ref().is_some_and(|lm| lm.bigrams() > 0);
        // 只有真的載入 tw2s 轉換器才宣告能力；否則狀態列會出現一顆假開關。
        shell_caps = build_shell_caps(&effective.toggle_key, data.zhconv.is_some(), has_bigram);
        if data.zhconv.is_some() {
            default_simplified = effective.output_simplified;
        }
        log::info!(
            "載入 {} 個注音詞條{}，日文解碼器就緒",
            data.zh.lexicon.len(),
            if has_bigram { "（含 bigram）" } else { "" }
        );
        // 資料載入完成、開始接受連線之前先跑一次第一鍵會走的路徑。冷啟動的
        // 66～73ms 來自第一次解碼、第一次 zh-select 推論與 mmap 分頁；在
        // 這裡先付掉，使用者按下的第一個鍵才不會突然變慢。這段必須在
        // listener 建立前完成：外殼的 health／hello 有 1 秒逾時，預熱本身
        // 的量測目標是 300ms 以內，遠低於逾期門檻。
        let base_config = data.session_config(effective.mode);
        let warm_config = config::session_config(base_config.clone(), &effective);
        let prewarm = data.prewarm(&warm_config);
        log::info!("{}", prewarm.log_line());
        // session 建立在 Engine::open_session 裡會從全行程共用的 PersonalStore
        // 灌入快照，因此工廠本身不需要碰個人資料；它只負責建立空白 session。
        // 熱重載後新開的 session 會由 open_session 再套一次最新設定。
        let effective_for_factory = effective.clone();
        let mode = effective.mode;
        Arc::new(move || {
            let base = data.session_config(mode);
            Session::new(config::session_config(base, &effective_for_factory))
        })
    } else {
        log::info!("--allow-empty-data：不載入資料，使用空 session（僅測試用）");
        let effective_for_factory = effective.clone();
        Arc::new(move || {
            Session::new(config::session_config(
                SessionConfig::default(),
                &effective_for_factory,
            ))
        })
    };
    if let Some(path) = &loaded.path {
        log::info!("設定檔：{}", path.display());
    }
    let mut engine = Engine::with_factory(factory, personal_dir);
    engine.set_max_connections(options.max_connections);
    engine.set_settings(effective, loaded.path.clone(), goos, overrides);
    engine.set_settings_stamp(loaded.stamp);
    engine.watch_settings();
    engine.set_extra_caps(shell_caps);
    engine.set_start_mode(start_mode);
    engine.set_default_output_simplified(default_simplified);
    if options.personal_prefix != DEFAULT_PERSONAL_PREFIX {
        log::info!("個人資料檔名前綴：{}", options.personal_prefix);
    }
    engine.set_personal_prefix(options.personal_prefix.clone());
    engine.load_personal();
    match options.transport() {
        Transport::Stdio => {
            let stdin = io::stdin();
            let stdout = io::stdout();
            let mut input = BufReader::new(stdin.lock());
            let mut output = BufWriter::new(stdout.lock());
            serve(&mut engine, &mut input, &mut output, options.max_frame)
                .context("stdio 迴圈失敗")?;
            log::debug!("stdio 結束");
            Ok(())
        }
        Transport::Socket(path) => serve_socket(&engine, &path, options.max_frame),
    }
}

/// 啟動監督者，讓引擎常駐並在子行程結束後自動重啟。
fn run_supervisor(options: &Options) -> anyhow::Result<()> {
    if options.print_settings {
        bail!("--supervise 不能與 --print-settings 併用");
    }
    let (socket, pipe_warning) = match options.transport() {
        Transport::Socket(path) => (path, None),
        Transport::Stdio => supervisor_socket_with_warning(),
    };
    let instance = options.instance.clone();
    let log_path = options
        .supervisor_log
        .clone()
        .unwrap_or_else(|| default_supervisor_log_for(&instance));
    let program = std::env::current_exe().context("取得目前的執行檔路徑失敗")?;
    let mut config = SupervisorConfig::new(program, child_args(options, &socket), socket, log_path);
    // 解析發生在 supervisor log 開檔之前，先帶進 config 讓 run_with() 補寫。
    config.pipe_warning = pipe_warning;
    // 平行建置：新舊引擎的監督者不能搶同一把鎖，否則第二個永遠回 AlreadyRunning。
    config.lock_name = supervisor_lock_name(&instance);

    match supervise::run(&config) {
        Ok(()) => Ok(()),
        // 第二個實例（例如登入時 Run key 觸發兩次）不算錯誤。
        Err(supervise::Error::AlreadyRunning { name }) => {
            log::info!("監督者已在執行（{name}），這次啟動直接結束");
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

/// `--stop`：先要求監督者優雅結束，真的不回應才送 `Shutdown` 存檔並強制結束。
fn stop_engine(options: &Options) -> anyhow::Result<()> {
    let lock = supervisor_lock_name(&options.instance);
    let socket = match options.transport() {
        Transport::Socket(path) => path,
        Transport::Stdio => default_supervisor_socket(),
    };
    supervise::stop(&lock, &socket).with_context(|| format!("停止引擎失敗（{lock}）"))?;
    println!("ht-engine: 引擎已結束（{lock}）");
    Ok(())
}

/// `--verify-running`：確認單例鎖的持有者與這個執行檔是同一顆 binary。
///
/// 安裝器在啟動引擎後執行這一步。只看「有沒有行程」不夠：升級時舊行程還在，
/// 新引擎會因為單例鎖直接退出，使用者要到下次登入才換得掉。
fn verify_running(options: &Options) -> anyhow::Result<()> {
    let lock = supervisor_lock_name(&options.instance);
    let current =
        supervise::SupervisorIdentity::current().context("讀取自己的版本與 SHA-256 失敗")?;
    let deadline = Instant::now() + Duration::from_secs(30);
    // 舊引擎還在跑、新引擎正在接手時會先看到舊身分；這不是最終結果，
    // 保留最後一次差異，等到期限再決定成敗。
    let mut mismatch: Option<String> = None;
    loop {
        match supervise::InstanceLock::acquire(&lock) {
            Ok(guard) => {
                // 鎖拿得到代表沒有監督者在跑；丟掉後繼續等它啟動。
                drop(guard);
            }
            Err(supervise::Error::AlreadyRunning { .. }) => {
                if let Some(running) = supervise::read_identity(&lock) {
                    if running.matches_build(&current) {
                        println!(
                            "ht-engine: 執行中的引擎已驗證（pid {}，版本 {}）",
                            running.pid, running.version
                        );
                        return Ok(());
                    }
                    mismatch = Some(format!(
                        "pid {}、版本 {}、sha {}…；預期版本 {}、sha {}…",
                        running.pid,
                        running.version,
                        short_sha(&running.exe_sha256),
                        current.version,
                        short_sha(&current.exe_sha256)
                    ));
                }
            }
            Err(err) => return Err(anyhow::Error::new(err).context("檢查引擎單例鎖失敗")),
        }
        if Instant::now() >= deadline {
            if let Some(detail) = mismatch {
                bail!(
                    "30 秒內執行中的引擎仍是不同 binary：{detail}。請回報安裝 log 的 supervisor.log。"
                );
            }
            bail!("30 秒內沒有看到執行中的引擎（{lock}）；請確認 ht-engine 已啟動");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn short_sha(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// 個人學習資料目錄：`--personal-dir` > `--settings` 的目錄 > 平台預設。
///
/// 平台預設是 `%LOCALAPPDATA%\hachitype`（Windows）或 `$XDG_STATE_HOME/hachitype`
/// （其他）。回 `None` 代表取不到可用目錄，個人化功能關閉而不是寫到共用資料夾。
fn resolve_personal_dir(options: &Options) -> Option<PathBuf> {
    if let Some(dir) = &options.personal_dir {
        return Some(dir.clone());
    }
    if let Some(parent) = options.settings.as_ref().and_then(|path| path.parent()) {
        if !parent.as_os_str().is_empty() {
            return Some(parent.to_path_buf());
        }
    }
    default_personal_dir()
}

/// 平台預設的使用者資料目錄。
fn default_personal_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
        return Some(PathBuf::from(dir).join("hachitype"));
    }
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME") {
        return Some(PathBuf::from(dir).join("hachitype"));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state/hachitype"))
}

/// 監督模式的預設 socket。Windows 用與 TSF 共用的 pipe 名稱規則。
///
/// 名稱由 `ht-transport` 解析：`HT_IME_PIPE` > `HKCU\Software\hachitype\EnginePipe` >
/// `hachitype-<SID 尾段>`；取不到 SID 時退回 `hachitype`，警告由 supervisor log
/// 開檔後補寫。
#[cfg(windows)]
fn default_supervisor_socket() -> PathBuf {
    supervisor_socket_with_warning().0
}

/// Windows 監督模式的預設 pipe；警告暫存給 supervisor log 補寫。
#[cfg(windows)]
fn supervisor_socket_with_warning() -> (PathBuf, Option<String>) {
    let resolved = ht_engine::supervisor_pipe_name();
    (PathBuf::from(resolved.name), resolved.warning)
}

/// 非 Windows 平台沒有 pipe 名稱解析警告。
#[cfg(not(windows))]
fn supervisor_socket_with_warning() -> (PathBuf, Option<String>) {
    (default_supervisor_socket(), None)
}

/// 監督模式的預設 socket；優先放 `XDG_RUNTIME_DIR`。
#[cfg(unix)]
fn default_supervisor_socket() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    dir.join("hachitype-engine.sock")
}

/// 其他平台沒有 socket 傳輸，仍回傳一個名稱讓錯誤早點出現。
#[cfg(not(any(unix, windows)))]
fn default_supervisor_socket() -> PathBuf {
    PathBuf::from("hachitype-engine.sock")
}

/// 監督者 log 的預設位置：`%LOCALAPPDATA%\hachitype\supervisor.log`，其他平台用
/// `XDG_STATE_HOME` 或 `~/.local/state`。非預設實例用 `supervisor-<instance>.log`。
fn default_supervisor_log_for(instance: &str) -> PathBuf {
    let file = if instance == DEFAULT_INSTANCE {
        "supervisor.log".to_string()
    } else {
        format!("supervisor-{instance}.log")
    };
    if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(dir).join("hachitype").join(file);
    }
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME") {
        return PathBuf::from(dir).join("hachitype").join(file);
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("hachitype")
            .join(file);
    }
    std::env::temp_dir().join("hachitype").join(file)
}

/// Windows 在 `path` 對應的 named pipe 上監聽，直接呼叫 `CreateNamedPipeW`。
///
/// SDDL 授權目前使用者 SID 與兩個 AppContainer SID（刻意開放 Terminal／UWP）；
/// 不流經 `interprocess`，因此避開它複製含 `G:` 的 SDDL 時回
/// ERROR_INVALID_OWNER (1307) 的 bug。
/// T4 起每條連線一個 worker thread，共用同一份 engine registry。
#[cfg(windows)]
fn serve_socket(engine: &Engine, path: &Path, max_frame: usize) -> anyhow::Result<()> {
    pipe_listener::serve(engine, path, max_frame)
}

/// 在 `path` 對應的 unix domain socket 上監聽；T4 起每條連線一個 worker
/// thread，共用同一份 registry。listener 設為 nonblocking，每 50ms 輪一次，
/// 讓 drain／Shutdown 在沒有新連線時也能結束 accept 迴圈。
#[cfg(unix)]
fn serve_socket(engine: &Engine, path: &Path, max_frame: usize) -> anyhow::Result<()> {
    use std::thread;

    let name = ht_transport::socket_name(path)?;
    let options = ListenerOptions::new().name(ht_transport::ns_name(&name)?);
    let listener = options
        .create_sync()
        .with_context(|| format!("監聽 local socket 失敗：{name}"))?;
    listener
        .set_nonblocking(ListenerNonblockingMode::Accept)
        .context("設定 nonblocking accept 失敗")?;
    log::info!("ht-engine 監聽 local socket {name}（多連線）");

    loop {
        match listener.accept() {
            Ok(stream) => {
                // TODO(security): 這裡還沒有驗證 peer 身分。任何能連上 socket
                // 的行程都能送 reset_personal／shutdown；目前唯一的防線是
                // socket 目錄權限（0700）。使用者定案先不做，要做時在 accept
                // 後用 SO_PEERCRED 比對 uid（macOS 用 LOCAL_PEERCRED／
                // getpeereid），不符就關閉連線並寫 log。
                match engine.try_accept() {
                    None => {
                        // 超過 --max-connections：直接關閉新連線，既有 worker
                        // 與 session 不受影響。stream 在這裡 drop。
                    }
                    Some(connection) => {
                        log::debug!("接受 local socket 連線");
                        // interprocess 的 Stream 不暴露 raw fd，改用 receive
                        // timeout：worker 每 250ms 醒來一次檢查全域收線旗標，
                        // drain／Shutdown 因此能即時收掉所有連線，不必 async
                        // runtime。
                        stream
                            .set_recv_timeout(Some(Duration::from_millis(250)))
                            .context("設定 socket receive timeout 失敗")?;
                        let spawned =
                            thread::Builder::new()
                                .name("ht-engine-conn".into())
                                .spawn(move || {
                                    let mut view = connection.into_engine();
                                    let mut input = BufReader::new(&stream);
                                    let mut output = BufWriter::new(&stream);
                                    if let Err(err) =
                                        serve(&mut view, &mut input, &mut output, max_frame)
                                    {
                                        log::warn!("連線結束：{err}");
                                    }
                                    if let Err(err) = output.flush() {
                                        log::warn!("寫出最後一個回應失敗：{err}");
                                    }
                                    view.finish_connection();
                                });
                        if let Err(err) = spawned {
                            log::warn!("衍生連線 worker 失敗：{err}");
                        }
                    }
                }
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                log::warn!("接受連線失敗：{err}");
                thread::sleep(Duration::from_millis(50));
            }
        }
        if engine.is_shutdown() || engine.is_drain_done() {
            log::debug!("行程結束旗標已設定，離開 accept 迴圈");
            break;
        }
    }

    Ok(())
}

/// 既不是 unix 也不是 Windows 的平台沒有 socket 傳輸，明確回報錯誤而不是 panic。
#[cfg(not(any(unix, windows)))]
fn serve_socket(_engine: &Engine, _path: &Path, _max_frame: usize) -> anyhow::Result<()> {
    bail!("這個平台不支援 --socket，只能使用 stdio 模式")
}

fn parse_args(args: &[String]) -> Result<Parsed, String> {
    let options = match Options::parse(args)? {
        ParsedOptions::Help => return Ok(Parsed::Help),
        ParsedOptions::Version => return Ok(Parsed::Version),
        ParsedOptions::Options(options) => *options,
    };

    if options.stop && options.verify_running {
        return Err("--stop 與 --verify-running 不能同時使用".into());
    }
    if options.stop && options.supervise {
        return Err("--stop 不能與 --supervise 併用".into());
    }
    if options.verify_running && options.supervise {
        return Err("--verify-running 不能與 --supervise 併用".into());
    }
    let options = Box::new(options);
    if options.stop {
        Ok(Parsed::Stop(options))
    } else if options.verify_running {
        Ok(Parsed::Verify(options))
    } else {
        Ok(Parsed::Run(options))
    }
}

/// `--data` 未指定時退回 `HT_DATA`；兩者都沒有回傳 `None`。
fn data_dir_from_env(explicit: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        return Some(dir);
    }
    let value = std::env::var_os("HT_DATA")?;
    if value.is_empty() {
        None
    } else {
        Some(PathBuf::from(value))
    }
}

/// 沒有資料根目錄時的啟動錯誤。
fn missing_data_dir() -> anyhow::Error {
    anyhow::anyhow!("沒有指定 --data，且 HT_DATA 未設定；請用 --data <dir> 指向資料根目錄")
}

fn value_of(args: &[String], index: &mut usize, flag: &str) -> Result<String, String> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("{flag} 需要一個值"))
}

/// `--socket` 的說明文字與值名稱依平台而不同。
#[cfg(unix)]
const SOCKET_HELP_TEXT: &str = "改用 local socket（unix domain socket），一次服務一個連線";
/// Windows 的 `--socket` 是 named pipe 名稱或路徑。
#[cfg(windows)]
const SOCKET_HELP_TEXT: &str = "改用本機 named pipe（\\\\.\\pipe\\<name>），一次服務一個連線";
/// 其他平台沒有 socket 傳輸。
#[cfg(not(any(unix, windows)))]
const SOCKET_HELP_TEXT: &str = "這個平台不支援，目前只支援 stdio";

#[cfg(windows)]
fn socket_value_name() -> &'static str {
    "name"
}
#[cfg(not(windows))]
fn socket_value_name() -> &'static str {
    "path"
}

/// `--max-frame` 的說明文字；預設與上限都來自協定常數。
const MAX_FRAME_HELP: &str = "單一訊框上限，預設 1048576，最大 8388608";

fn print_usage() {
    println!(
        "ht-engine {}（協定 {}）\n\n\
         用法：\n  ht-engine --data <dir> [--settings <path>]\n\
         \x20           [--neural <on|off>] [--socket <path>] [--max-frame <bytes>]\n\
         \x20           [--max-connections <n>] [--personal-prefix <name>]\n\
\x20 ht-engine --supervise [--socket <name>] [--supervisor-log <path>]\n\
\x20           [--instance <name>]\n\
\x20 ht-engine --stop [--instance <name>] [--socket <name>]\n\
\x20 ht-engine --verify-running [--instance <name>]\n\n\
         選項：",
        env!("CARGO_PKG_VERSION"),
        PROTOCOL_VERSION
    );
    print_option_help();
    println!("  -h, --help                 顯示說明");
    println!("  -V, --version              顯示版本");
}

fn print_usage_to_stderr() {
    eprintln!(
        "用法：ht-engine --data <dir> [--settings <path>] [--personal-dir <dir>] [--neural <on|off>] [--socket <path>] [--max-frame <bytes>] [--max-connections <n>] [--personal-prefix <name>]\n\
         \x20     ht-engine --supervise [--socket <name>] [--supervisor-log <path>] [--instance <name>]\n\
         \x20     ht-engine --stop [--instance <name>]\n\
         \x20     ht-engine --verify-running [--instance <name>]"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(words: &[&str]) -> Result<Parsed, String> {
        let args: Vec<String> = words.iter().map(|word| word.to_string()).collect();
        parse_args(&args)
    }

    /// 只有載入 OpenCC 轉換器時才宣告 `output_simplified_live`。
    #[test]
    fn shell_caps_only_advertise_simplified_with_converter() {
        let without = build_shell_caps("both", false, false);
        assert_eq!(without.get("left_shift"), Some(&true));
        assert_eq!(without.get("right_shift"), Some(&true));
        assert_eq!(without.get("has_bigram"), Some(&false));
        assert!(
            !without.contains_key("output_simplified_live"),
            "沒有轉換器時不得宣告能力旗標"
        );

        let with = build_shell_caps("left", true, true);
        assert_eq!(with.get("left_shift"), Some(&true));
        assert_eq!(with.get("right_shift"), Some(&false));
        assert_eq!(with.get("has_bigram"), Some(&true));
        assert_eq!(with.get("output_simplified_live"), Some(&true));
        // 日文能力只由 capability 宣告；外殼不再需要 legacy `japanese` 模式。
        assert_eq!(with.get("japanese"), Some(&true));
        assert_eq!(with.get("convert_keys"), Some(&true));
        assert_eq!(with.get("clause_display"), Some(&true));
    }

    /// 移除的功能不能再從 health 廣告能力；外殼不該有機會重新打開它。
    #[test]
    fn health_does_not_advertise_removed_caps_lock_english() {
        for toggle in ["both", "left", "right", "none"] {
            let caps = build_shell_caps(toggle, true, true);
            assert!(
                !caps.contains_key("caps_lock_english"),
                "{toggle}: 已移除的 Caps Lock 英文能力不該回報"
            );
        }
    }

    #[test]
    fn stop_and_verify_are_separate_modes() {
        assert!(matches!(parse(&["--stop"]), Ok(Parsed::Stop(_))));
        assert!(matches!(
            parse(&["--verify-running"]),
            Ok(Parsed::Verify(_))
        ));
        assert!(matches!(
            parse(&["--stop", "--instance", "next"]),
            Ok(Parsed::Stop(_))
        ));
        assert!(parse(&["--stop", "--verify-running"]).is_err());
        assert!(parse(&["--stop", "--supervise"]).is_err());
        assert!(parse(&["--verify-running", "--supervise"]).is_err());
    }

    #[test]
    fn defaults_to_stdio_with_one_mib_frames() {
        let Ok(Parsed::Run(options)) = parse(&[]) else {
            panic!("預設應該直接執行");
        };
        assert!(matches!(options.transport(), Transport::Stdio));
        assert_eq!(options.max_frame, 1 << 20);
        assert!(options.data.is_none(), "資料目錄由 HT_DATA 或 --data 決定");
        assert!(options.settings.is_none(), "設定檔由資料根目錄決定");
        assert_eq!(options.neural, None, "神經轉換預設由設定檔決定");
        assert!(!options.print_settings);
        assert!(!options.allow_empty_data, "預設不可跳過資料載入");
        assert_eq!(options.personal_prefix, DEFAULT_PERSONAL_PREFIX);
        assert_eq!(options.instance, DEFAULT_INSTANCE);
    }

    /// 個人資料目錄不能落在資料根目錄：安裝後那是 `C:\ProgramData`，一般
    /// 使用者沒有寫入權，引擎每次載入都回「存取被拒 (os error 5)」。
    #[test]
    fn personal_dir_follows_settings_and_override() {
        // 用 `/` 分隔：測試在 Linux 與 Windows 都要跑得過。
        let Ok(Parsed::Run(options)) = parse(&[
            "--data",
            "/srv/hachitype/data",
            "--settings",
            "/home/user/.local/state/hachitype/settings.json",
        ]) else {
            panic!("應該解析成功");
        };
        assert_eq!(
            resolve_personal_dir(&options),
            Some(PathBuf::from("/home/user/.local/state/hachitype")),
            "沒有 --personal-dir 時要跟 --settings 同一個目錄"
        );

        let Ok(Parsed::Run(options)) = parse(&[
            "--data",
            "/srv/hachitype/data",
            "--settings",
            "/home/user/.local/state/hachitype/settings.json",
            "--personal-dir",
            "/var/tmp/ht-personal",
        ]) else {
            panic!("應該解析成功");
        };
        assert_eq!(
            resolve_personal_dir(&options),
            Some(PathBuf::from("/var/tmp/ht-personal")),
            "--personal-dir 優先"
        );
    }

    /// 監督者要把 `--personal-dir` 轉給子行程，否則子行程會退回資料根目錄。
    #[test]
    fn supervisor_forwards_personal_dir() {
        let Ok(Parsed::Run(options)) = parse(&[
            "--data",
            r"C:\ProgramData\hachitype\data",
            "--personal-dir",
            r"D:\ht-personal",
            "--supervise",
        ]) else {
            panic!("應該解析成功");
        };
        let args: Vec<String> = child_args(&options, std::path::Path::new("hachitype-1001"))
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--personal-dir" && pair[1] == r"D:\ht-personal"),
            "子行程參數要含 --personal-dir：{args:?}"
        );
    }

    /// 自訂個人資料前綴與監督者實例名要照原樣解析，影響 log 與鎖名。
    #[test]
    fn custom_prefix_and_instance_are_parsed() {
        let Ok(Parsed::Run(options)) = parse(&[
            "--personal-prefix",
            "custom-personal",
            "--instance",
            "custom-instance",
            "--supervise",
        ]) else {
            panic!("應該解析成功");
        };
        assert_eq!(options.personal_prefix, "custom-personal");
        assert_eq!(options.instance, "custom-instance");
        assert!(options.supervise);
        assert_eq!(
            default_supervisor_log_for(&options.instance)
                .file_name()
                .unwrap(),
            "supervisor-custom-instance.log"
        );
        assert_eq!(
            supervisor_lock_name_for(&options.instance, None),
            format!("{SUPERVISOR_MUTEX_NAME}-custom-instance")
        );
        assert_eq!(
            supervisor_lock_name_for(&options.instance, Some(2)),
            format!("{SUPERVISOR_MUTEX_NAME}-custom-instance-s2")
        );
        assert_eq!(
            supervisor_lock_name_for(DEFAULT_INSTANCE, Some(1)),
            format!("{SUPERVISOR_MUTEX_NAME}-s1")
        );
    }

    #[test]
    fn allow_empty_data_is_parsed() {
        let Ok(Parsed::Run(options)) = parse(&["--allow-empty-data"]) else {
            panic!("應該解析成功");
        };
        assert!(options.allow_empty_data);
    }

    #[test]
    fn data_is_parsed() {
        let Ok(Parsed::Run(options)) = parse(&["--data", "/data/root"]) else {
            panic!("應該解析成功");
        };
        assert_eq!(options.data, Some(PathBuf::from("/data/root")));
    }

    #[test]
    fn settings_neural_and_print_are_parsed() {
        let Ok(Parsed::Run(options)) = parse(&[
            "--settings",
            "/cfg/settings.json",
            "--neural",
            "off",
            "--print-settings",
        ]) else {
            panic!("應該解析成功");
        };
        assert_eq!(options.settings, Some(PathBuf::from("/cfg/settings.json")));
        assert_eq!(options.neural, Some(false));
        assert!(options.print_settings);
    }

    #[test]
    fn bad_neural_value_fails() {
        let Err(err) = parse(&["--neural", "maybe"]) else {
            panic!("不認得的值應該失敗");
        };
        assert!(err.contains("on 或 off"), "錯誤應列出可用值：{err}");
    }

    /// `--mode` 四值一義且文件描述的行為不存在，已從引擎命令列移除。
    #[test]
    fn removed_input_mode_flag_is_rejected() {
        let Err(err) = parse(&["--mode", "mixed"]) else {
            panic!("--mode 已移除，不該解析成功");
        };
        assert!(err.contains("--mode"), "錯誤要指出不認得的參數：{err}");
    }

    #[test]
    fn explicit_data_dir_wins_over_environment() {
        let dir = data_dir_from_env(Some(PathBuf::from("/explicit"))).unwrap();
        assert_eq!(dir, PathBuf::from("/explicit"));
    }

    #[test]
    fn socket_and_max_frame_are_parsed() {
        let Ok(Parsed::Run(options)) = parse(&["--max-frame", "4096", "--socket", "/tmp/x.sock"])
        else {
            panic!("應該解析成功");
        };
        assert_eq!(options.max_frame, 4096);
        match options.transport() {
            Transport::Socket(path) => assert_eq!(path, PathBuf::from("/tmp/x.sock")),
            Transport::Stdio => panic!("應該是 socket 模式"),
        }
    }

    #[test]
    fn max_frame_over_hard_limit_is_rejected() {
        let limit = MAX_FRAME_LIMIT.to_string();
        assert!(
            parse(&["--max-frame", limit.as_str()]).is_ok(),
            "上限本身應可用"
        );
        let over = (MAX_FRAME_LIMIT + 1).to_string();
        let Err(err) = parse(&["--max-frame", over.as_str()]) else {
            panic!("超過 8 MiB 應拒絕啟動");
        };
        assert!(err.contains(&limit), "錯誤要寫出上限：{err}");
    }

    #[test]
    fn max_connections_is_parsed_and_defaults_to_64() {
        let Ok(Parsed::Run(options)) = parse(&[]) else {
            panic!("應該解析成功");
        };
        assert_eq!(options.max_connections, DEFAULT_MAX_CONNECTIONS);
        let Ok(Parsed::Run(options)) = parse(&["--max-connections", "3"]) else {
            panic!("應該解析成功");
        };
        assert_eq!(options.max_connections, 3);
        assert!(parse(&["--max-connections", "0"]).is_err());
    }

    #[test]
    fn bad_arguments_fail() {
        assert!(parse(&["--max-frame", "0"]).is_err());
        assert!(parse(&["--max-frame"]).is_err());
        assert!(parse(&["--nope"]).is_err());
        assert!(parse(&["--socket"]).is_err());
        assert!(parse(&["--settings"]).is_err());
        assert!(parse(&["--supervisor-log"]).is_err());
    }

    #[test]
    fn supervise_and_log_path_are_parsed() {
        let Ok(Parsed::Run(options)) = parse(&["--supervise", "--supervisor-log", "/tmp/s.log"])
        else {
            panic!("應該解析成功");
        };
        assert!(options.supervise);
        assert_eq!(options.supervisor_log, Some(PathBuf::from("/tmp/s.log")));
    }

    #[test]
    fn supervise_forwards_child_options() {
        let Ok(Parsed::Run(options)) = parse(&[
            "--supervise",
            "--data",
            "/data",
            "--neural",
            "off",
            "--allow-empty-data",
            "--max-frame",
            "4096",
        ]) else {
            panic!("應該解析成功");
        };
        let args = child_args(&options, Path::new("/tmp/engine.sock"));
        let args: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            vec![
                "--data",
                "/data",
                "--neural",
                "off",
                "--allow-empty-data",
                "--max-frame",
                "4096",
                "--socket",
                "/tmp/engine.sock",
            ]
        );
    }

    /// E5 的 child 轉發順序與逐字內容：除了已移除的 `--mode`，每個可轉發的
    /// 旗標都照舊，且預設值不會被多帶。
    #[test]
    fn child_args_keep_the_existing_order_and_values() {
        let Ok(Parsed::Run(options)) = parse(&[
            "--supervise",
            "--data",
            "/data",
            "--settings",
            "/cfg/settings.json",
            "--neural",
            "on",
            "--allow-empty-data",
            "--personal-dir",
            "/personal",
            "--personal-prefix",
            "next",
            "--max-frame",
            "4096",
            "--max-connections",
            "3",
        ]) else {
            panic!("應該解析成功");
        };
        let args: Vec<String> = child_args(&options, Path::new("/tmp/engine.sock"))
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            vec![
                "--data",
                "/data",
                "--settings",
                "/cfg/settings.json",
                "--neural",
                "on",
                "--allow-empty-data",
                "--personal-dir",
                "/personal",
                "--personal-prefix",
                "next",
                "--max-frame",
                "4096",
                "--max-connections",
                "3",
                "--socket",
                "/tmp/engine.sock",
            ]
        );
    }

    #[test]
    fn supervise_rejects_print_settings() {
        let Ok(Parsed::Run(options)) = parse(&["--supervise", "--print-settings"]) else {
            panic!("應該解析成功");
        };
        let err = run_supervisor(&options).expect_err("不可併用");
        assert!(
            err.to_string().contains("--print-settings"),
            "錯誤應說明衝突：{err}"
        );
    }

    /// 既不是 unix 也不是 Windows 的平台的 `--socket` 必須回傳明確錯誤，不能 panic。
    #[cfg(not(any(unix, windows)))]
    #[test]
    fn socket_mode_reports_unsupported_platform() {
        let mut engine = Engine::new();
        let err = serve_socket(&mut engine, Path::new("engine.sock"), DEFAULT_MAX_FRAME)
            .expect_err("這個平台不該啟動 socket");
        assert!(
            err.to_string().contains("不支援 --socket"),
            "錯誤訊息應說明平台不支援：{err}"
        );
    }
}
