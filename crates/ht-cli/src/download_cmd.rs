//! `ht-cli data status`：manifest 下載項的狀態查詢。
//!
//! 下載子命令已移除：目前 manifest 的檔案全部 `shipped: true` 且沒有 `url`，
//! 下載實際上是 no-op。缺少下載項只回報，不寫入任何檔案。

use std::io::Write;
use std::path::{Path, PathBuf};

use ht_data::download::{DownloadReport, DownloadState};
use ht_data::manifest::{DataManifest, MANIFEST_FILE};

use crate::cli::CliError;

/// `ht-cli data status`：列出每個下載項的狀態。
///
/// 缺少下載項不算錯誤（使用者可能選擇不安裝神經模型），因此一律回傳
/// `Ok(())`；需要擋下安裝的是 `data verify`。
pub fn status(
    root: &Path,
    manifest: Option<&Path>,
    json: bool,
    stream: &mut dyn Write,
) -> Result<(), CliError> {
    let manifest = load_manifest(root, manifest)?;
    let report = DownloadReport::inspect(root, &manifest);
    if json {
        let text =
            serde_json::to_string_pretty(&report).map_err(|err| CliError::data(err.to_string()))?;
        writeln!(stream, "{text}")?;
    } else {
        for item in &report.items {
            writeln!(stream, "{}", describe(item))?;
        }
        writeln!(stream, "下載項：{}", report.summary())?;
    }
    Ok(())
}

fn load_manifest(root: &Path, manifest: Option<&Path>) -> Result<DataManifest, CliError> {
    if !root.is_dir() {
        return Err(CliError::data(format!(
            "資料根目錄不存在：{}",
            root.display()
        )));
    }
    let path: PathBuf = manifest
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.join(MANIFEST_FILE));
    DataManifest::load(&path).map_err(|err| CliError::data(err.to_string()))
}

fn describe(item: &ht_data::download::DownloadStatus) -> String {
    let role = item.role.as_str();
    match &item.state {
        DownloadState::Present => format!(
            "已存在      {}（{}，{} 位元組）",
            item.path, role, item.bytes
        ),
        DownloadState::Missing => format!(
            "缺少        {}（{}，預期 {} 位元組）",
            item.path, role, item.bytes
        ),
        DownloadState::SizeMismatch { expected, actual } => format!(
            "大小不符    {}（{}，manifest {expected} 位元組，實際 {actual} 位元組）",
            item.path, role
        ),
        DownloadState::HashMismatch { expected, actual } => format!(
            "雜湊不符    {}（{}，manifest {expected}，實際 {actual}）",
            item.path, role
        ),
        DownloadState::Unreadable { message } => {
            format!("讀取失敗    {}（{}）：{message}", item.path, role)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ht-cli-status-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn manifest_json(path: &str, body: &[u8]) -> String {
        format!(
            r#"{{
  "schema": "0c.data-pack/1",
  "version": "test",
  "generated_at": "2026-11-20T00:00:00Z",
  "files": [
    {{
      "path": "{path}",
      "bytes": {},
      "sha256": "{}",
      "role": "zh_select",
      "license": ["L-11"],
      "shipped": false
    }}
  ]
}}
"#,
            body.len(),
            ht_eval::sha256_hex(body)
        )
    }

    #[test]
    fn status_reports_present_and_hash_mismatch() {
        let dir = temp_dir("status");
        let body = b"data".to_vec();
        let target = dir.join("models/zh-select/model.onnx");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, &body).unwrap();
        fs::write(
            dir.join("manifest.json"),
            manifest_json("models/zh-select/model.onnx", &body),
        )
        .unwrap();

        let mut out = Vec::new();
        status(&dir, None, false, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("已存在      models/zh-select/model.onnx（zh_select，4 位元組）"),
            "{text}"
        );
        assert!(
            text.contains("下載項：已存在 1/1，缺少 0，不符 0"),
            "{text}"
        );

        fs::write(&target, b"datb").unwrap();
        let mut out = Vec::new();
        status(&dir, None, false, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("雜湊不符    models/zh-select/model.onnx"),
            "{text}"
        );
        assert!(
            text.contains("下載項：已存在 0/1，缺少 0，不符 1"),
            "{text}"
        );
        fs::remove_dir_all(&dir).ok();
    }
}
