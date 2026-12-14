//! 語言介面的動作與結果型別。
//!
//! 對應 `docs/core-invariants.md` §4。語言只回資料，不直接改 session。
//! `ApplyAction`／`DeleteOutcome`／`IdleOutcome` 等無呼叫者骨架已於
//! PERF-2 刪除；選字／刪除／idle 由 `Session` 既有路徑執行。

use std::sync::Arc;
use std::time::Instant;

use super::{Cursor, Unit};

/// 刪除方向（§4）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Phase 3a 骨架；Phase 4 的刪除流程才會用。
pub enum Dir {
    /// 往左。
    Left,
    /// 往右。
    Right,
}

/// owned 狀態快照（§4）。
///
/// 平行 job 只能用這份快照，不得借用 `&mut Session`、把鎖或可變參照帶進
/// 平行工作。
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Phase 3a 骨架；Phase 4c 的平行 feed 才會用。
pub struct LanguageSnapshot {
    /// 按鍵流。
    pub keys: Arc<str>,
    /// 顯示字串。
    pub preedit: Arc<str>,
    /// 游標。
    pub cursor: Cursor,
    /// units。
    pub units: Arc<[Unit]>,
    /// 已固定的左文，供 context scorer 使用。
    pub left_context: Arc<str>,
    /// 軟／硬預算；`None` 表示不限時。
    pub deadline: Option<Instant>,
}

impl Default for LanguageSnapshot {
    fn default() -> Self {
        Self {
            keys: Arc::from(""),
            preedit: Arc::from(""),
            cursor: Cursor::default(),
            units: Vec::new().into(),
            left_context: Arc::from(""),
            deadline: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_default_is_empty_and_owned() {
        let snapshot = LanguageSnapshot::default();
        assert!(snapshot.keys.is_empty());
        assert!(snapshot.preedit.is_empty());
        assert!(snapshot.left_context.is_empty());
        assert!(snapshot.units.is_empty());
        assert_eq!(snapshot.cursor, Cursor::new(0, 0));
        assert_eq!(snapshot.deadline, None);
    }
}
