//! 送進核心之後的決策：這一鍵要不要交還宿主、要不要立刻送出文字。
//!
//! 這段原本寫在 `ht-engine/src/lib.rs` 的 `apply_key`／`Request::Idle`／
//! `Request::Select` 分支裡，只有管線路徑用得到。host frontend 也要同一套
//! 語意（Enter 兩段式、Tab 沒補全時 `handled=false`、候選點選直接送出…），
//! 所以搬到這裡：管線與 host frontend 共用一份，不複製第二份決策。
//!
//! 這裡只回「發生了什麼」；要不要包成協定 `Response`、要不要抑制學習，仍由
//! 呼叫端決定（`ht-engine` 的 `apply`／`with_learning`）。

use ht_core::session::Session;
use ht_core::{Key, KeyCode, Snapshot};

/// 一顆按鍵送進核心之後的結果。
#[derive(Debug, Clone, PartialEq)]
pub enum KeyOutcome {
    /// 核心處理了這一鍵；`handled = false` 表示外殼要把按鍵交還宿主。
    Handled {
        /// 這一鍵之後的完整快照（boxed：`Snapshot` 比文字大一個數量級）。
        snapshot: Box<Snapshot>,
        /// 引擎是否處理了這一鍵。
        handled: bool,
    },
    /// 這一鍵直接送出文字（Enter 送出整段、候選一次插入）。
    Committed {
        /// 送出的文字。
        text: String,
    },
}

/// 送一顆語意鍵給核心，並判斷要不要交還宿主。
///
/// 規則（與改寫前逐條相同）：
/// - Alt 組合鍵是外殼的快捷鍵空間，不進 `press()`。
/// - Tab 沒有補全時核心回 `consumed=false`，交還宿主。
/// - Enter 在候選窗開著時只套用高亮候選、保留組字；組字結束才送出。
/// - 刪除鍵把組字刪光時仍算吃掉（外殼不能靠 preedit 推斷）。
/// - 直接送出的按鍵（Shift＋符號、選單候選）回 [`KeyOutcome::Committed`]。
/// - 沒有組字、這一鍵也沒改變任何可見狀態時交還宿主。
pub fn apply_key(session: &mut Session, key: Key) -> KeyOutcome {
    let enters = key.code == KeyCode::Enter;
    let tab = key.code == KeyCode::Tab;
    if key.alt {
        // Alt 是外殼的快捷鍵空間；即使沒命中也不進 `press()`，日文 lane
        // grace 不能跨過這個非羅馬字事件。
        session.clear_ja_lane_grace();
        return KeyOutcome::Handled {
            snapshot: Box::new(session.snapshot()),
            handled: false,
        };
    }
    // 這一鍵進來前是否在組字。刪除鍵把組字刪光時 preedit 會變空，外殼不能
    // 再靠「preedit 非空」推斷這一鍵有沒有被吃掉。候選窗／選單開著時
    // preedit 也是空，所以要和 TSF 的 `composing()` 一樣把 candidates 算進來。
    let before = session.snapshot();
    let composing = before.composing();
    let deleting = matches!(key.code, KeyCode::Backspace | KeyCode::Delete);
    let snapshot = session.press(key);
    // 實機診斷：候選窗開著時記錄 target 的顯示字元範圍與 keys，才看得出 ↓
    // 是鎖在單一 unit 還是整段。只在 debug log 出現。
    if let Some((start, len, target_keys)) = session.candidate_target() {
        log::debug!(
            "候選 target rune={start} len={len} keys={target_keys} cursor_rune={}",
            snapshot.cursor_rune
        );
    }
    if tab && !session.last_key_consumed() {
        return KeyOutcome::Handled {
            snapshot: Box::new(snapshot),
            handled: false,
        };
    }
    if enters {
        // 候選窗開著時的 Enter 只套用高亮候選、關窗，組字還留著；這時
        // commit 會把整段組字直接送出去，等組字真的結束（第二次 Enter 或
        // 沒有候選窗）才走原本的送出。
        if snapshot.composing() {
            return KeyOutcome::Handled {
                snapshot: Box::new(snapshot),
                handled: true,
            };
        }
        let text = session.commit();
        if !text.is_empty() {
            return KeyOutcome::Committed { text };
        }
        // 第二道防線：進來時明明在組字，這一鍵卻沒有組字也沒有可送出文字
        // （例如上游剛被清空）。不能回 handled=false，否則外殼會把 Enter
        // 交給應用程式而多出一個換行。
        if composing {
            return KeyOutcome::Handled {
                snapshot: Box::new(snapshot),
                handled: true,
            };
        }
    }
    if composing && deleting {
        return KeyOutcome::Handled {
            snapshot: Box::new(snapshot),
            handled: true,
        };
    }
    // 直接送出的按鍵（Shift＋符號、選單候選）在核心已排進待提交區；引擎
    // 要回 Committed，外殼才會把字元送進文件，不會把它當成另一段組字。
    // Enter 已由上面的分支處理。
    if !enters && session.has_pending_commit() && !snapshot.composing() {
        let text = session.commit();
        if !text.is_empty() {
            return KeyOutcome::Committed { text };
        }
    }
    // 局部選字只送出候選的 unit range，其餘組字還在；這種 pending 仍要
    // 立即回 Committed，不能等下一次 Enter。
    if !enters && session.has_pending_commit() && session.pending_commit_keeps_composition() {
        let text = session.commit();
        if !text.is_empty() {
            return KeyOutcome::Committed { text };
        }
    }
    // 沒有組字、這一鍵也沒讓畫面進入組字或改變任何可見狀態（方向鍵、
    // Home／End、沒有組字時的 Backspace／Delete 等）就交還外殼。
    if !composing && !snapshot.composing() && snapshot == before {
        return KeyOutcome::Handled {
            snapshot: Box::new(snapshot),
            handled: false,
        };
    }
    KeyOutcome::Handled {
        snapshot: Box::new(snapshot),
        handled: true,
    }
}

