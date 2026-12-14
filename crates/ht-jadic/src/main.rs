//! `ht-jadic` 命令列入口。

use std::process::ExitCode;

use ht_jadic::{import, ImportError, ImportOptions};

/// CLI 邊界錯誤（PERF-7）：用法錯誤與匯入錯誤分開，不再全擠成 String。
#[derive(Debug, thiserror::Error)]
enum CliError {
    #[error("{0}")]
    Usage(String),
    #[error(transparent)]
    Import(#[from] ImportError),
}

const USAGE: &str = "\
用法：
  ht-jadic import --mozc <dictionary_oss 目錄> --out <輸出目錄> [--commit <sha>] [--tag <tag>]

選項：
  --mozc <dir>  Mozc dictionary_oss 目錄，需含 dictionary00.txt..dictionary09.txt、
                id.def、connection_single_column.txt、LICENSE 與 README.txt
                （授權全文缺席就報錯，並複製到輸出目錄）
  --out <dir>   輸出目錄，寫入 ja-lexicon-mozc-v2.pack 與 .manifest.json
  --commit <sha> 上游實際 commit；省略時讀 git checkout 的 HEAD，讀不到就報錯
  --tag <tag>   上游 tag／版本（選用，不捏造）
";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("ht-jadic: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), CliError> {
    let mut args = std::env::args().skip(1);
    let Some(command) = args.next() else {
        return Err(CliError::Usage(format!("缺少子命令\n\n{USAGE}")));
    };
    match command.as_str() {
        "import" => {
            let mut mozc = None;
            let mut out = None;
            let mut commit = None;
            let mut tag = None;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--mozc" => {
                        mozc = Some(
                            args.next()
                                .ok_or_else(|| CliError::Usage("--mozc 缺少路徑".to_string()))?,
                        );
                    }
                    "--out" => {
                        out = Some(
                            args.next()
                                .ok_or_else(|| CliError::Usage("--out 缺少路徑".to_string()))?,
                        );
                    }
                    "--commit" => {
                        commit = Some(
                            args.next()
                                .ok_or_else(|| CliError::Usage("--commit 缺少值".to_string()))?,
                        );
                    }
                    "--tag" => {
                        tag = Some(
                            args.next()
                                .ok_or_else(|| CliError::Usage("--tag 缺少值".to_string()))?,
                        );
                    }
                    "-h" | "--help" => {
                        print!("{USAGE}");
                        return Ok(());
                    }
                    other => return Err(CliError::Usage(format!("未知參數 {other:?}\n\n{USAGE}"))),
                }
            }
            let options = ImportOptions {
                mozc_dir: mozc
                    .ok_or_else(|| CliError::Usage("缺少 --mozc".to_string()))?
                    .into(),
                out_dir: out
                    .ok_or_else(|| CliError::Usage("缺少 --out".to_string()))?
                    .into(),
                commit,
                tag,
            };
            let report = import(&options)?;
            println!("pack: {}", report.pack_path.display());
            println!("manifest: {}", report.manifest_path.display());
            println!("entries: {}", report.stats.entries);
            println!("surfaces: {}", report.stats.surfaces);
            println!("rows: {}", report.stats.rows);
            println!("duplicates_dropped: {}", report.stats.duplicates_dropped);
            println!("filtered_reading: {}", report.stats.filtered_reading);
            println!("pos: {}", report.pos_count);
            println!("conj_types: {}", report.conj_types);
            println!("conj_forms: {}", report.conj_forms);
            println!("context_count: {}", report.context_count);
            println!("pack_bytes: {}", report.pack_bytes);
            println!("pack_sha256: {}", report.pack_sha256);
            println!("payload_sha256: {}", report.payload_sha256);
            println!("manifest_sha256: {}", report.manifest_sha256);
            Ok(())
        }
        "-h" | "--help" | "help" => {
            print!("{USAGE}");
            Ok(())
        }
        other => Err(CliError::Usage(format!("未知子命令 {other:?}\n\n{USAGE}"))),
    }
}
