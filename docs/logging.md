# Log 統一約定（ht-core / ht-engine）

- 兩邊都用 `log` crate 的 macro（`log::debug!`／`info!`／`warn!`），
  不直接 `eprintln!`（CLI 邊界的最終錯誤訊息除外）。
- `ht-engine` 的 `main` 用 `env_logger` 初始化，預設 filter `warn`，
  `RUST_LOG` 可調；`ht-core` 不初始化 logger，只發 macro，宿主決定去向。
- `let _ =` 只留給清理類（刪暫存檔、關 handle、測試 teardown）；
  非清理類失敗（送通道、shutdown、command 未接受）至少 `log::debug!`
  記一行原因，不要靜默吞掉（PERF-7）。
- `ht-tsf` 的 `tsf.log` 是 DLL 專屬路徑（不能 abort 宿主），不與這裡統一；
  見 `crates/ht-platform/src/panic_hook.rs`。
