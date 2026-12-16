//! host 測試的序列化鎖。
//!
//! `privacy` 的 `FIELD_CACHE`／`EPOCH` 與 `hotkey` 的註冊狀態是行程全域，`focus` 測試
//! 則會建立真正的訊息視窗與 TSF 物件；平行執行時彼此會干擾（另一個測試 `invalidate()`
//! 讓 cache 命中失效、同時建立視窗讓 callback 建失敗）。這些測試共用同一把鎖，一次只跑
//! 一支。需要碰行程全域狀態的 Linux 測試（例如 `hotkey` 的共享註冊狀態）也用這把鎖。

use std::sync::{Mutex, MutexGuard};

static HOST_TEST_LOCK: Mutex<()> = Mutex::new(());

/// 取得 host 測試的序列化鎖。前一支測試 panic 留下的 poisoning 直接吞掉，
/// 不讓一個測試失敗連帶弄紅其他測試。
pub(crate) fn serial() -> MutexGuard<'static, ()> {
    HOST_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
