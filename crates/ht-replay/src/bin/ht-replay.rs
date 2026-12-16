//! `ht-replay`：開發期 replay／fixture CLI（dev-only，`--features dev` 才建）。
//!
//! ```text
//! ht-replay run <fixture>...            [--engine <path>] [--data <dir>] [--in-process] [--quiet]
//! ht-replay run-all <dir-or-fixture>... [--engine <path>] [--data <dir>] [--in-process] [--quiet]
//! ht-replay repl                        [--engine <path>] [--data <dir>] [--in-process]
//!                                       [--neural on|off] [--learning on|off] [--driver adapter|raw]
//!                                       [--record] [--name <name>]
//! ht-replay trace <trace.json|jsonl>... [--engine <path>] [--data <dir>] [--in-process]
//! ht-replay validate <fixture>...
//! ```
//!
//! 資料根目錄：`--data` > `HT_TESTDATA` > `HT_DATA` > repo 兄弟目錄
//! `hachitype-data`。引擎執行檔：`--engine` > `HT_ENGINE_BIN` > 執行檔旁的
//! `target/<profile>/ht-engine`。`--in-process` 走 `Engine::handle`（快、無
//! 子行程），其餘走真 `ht-engine` 子行程（stdio framing）。

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{anyhow, Context};

use ht_replay::{
    fixtures_in_dir, locate_engine, run_fixture, run_trace, Backend, Driver, DriverMode,
    EngineSession, Fixture, FixtureSettings, InProcessBackend, ProcessBackend, Repl, ReplOptions,
    Trace,
};

const USAGE: &str = "\
ht-replay：開發期 replay／fixture runner（dev-only）

用法：
  ht-replay run <fixture>...            [--engine <path>] [--data <dir>] [--in-process] [--quiet]
  ht-replay run-all <dir-or-fixture>... [--engine <path>] [--data <dir>] [--in-process] [--quiet]
  ht-replay repl                        [--engine <path>] [--data <dir>] [--in-process]
                                        [--neural on|off] [--learning on|off]
                                        [--driver adapter|raw] [--record] [--name <name>]
  ht-replay trace <trace.json|jsonl>... [--engine <path>] [--data <dir>] [--in-process]
  ht-replay validate <fixture>...

選項：
  --engine <path>    ht-engine 執行檔（預設 HT_ENGINE_BIN 或執行檔旁的 target/<profile>/ht-engine）
  --data <dir>       資料根目錄（預設 HT_TESTDATA > HT_DATA > repo 兄弟目錄 hachitype-data）
  --in-process       用 Engine::handle（同行程、快）；預設 spawn 真 ht-engine 子行程
  --quiet            不逐步印觀察值（只印失敗與 PASS／FAIL）
  --neural on|off    repl 起始設定的 neural（其他子命令看 fixture 自己的 settings）
  --learning on|off  repl 起始設定的 learning（預設 off）
  --driver mode      repl 的 driver：adapter（預設）或 raw
  --record           repl 記下每步 observed 值（:record on|off 可切換）
  --name <name>      repl :save 的 fixture 名稱（預設用檔名）

repl 輸入語法、fixture 與 trace 格式見 docs/port/replay.md。
";

/// 共用的命令列選項。
#[derive(Debug, Default)]
struct Options {
    engine: Option<PathBuf>,
    data: Option<PathBuf>,
    in_process: bool,
    quiet: bool,
    verbose: bool,
    neural: Option<bool>,
    learning: Option<bool>,
    driver: Option<DriverMode>,
    record: bool,
    name: Option<String>,
    help: bool,
}

