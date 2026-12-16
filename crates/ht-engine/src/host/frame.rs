//! 一個 host 事件的結果：adapter 要做的事，加上要畫的畫面。
//!
//! [`Frame`] 是 engine 對外殼唯一的回答。`state` 沿用協定 `Response::State`
//! 的形狀（由 `ht-proto` 的 `state_with_handled`／`committed` 產生），所以
//! adapter 的呈現程式碼與管線路徑共用同一份映射，不必再養第二套欄位；
//! `committed` 是這次要寫進文件的文字，`revision` 是畫面版本（候選點選要
//! 帶回同一個值）。

use ht_proto::{HostFrame, Response};

use super::route::Route;

pub use ht_proto::HostAction;

/// 一次 host 事件的結果。
#[derive(Debug, Clone)]
pub struct Frame {
    /// 路由決策：這一鍵為什麼進引擎、或為什麼交還宿主。
    pub route: Route,
    /// adapter 要做的事。
    pub action: HostAction,
    /// 這次要寫進文件的文字（組字送出或候選點選）；沒有就是 `None`。
    pub committed: Option<String>,
    /// 等價的協定狀態；adapter 照管線路徑處理即可。
    pub state: Response,
    /// 畫面版本；候選點選要帶回同一個值。
    pub revision: u32,
    /// 這一刻的中英模式（由 host 持有）。
    pub english: bool,
    /// Probe 交還宿主前是否要再送一次同一個 Key 以 commit 組字。
    pub commit_first: bool,
}

impl Frame {
    /// 目前組字字串。
    pub fn preedit(&self) -> &str {
        self.inner()
            .and_then(|state| match state {
                Response::State { preedit, .. } => Some(preedit.as_str()),
                _ => None,
            })
            .unwrap_or("")
    }

    /// 候選字面，順序即顯示順序。
    pub fn candidates(&self) -> &[String] {
        self.inner()
            .and_then(|state| match state {
                Response::State { candidates, .. } => Some(candidates.as_slice()),
                _ => None,
            })
            .unwrap_or(&[])
    }

    /// 目前高亮的候選索引。
    pub fn highlighted(&self) -> usize {
        self.inner()
            .and_then(|state| match state {
                Response::State { highlighted, .. } => Some(*highlighted),
                _ => None,
            })
            .unwrap_or(0)
    }

    /// 是否已進入明確的候選選取模式。
    pub fn navigating(&self) -> bool {
        self.inner().is_some_and(|state| {
            matches!(
                state,
                Response::State {
                    navigating: true,
                    ..
                }
            )
        })
    }

    /// 是否正在組字（含候選窗或選單開著、preedit 為空的情況）。
    pub fn composing(&self) -> bool {
        self.inner().is_some_and(|state| match state {
            Response::State {
                preedit,
                candidates,
                menu,
                ..
            } => !preedit.is_empty() || !candidates.is_empty() || menu.is_some(),
            _ => false,
        })
    }

    /// 候選是否全部來自字面（未完成的注音不得被解成漢字）。
    ///
    /// 空清單回 `false`：沒有候選就沒有「全部是字面」可言。
    pub fn candidates_all_literal(&self) -> bool {
        self.inner().is_some_and(|state| match state {
            Response::State { details, .. } => {
                !details.is_empty()
                    && details
                        .iter()
                        .all(|detail| detail.source == ht_core::CandidateSource::Literal)
            }
            _ => false,
        })
    }

    /// 引擎是否處理了這一鍵。
    pub fn handled(&self) -> Option<bool> {
        match &self.state {
            Response::State { handled, .. } => *handled,
            Response::Committed { .. } => Some(true),
            _ => None,
        }
    }

    /// 這次送出的文字。
    pub fn committed(&self) -> Option<&str> {
        self.committed.as_deref()
    }

    /// 轉成協定上的 [`HostFrame`]（wire 型別在 `ht-proto`）。
    pub fn into_host_frame(&self) -> HostFrame {
        HostFrame {
            route: self.route.as_str().to_string(),
            action: self.action,
            committed: self.committed.clone().unwrap_or_default(),
            state: self.state.clone(),
            revision: self.revision,
            english: self.english,
            commit_first: self.commit_first,
        }
    }

    /// 協定狀態本體：`Committed` 取 commit 後的狀態。
    fn inner(&self) -> Option<&Response> {
        match &self.state {
            Response::State { .. } => Some(&self.state),
            Response::Committed { post_state, .. } => post_state.as_deref(),
            _ => None,
        }
    }
}