/// 停頓（idle）送進核心之後的結果。
///
/// 回傳（快照、是否處理）。注音 settle 的整句重解與日文ライブ変換都在這裡
/// 觸發；重繪失敗（模型失敗、逾時、沒有結果）不得清空非空組字，所以回報
/// 「沒處理」並保留原本的畫面。
pub fn apply_idle(session: &mut Session) -> (Snapshot, bool) {
    // 注音 settle 整句重解：停頓計時器到期時送背景重解，並收已完成的
    // 結果套用。「下一鍵之前套用」由 `press` 入口的 `apply_pending` 收。
    // 未停頓（距上次輸入 < idle_threshold）或防護成立時不動。
    session.zh_settle_idle();
    session.zh_settle_apply_pending();
    let before = session.snapshot();
    let after = session.ja_live_idle();
    keep_composition_on_empty_redraw(before, after)
}

/// 停頓重繪的守衛：重繪回空畫面（模型失敗、逾時、沒有結果）時不得清空非空
/// 組字，回報「沒處理」並保留原本的畫面。
///
/// 空字串只能是「本來就沒有組字」；有組字時回報目前的畫面。[`apply_idle`]
/// 與單元測試共用這一份判斷——測試直接餵合成快照，不必湊出真的會回空畫面
/// 的模型。
fn keep_composition_on_empty_redraw(before: Snapshot, after: Snapshot) -> (Snapshot, bool) {
    if before.composing() && !after.composing() && after.preedit.is_empty() {
        return (before, false);
    }
    (after, true)
}

/// 候選點選送進核心之後的結果。
#[derive(Debug, Clone, PartialEq)]
pub enum SelectOutcome {
    /// 選單與一次插入的候選已排進待提交區：立刻送出這些文字。
    Committed {
        /// 送出的文字。
        text: String,
    },
    /// 套用了候選，組字還在。
    Applied {
        /// 套用之後的完整快照（boxed，理由同 [`KeyOutcome::Handled`]）。
        snapshot: Box<Snapshot>,
        /// 引擎是否處理了這次點選；越界是合法的「點到已消失的候選」。
        handled: bool,
    },
}