/// 解析一整組參數（選項可在任意位置）。
fn parse_args(args: &[String]) -> Result<(String, Vec<String>, Options), String> {
    let mut options = Options::default();
    let mut positional = Vec::new();
    let mut iter = args.iter().peekable();
    while let Some(arg) = iter.next() {
        let mut value = |flag: &str| -> Result<String, String> {
            iter.next().cloned().ok_or_else(|| format!("{flag} 缺值"))
        };
        match arg.as_str() {
            "-h" | "--help" => options.help = true,
            "--in-process" => options.in_process = true,
            "--quiet" => options.quiet = true,
            "--record" => options.record = true,
            "--verbose" => options.verbose = true,
            "--engine" => options.engine = Some(PathBuf::from(value("--engine")?)),
            "--data" => options.data = Some(PathBuf::from(value("--data")?)),
            "--name" => options.name = Some(value("--name")?),
            "--neural" => options.neural = Some(on_off("--neural", &value("--neural")?)?),
            "--learning" => options.learning = Some(on_off("--learning", &value("--learning")?)?),
            "--driver" => {
                options.driver = Some(match value("--driver")?.as_str() {
                    "adapter" => DriverMode::Adapter,
                    "raw" => DriverMode::Raw,
                    other => return Err(format!("--driver 只接受 adapter 或 raw，收到 {other:?}")),
                })
            }
            other if other.starts_with("--") => return Err(format!("未知選項 {other}")),
            other => positional.push(other.to_string()),
        }
    }
    if positional.is_empty() {
        return Err("缺少子命令（run／run-all／repl／trace／validate）".to_string());
    }
    let command = positional.remove(0);
    Ok((command, positional, options))
}

fn on_off(flag: &str, value: &str) -> Result<bool, String> {
    match value {
        "on" => Ok(true),
        "off" => Ok(false),
        other => Err(format!("{flag} 只接受 on 或 off，收到 {other:?}")),
    }
}

/// 資料根目錄：`--data` > `HT_TESTDATA` > `HT_DATA` > repo 兄弟目錄。
fn resolve_data(explicit: Option<&Path>) -> Result<PathBuf, String> {
    let candidate = if let Some(path) = explicit {
        Some(path.to_path_buf())
    } else if let Some(value) = std::env::var_os("HT_TESTDATA").filter(|v| !v.is_empty()) {
        Some(PathBuf::from(value))
    } else if let Some(value) = std::env::var_os("HT_DATA").filter(|v| !v.is_empty()) {
        Some(PathBuf::from(value))
    } else {
        ht_testdata::root()
    };
    let Some(path) = candidate else {
        return Err("找不到資料根目錄：用 --data 指定（或設 HT_TESTDATA／HT_DATA）".to_string());
    };
    if !path.is_dir() {
        return Err(format!("資料根目錄不存在：{}", path.display()));
    }
    Ok(path)
}

/// 建後端（子行程或 in-process）。
fn build_backend(options: &Options) -> Result<Box<dyn Backend>, String> {
    let data = resolve_data(options.data.as_deref())?;
    if options.in_process {
        Ok(Box::new(InProcessBackend::load(&data)?))
    } else {
        let engine = locate_engine(options.engine.as_deref())?;
        let mut backend = ProcessBackend::new(engine, data);
        backend.set_verbose(options.verbose || std::env::var_os("HT_REPLAY_VERBOSE").is_some());
        Ok(Box::new(backend))
    }
}

fn main() -> anyhow::Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (command, positional, options) = match parse_args(&args) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("ht-replay：{err}\n\n{USAGE}");
            return Ok(ExitCode::from(2));
        }
    };
    if options.help {
        println!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    match command.as_str() {
        "run" | "run-all" => {
            let paths = collect_fixture_paths(&command, &positional)?;
            run_command(&options, &paths)
        }
        "trace" => {
            if positional.is_empty() {
                return Err(anyhow!("用法：ht-replay trace <trace.json|jsonl>..."));
            }
            trace_command(&options, &positional)
        }
        "repl" => repl_command(&options),
        "validate" => {
            if positional.is_empty() {
                return Err(anyhow!("用法：ht-replay validate <fixture>..."));
            }
            validate_command(&positional)
        }
        other => Err(anyhow!("不認識的子命令 {other:?}\n\n{USAGE}")),
    }
}

/// `run`：位置參數是 fixture；`run-all`：位置參數可以是目錄或 fixture。
fn collect_fixture_paths(command: &str, positional: &[String]) -> anyhow::Result<Vec<PathBuf>> {
    if positional.is_empty() {
        return Err(anyhow!("用法：ht-replay {command} <fixture-or-dir>..."));
    }
    let mut paths = Vec::new();
    for raw in positional {
        let path = PathBuf::from(raw);
        if command == "run-all" && path.is_dir() {
            let mut found = fixtures_in_dir(&path).map_err(|err| anyhow!("{err}"))?;
            if found.is_empty() {
                return Err(anyhow!("{} 裡沒有 .json fixture", path.display()));
            }
            paths.append(&mut found);
        } else {
            paths.push(path);
        }
    }
    Ok(paths)
}

