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
//! ht-replay corpus --text-file <path> | --html-file <path> | --url <url>
//!                  [--out-dir <dir>] [--name <name>] [--report <path>] [--no-expect]
//!                  [--split-after <chars>] [--split-before <chars>] [--max-chars <n>]
//!                  [--ja-fallback unicode|fail] [--retrieved <YYYY-MM-DD>]
//!                  [--engine <path>] [--data <dir>] [--in-process]
//! ```
//!
//! 資料根目錄：`--data` > `HT_TESTDATA` > `HT_DATA` > repo 兄弟目錄
//! `hachitype-data`。引擎執行檔：`--engine` > `HT_ENGINE_BIN` > 執行檔旁的
//! `target/<profile>/ht-engine`。`--in-process` 走 `Engine::handle`（快、無
//! 子行程），其餘走真 `ht-engine` 子行程（stdio framing）。

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use anyhow::{anyhow, Context};

use ht_replay::{
    fixtures_in_dir, generate_corpus, locate_engine, run_fixture, run_trace, Backend,
    CorpusOptions, CorpusSource, Driver, DriverMode, EngineSession, Fixture, FixtureSettings,
    InProcessBackend, JaFallback, ProcessBackend, Readings, Repl, ReplOptions, SplitRules, Trace,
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
  ht-replay corpus --text-file <path> | --html-file <path> | --url <url>
                   [--out-dir <dir>] [--name <name>] [--report <path>] [--no-expect]
                   [--split-after <chars>] [--split-before <chars>] [--max-chars <n>]
                   [--ja-fallback unicode|fail] [--retrieved <YYYY-MM-DD>]
                   [--engine <path>] [--data <dir>] [--in-process]

選項：
  --engine <path>    ht-engine 執行檔（預設 HT_ENGINE_BIN 或執行檔旁的 target/<profile>/ht-engine）
  --data <dir>       資料根目錄（預設 HT_TESTDATA > HT_DATA > repo 兄弟目錄 hachitype-data）
  --in-process       用 Engine::handle（同行程、快）；預設 spawn 真 ht-engine 子行程
  --quiet            不逐步印觀察值（只印失敗與 PASS／FAIL）
  --neural on|off    repl 起始設定的 neural（其他子命令看 fixture 自己的 settings）
  --learning on|off  repl 起始設定的 learning（預設 off）
  --driver mode      repl 的 driver：adapter（預設）或 raw
  --record           repl 記下每步 observed 值（:record on|off 可切換）
  --name <name>      repl :save 的 fixture 名稱；corpus 的來源名稱與檔名前綴
  --text-file <path> corpus：純文字檔（UTF-8）
  --html-file <path> corpus：本機 HTML（用 scripts/corpus_text.py 抽可見文字）
  --url <url>        corpus：抓網頁 HTML（urllib；抓不到會明確報錯）
  --out-dir <dir>    corpus：fixture 輸出目錄（預設 testdata/replay/generated）
  --report <path>    corpus：整份報告寫成 JSON
  --no-expect        corpus：不寫 expect_document（仍記錄 observed／報告）
  --split-after <chars>  corpus：這些字之後切段（取代預設）
  --split-before <chars> corpus：這些字之前切段（取代預設）
  --max-chars <n>    corpus：一段最多 n 個字（0＝不切；預設 0）
  --ja-fallback unicode|fail  corpus：日文讀音送鍵沒產出目標時改 Unicode 前導或直接失敗
  --retrieved <date> corpus：寫進 source.retrieved（YYYY-MM-DD；不給就不寫）

repl 輸入語法、fixture 與 trace 格式見 docs/port/replay.md；corpus 見 docs/port/corpus.md。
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
    // corpus 子命令。
    text_file: Option<PathBuf>,
    html_file: Option<PathBuf>,
    url: Option<String>,
    out_dir: Option<PathBuf>,
    report: Option<PathBuf>,
    no_expect: bool,
    split_after: Option<String>,
    split_before: Option<String>,
    max_chars: Option<usize>,
    ja_fallback: Option<JaFallback>,
    retrieved: Option<String>,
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
            "--text-file" => options.text_file = Some(PathBuf::from(value("--text-file")?)),
            "--html-file" => options.html_file = Some(PathBuf::from(value("--html-file")?)),
            "--url" => options.url = Some(value("--url")?),
            "--out-dir" => options.out_dir = Some(PathBuf::from(value("--out-dir")?)),
            "--report" => options.report = Some(PathBuf::from(value("--report")?)),
            "--no-expect" => options.no_expect = true,
            "--split-after" => options.split_after = Some(value("--split-after")?),
            "--split-before" => options.split_before = Some(value("--split-before")?),
            "--max-chars" => {
                let raw = value("--max-chars")?;
                options.max_chars = Some(
                    raw.parse::<usize>()
                        .map_err(|_| format!("--max-chars 要非負整數，收到 {raw:?}"))?,
                )
            }
            "--ja-fallback" => {
                options.ja_fallback = Some(match value("--ja-fallback")?.as_str() {
                    "unicode" => JaFallback::Unicode,
                    "fail" => JaFallback::Fail,
                    other => {
                        return Err(format!(
                            "--ja-fallback 只接受 unicode 或 fail，收到 {other:?}"
                        ))
                    }
                })
            }
            "--retrieved" => options.retrieved = Some(value("--retrieved")?),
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
        "corpus" => corpus_command(&options),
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

/// `scripts/corpus_text.py` 的位置（由 crate 的 manifest 往上兩層推 repo 根）。
fn corpus_text_script() -> Result<PathBuf, String> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest
        .ancestors()
        .nth(2)
        .ok_or_else(|| format!("推不出 repo 根：{}", manifest.display()))?;
    let script = root.join("scripts").join("corpus_text.py");
    if !script.is_file() {
        return Err(format!(
            "找不到 HTML／URL 抽文字腳本：{}（要在 repo 裡跑，或改用 --text-file）",
            script.display()
        ));
    }
    Ok(script)
}