/// 套用第 `index` 個候選。
///
/// 越界時保留目前組字並回報 `handled = false`：外殼才不會清掉畫面。
pub fn apply_select(session: &mut Session, index: usize) -> SelectOutcome {
    match session.choose_candidate(index) {
        Some(_) if session.has_pending_commit() => SelectOutcome::Committed {
            text: session.commit(),
        },
        Some(snapshot) => SelectOutcome::Applied {
            snapshot: Box::new(snapshot),
            handled: true,
        },
        None => SelectOutcome::Applied {
            snapshot: Box::new(session.snapshot()),
            handled: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ht_core::session::SessionConfig;
    use ht_core::Mode;

    fn new_session() -> Session {
        let config = SessionConfig {
            mode: Mode::Mixed,
            learning: false,
            ..SessionConfig::default()
        };
        Session::new(config)
    }

    #[test]
    fn alt_keys_pass_without_touching_the_composition() {
        let mut session = new_session();
        for ch in "ji3".chars() {
            session.press(Key::char(ch, false));
        }
        let outcome = apply_key(&mut session, Key::char('s', false).with_alt());
        assert_eq!(
            outcome,
            KeyOutcome::Handled {
                snapshot: Box::new(session.snapshot()),
                handled: false
            }
        );
        assert!(!session.snapshot().preedit.is_empty(), "組字要留著");
    }

    #[test]
    fn enter_commits_and_escape_discards() {
        let mut session = new_session();
        for ch in "ji3".chars() {
            session.press(Key::char(ch, false));
        }
        match apply_key(&mut session, Key::new(KeyCode::Enter, None, false)) {
            KeyOutcome::Committed { text } => assert!(!text.is_empty(), "Enter 要送出組字"),
            other => panic!("Enter 應送出文字：{other:?}"),
        }

        let mut session = new_session();
        for ch in "ji3".chars() {
            session.press(Key::char(ch, false));
        }
        let outcome = apply_key(&mut session, Key::new(KeyCode::Escape, None, false));
        assert!(
            matches!(outcome, KeyOutcome::Handled { handled: true, .. }),
            "Escape 要吃掉並清掉組字：{outcome:?}"
        );
        assert!(session.snapshot().preedit.is_empty());
    }

    #[test]
    fn arrow_without_composition_passes_to_the_host() {
        let mut session = new_session();
        let outcome = apply_key(&mut session, Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(
            outcome,
            KeyOutcome::Handled {
                snapshot: Box::new(session.snapshot()),
                handled: false
            }
        );
    }

    #[test]
    fn home_without_a_composition_passes_to_the_host() {
        let mut session = new_session();
        let outcome = apply_key(&mut session, Key::new(KeyCode::Home, None, false));
        assert!(
            matches!(outcome, KeyOutcome::Handled { handled: false, .. }),
            "沒有組字時 Home 交還宿主：{outcome:?}"
        );
    }

    #[test]
    fn idle_without_composition_is_a_no_op() {
        let mut session = new_session();
        let (snapshot, handled) = apply_idle(&mut session);
        assert!(handled);
        assert!(!snapshot.composing());
    }

    #[test]
    fn idle_empty_redraw_keeps_a_nonempty_composition() {
        let before = Snapshot::from_preedit("ㄨㄛ");
        assert!(before.composing(), "前提：進來時有組字");

        // 空回覆（模型失敗／逾時／沒有結果）：回報沒處理，保留原本的畫面。
        let (snapshot, handled) =
            keep_composition_on_empty_redraw(before.clone(), Snapshot::default());
        assert!(!handled, "空回覆要回報沒處理");
        assert_eq!(snapshot.preedit, "ㄨㄛ", "不得清空非空組字");
        assert_eq!(snapshot, before, "保留的是原本的完整快照");

        // 本來就沒有組字：空畫面是正常結果，不是失敗。
        let (snapshot, handled) =
            keep_composition_on_empty_redraw(Snapshot::default(), Snapshot::default());
        assert!(handled, "沒有組字時空回覆照常算處理過");
        assert!(snapshot.preedit.is_empty());

        // 有結果的畫面照常套用，不是一律保留舊畫面。
        let after = Snapshot::from_preedit("我");
        let (snapshot, handled) = keep_composition_on_empty_redraw(before, after);
        assert!(handled);
        assert_eq!(snapshot.preedit, "我", "非空的結果要套用");

        // 候選窗開著（preedit 為空但有候選）也算組字：不得被空回覆清掉。
        let window_only = Snapshot {
            candidates: vec![ht_core::candidate::Candidate::new(
                "我",
                "ㄨㄛˇ",
                0,
                ht_core::CandidateSource::Literal,
            )],
            ..Snapshot::default()
        };
        assert!(window_only.composing());
        let (snapshot, handled) =
            keep_composition_on_empty_redraw(window_only, Snapshot::default());
        assert!(!handled, "只有候選窗也算組字");
        assert_eq!(snapshot.candidates.len(), 1, "候選窗不得被空回覆清掉");
    }

    #[test]
    fn idle_keeps_the_composition_of_a_real_session() {
        let mut session = new_session();
        for ch in "ji".chars() {
            session.press(Key::char(ch, false));
        }
        let before = session.snapshot();
        assert_eq!(before.preedit, "ㄨㄛ");
        let (after, handled) = apply_idle(&mut session);
        assert!(handled);
        assert_eq!(after.preedit, before.preedit, "Idle 不得清掉注音組字");
        assert!(after.composing());
    }

    #[test]
    fn selecting_a_missing_candidate_keeps_the_composition() {
        let mut session = new_session();
        let outcome = apply_select(&mut session, 0);
        assert!(
            matches!(outcome, SelectOutcome::Applied { handled: false, .. }),
            "沒有候選時點選是 no-op：{outcome:?}"
        );
    }
}
