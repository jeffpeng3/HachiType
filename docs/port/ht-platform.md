# ht-platform：現況（只有 panic hook）

`ht-platform` 目前只提供 `install_panic_hook`：出貨執行檔在 `main` 最前面
呼叫，panic 時印一行 log 後 abort（TSF DLL 不裝，理由見
`crates/ht-platform/src/panic_hook.rs`）。

歷史上的 `InputHost`／`HostEvent`／`Clock`／`Scheduler`／`RecordingHost`
抽象從未接上 production：核心（`ht-core`）回傳 `Snapshot`，wrapper
（TSF 等）自行把 snapshot 轉成 OS 畫面更新；時間由呼叫端以參數傳入。
這些型別已於 PERF-3 刪除，`clock.rs`／`headless.rs`／`host.rs` 只留空模組
註記。文件若再提到「核心透過 InputHost 與 wrapper 互動」即為過時敘述。

新平台 adapter（Fcitx5／macOS 等）動工時若真的需要共同介面，依當時實際
呼叫點重新設計，不要復活舊骨架。