/// 用 Python stdlib 抽 HTML／抓 URL 的可見文字（`scripts/corpus_text.py`）。
fn extract_text_via_python(mode: &str, arg: &str) -> Result<String, String> {
    let script = corpus_text_script()?;
    let python = std::env::var("HT_CORPUS_PYTHON").unwrap_or_else(|_| "python3".to_string());
    let output = Command::new(&python)
        .arg(&script)
        .arg(mode)
        .arg(arg)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("跑不起 {python} {}：{err}", script.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr.trim();
        return Err(if message.is_empty() {
            format!(
                "{python} {} {mode} 失敗（exit {:?}）",
                script.display(),
                output.status.code()
            )
        } else {
            message.to_string()
        });
    }
    String::from_utf8(output.stdout).map_err(|err| format!("抽出來的字不是 UTF-8：{err}"))
}

/// 來源名稱：ASCII 小寫英數與 `-`／`_`，其他換 `_`。
fn slugify(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == '-' || ch == '_') && !out.is_empty() && !out.ends_with('_') {
            out.push(ch);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "corpus".to_string()
    } else {
        trimmed.chars().take(40).collect()
    }
}

/// 從 URL 推一個來源名稱（host 的最後兩段＋可讀的字串）。
fn name_from_url(url: &str) -> String {
    let without_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let host = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("url");
    slugify(host)
}

fn corpus_command(options: &Options) -> anyhow::Result<ExitCode> {
    let sources = [
        options.text_file.is_some(),
        options.html_file.is_some(),
        options.url.is_some(),
    ]
    .iter()
    .filter(|present| **present)
    .count();
    if sources != 1 {
        return Err(anyhow!(
            "corpus 需要恰好一個來源：--text-file <path>、--html-file <path> 或 --url <url>"
        ));
    }
    let data = resolve_data(options.data.as_deref()).map_err(|err| anyhow!("{err}"))?;
    let (text, source) = if let Some(path) = &options.text_file {
        let text = std::fs::read_to_string(path)
            .map_err(|err| anyhow!("讀不到 {}：{err}", path.display()))?;
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("text");
        let source = CorpusSource {
            name: options.name.clone().unwrap_or_else(|| slugify(stem)),
            url: None,
            path: Some(path.display().to_string()),
            retrieved: options.retrieved.clone(),
        };
        (text, source)
    } else if let Some(path) = &options.html_file {
        let text = extract_text_via_python("html", &path.display().to_string())
            .map_err(|err| anyhow!("{err}"))?;
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("html");
        let source = CorpusSource {
            name: options.name.clone().unwrap_or_else(|| slugify(stem)),
            url: None,
            path: Some(path.display().to_string()),
            retrieved: options.retrieved.clone(),
        };
        (text, source)
    } else {
        let url = options.url.clone().expect("上面已確認 url 存在");
        let text = extract_text_via_python("url", &url).map_err(|err| anyhow!("{err}"))?;
        let source = CorpusSource {
            name: options.name.clone().unwrap_or_else(|| name_from_url(&url)),
            url: Some(url),
            path: None,
            retrieved: options.retrieved.clone(),
        };
        (text, source)
    };
    if text.trim().is_empty() {
        return Err(anyhow!("來源抽不到任何文字（{}）", source.name));
    }
    let mut split = SplitRules::default();
    if let Some(after) = &options.split_after {
        split.split_after = after.clone();
    }
    if let Some(before) = &options.split_before {
        split.split_before = before.clone();
    }
    if let Some(max) = options.max_chars {
        split.max_chars = max;
    }
    let corpus_options = CorpusOptions {
        split,
        expect_document: !options.no_expect,
        ja_fallback: options.ja_fallback.unwrap_or_default(),
    };
    let readings = Readings::load(&data, &text).map_err(|err| anyhow!("{err}"))?;
    let mut backend = build_backend(options).map_err(|err| anyhow!("{err}"))?;
    let out_dir = options
        .out_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("testdata/replay/generated"));
    std::fs::create_dir_all(&out_dir)
        .map_err(|err| anyhow!("建不了輸出目錄 {}：{err}", out_dir.display()))?;
    let mut write = |file_name: &str, fixture: &Fixture| -> Result<String, String> {
        let path = out_dir.join(file_name);
        fixture.save(&path)?;
        Ok(path.display().to_string())
    };
    let report = generate_corpus(
        backend.as_mut(),
        &text,
        &readings,
        &source,
        &corpus_options,
        Some(&mut write),
    );
    print!("{}", report.render());
    if let Some(path) = &options.report {
        let mut json = serde_json::to_string_pretty(&report)
            .map_err(|err| anyhow!("報告序列化失敗：{err}"))?;
        json.push('\n');
        std::fs::write(path, json)
            .map_err(|err| anyhow!("寫不了報告 {}：{err}", path.display()))?;
        println!("報告：{}", path.display());
    }
    Ok(if report.failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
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