fn run_command(options: &Options, paths: &[PathBuf]) -> anyhow::Result<ExitCode> {
    let mut backend = build_backend(options).map_err(|err| anyhow!("{err}"))?;
    let mut failed = 0usize;
    let mut total = 0usize;
    for path in paths {
        total += 1;
        let fixture = match Fixture::load(path) {
            Ok(fixture) => fixture,
            Err(err) => {
                println!("FAIL {err}");
                failed += 1;
                continue;
            }
        };
        let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
        let mut report = run_fixture(backend.as_mut(), &fixture, base_dir);
        report.path = Some(path.clone());
        print!("{}", report.render(!options.quiet));
        if !report.ok() {
            failed += 1;
        }
    }
    println!(
        "{total} 個 fixture：{} 通過、{} 失敗",
        total - failed,
        failed
    );
    Ok(if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn trace_command(options: &Options, paths: &[String]) -> anyhow::Result<ExitCode> {
    let mut backend = build_backend(options).map_err(|err| anyhow!("{err}"))?;
    let mut failed = 0usize;
    for raw in paths {
        let path = PathBuf::from(raw);
        let trace = match Trace::load(&path) {
            Ok(trace) => trace,
            Err(err) => {
                println!("FAIL {err}");
                failed += 1;
                continue;
            }
        };
        let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
        let mut report = run_trace(backend.as_mut(), &trace, base_dir);
        report.path = Some(path.clone());
        print!("{}", report.render(!options.quiet));
        if !report.ok() {
            failed += 1;
        }
    }
    Ok(if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn repl_command(options: &Options) -> anyhow::Result<ExitCode> {
    let mut backend = build_backend(options).map_err(|err| anyhow!("{err}"))?;
    let settings = FixtureSettings {
        neural: options.neural,
        learning: options.learning.unwrap_or(false),
        english: false,
        personal_seed: None,
        // 預設值（沒有 seed 就 ResetPersonal）：`:save` 出來的 fixture 不會多一行。
        reset_personal: None,
    };
    let transport = backend
        .open(&settings, None, "repl")
        .map_err(|err| anyhow!("{err}"))?;
    let session = EngineSession::connect(transport, settings.reset_personal())
        .map_err(|err| anyhow!("{err}"))?;
    let mode = options.driver.unwrap_or_default();
    let driver = Driver::new(session, mode);
    let mut repl = Repl::new(
        driver,
        ReplOptions {
            name: options.name.clone().unwrap_or_default(),
            settings,
            driver: mode,
            record: options.record,
        },
    )
    .map_err(|err| anyhow!("{err}"))?;
    println!(
        "ht-replay repl（{} driver）——:help 看語法，:quit 或單獨一行 Esc 結束",
        match mode {
            DriverMode::Adapter => "adapter",
            DriverMode::Raw => "raw",
        }
    );
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let mut line = String::new();
    loop {
        print!("ht-replay> ");
        std::io::stdout().flush().context("flush prompt")?;
        line.clear();
        let read = input.read_line(&mut line).context("讀 stdin")?;
        if read == 0 {
            break;
        }
        let output = repl.feed(&line);
        for text in &output.lines {
            println!("{text}");
        }
        if output.quit {
            break;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn validate_command(paths: &[String]) -> anyhow::Result<ExitCode> {
    let mut failed = 0usize;
    for raw in paths {
        let path = PathBuf::from(raw);
        let result = Fixture::load(&path).and_then(|fixture| {
            let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
            fixture
                .validate(Some(base_dir))
                .map_err(|errors| errors.join("；"))
        });
        match result {
            Ok(()) => println!("OK {}", path.display()),
            Err(err) => {
                println!("FAIL {}：{err}", path.display());
                failed += 1;
            }
        }
    }
    Ok(if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
