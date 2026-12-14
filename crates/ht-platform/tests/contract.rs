//! `ht-platform` 公開契約：只剩 panic hook（PERF-3 刪未用抽象後）。
//! hook 本身會 abort，無法在測試行程內觸發；這裡只鎖公開入口存在且
//! 型別正確，行為由 `panic_hook` 模組內的 payload 單元測試覆蓋。

#[test]
fn install_panic_hook_is_the_public_entry() {
    let install: fn(&str) = ht_platform::install_panic_hook;
    // 不呼叫：裝了之後本測試行程的 panic 行為會改變（abort）。
    let _ = install;
}
