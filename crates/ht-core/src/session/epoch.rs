//! §5 epoch：Session 層的版本號，引擎只蓋章。
//!
//! epoch 由 [`Session::press`] 入口遞增（不論走哪條分支：提前 return、
//! 具名鍵、no-op 鍵，每鍵都恰好 +1），非鍵組字入口
//! （[`Session::choose_candidate`]、[`Session::undo_learning`]、
//! [`Session::forget_word`]、[`Session::apply_config`]、
//! [`Session::set_mode`]）共用同一個 [`Session::bump_epoch`]，不另設計數器。
//!
//! 引擎從 `InputContext::epoch` 蓋 [`StateToken`](crate::engine::StateToken)
//! 的章，不自己遞增（§5）；`zh_rank_epoch` 是同步解碼快取的有效性金鑰，
//! 不是第二套版本機制（§10）。epoch 不進 `Snapshot`：不是 wire 資料，
//! golden 比對不破。

use super::Session;

impl Session {
    /// epoch 加 1（§5）。
    ///
    /// [`Session::press`] 入口與非鍵組字入口共用這個函式；採 Wrapping
    /// 遞增，溢出回到 0。
    pub(super) fn bump_epoch(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// 組字版本（§5）：每次 `press()` 與非鍵組字入口遞增。
    ///
    /// 不是 wire 資料；供引擎診斷與測試確認走了哪個入口。
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Session, SessionConfig};
    use crate::key::{Key, KeyCode};
    use crate::lang::Mode;
    use crate::lattice::{InMemoryLexicon, LexEntry};
    use std::sync::Arc;

    /// 基礎詞庫：ㄕˋ 有 12 個同讀音字，游標與高亮移動有空間；
    /// 你（ㄋㄧˇ）給長字面 run 的聲調尾巴一個可完成的音節。
    fn lexicon() -> InMemoryLexicon {
        let mut lex = InMemoryLexicon::new();
        for (index, surface) in [
            "甲", "乙", "丙", "丁", "戊", "己", "庚", "辛", "壬", "癸", "子", "丑",
        ]
        .iter()
        .enumerate()
        {
            lex.push(LexEntry::new(*surface, "ㄕˋ", index as i32, 0));
        }
        lex.push(LexEntry::new("你", "ㄋㄧˇ", 0, 0));
        lex
    }

    fn session() -> Session {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(Arc::new(lexicon()));
        config.max_candidates = 20;
        Session::new(config)
    }

    fn type_syllable(s: &mut Session, reading: &str) {
        let keyboard = crate::zh::keyboard::Keyboard::standard();
        for syllable in crate::zh::syllable::parse_reading(reading) {
            let keys = keyboard.keys(&syllable).expect("音節應該有對應按鍵");
            for ch in keys.chars() {
                s.press(Key::char(ch, false));
            }
        }
    }

    /// 按一鍵，斷言 epoch 恰好 +1（§5：每鍵一次，與走哪條分支無關）。
    fn press_plus_one(s: &mut Session, key: Key) {
        let before = s.epoch();
        s.press(key);
        assert_eq!(s.epoch(), before + 1, "{key:?} 要讓 epoch 恰好 +1");
    }

    /// 具名鍵不進 `press_char()`，由 `press()` 直接處理；每一鍵照樣 +1。
    #[test]
    fn named_keys_bump_epoch_once_each() {
        let mut s = session();
        for key in [
            Key::new(KeyCode::Enter, None, false),
            Key::new(KeyCode::Escape, None, false),
            Key::new(KeyCode::Space, None, false),
            Key::new(KeyCode::Tab, None, false),
            Key::new(KeyCode::Down, None, false),
            Key::new(KeyCode::Up, None, false),
            Key::new(KeyCode::ArrowLeft, None, false),
            Key::new(KeyCode::ArrowRight, None, false),
            Key::new(KeyCode::Home, None, false),
            Key::new(KeyCode::End, None, false),
            Key::new(KeyCode::Backspace, None, false),
            Key::new(KeyCode::Delete, None, false),
            Key::new(KeyCode::PageUp, None, false),
            Key::new(KeyCode::PageDown, None, false),
        ] {
            press_plus_one(&mut s, key);
        }
    }

    /// 候選窗開著且進入選取模式時，被忽略的 printable 鍵（`press()` 入口
    /// 的候選窗攔截）也恰好 +1：§5 數的是鍵，不是路由命中。
    #[test]
    fn ignored_printable_with_candidate_window_bumps_epoch_once() {
        let mut s = session();
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        assert!(
            s.candidate_window && s.navigating,
            "前置：↓ 要開候選窗並進入選取模式"
        );
        press_plus_one(&mut s, Key::char('x', false));
    }

    /// `press_char()` 提前 return：游標在中間時插入字元。
    #[test]
    fn branch_insert_char_at_cursor_bumps_epoch_once() {
        let mut s = session();
        for ch in "hello".chars() {
            s.press(Key::char(ch, false));
        }
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        press_plus_one(&mut s, Key::char('x', false));
        assert_eq!(s.preedit(), "hellxo", "字元要插在游標位置，不是接尾端");
    }

    /// `press_char()` 提前 return：空白走 `space()`。
    #[test]
    fn branch_space_bumps_epoch_once() {
        let mut s = session();
        for ch in "hello".chars() {
            s.press(Key::char(ch, false));
        }
        press_plus_one(&mut s, Key::char(' ', false));
        let snap = s.snapshot();
        assert!(
            snap.preedit.contains(' ') || s.committed.contains(' '),
            "空白要留下字面空格，preedit={:?} committed={:?}",
            snap.preedit,
            s.committed
        );
    }

    /// `press_char()`：注音 lane 按過空白後（`zh_space_closed`），下一個鍵
    /// 走該分支並清掉旗標。
    #[test]
    fn branch_zh_space_closed_bumps_epoch_once() {
        let mut s = session();
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::char(' ', false));
        assert!(
            s.zh_space_closed,
            "前置：注音空白後 zh_space_closed 要設起來"
        );
        press_plus_one(&mut s, Key::char('ㄌ', false));
        assert!(!s.zh_space_closed, "分支會清掉 zh_space_closed");
    }

    /// `press_char()` 提前 return：選取模式中 j／k 換前後一個候選。
    #[test]
    fn branch_jk_navigation_bumps_epoch_once() {
        let mut s = session();
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Tab, None, false));
        assert!(
            s.candidate_window && s.navigating && s.mixed_target.is_some(),
            "前置：Tab 要開窗、進入選取模式並設 target"
        );
        let highlighted = s.snapshot().highlighted;
        press_plus_one(&mut s, Key::char('k', false));
        assert_eq!(
            s.snapshot().highlighted,
            highlighted + 1,
            "k 要換下一項（走 j／k 分支）"
        );
        press_plus_one(&mut s, Key::char('j', false));
        assert_eq!(s.snapshot().highlighted, highlighted, "j 要換回上一項");
    }

    /// `press_char()` 提前 return：選取模式中數字選字。數字選字走
    /// `choose_candidate` 的內層函式，不會與 `press()` 入口雙重計數。
    #[test]
    fn branch_digit_select_while_navigating_bumps_epoch_once() {
        let mut s = session();
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Tab, None, false));
        assert!(
            s.candidate_window && s.navigating,
            "前置：候選窗要開且在選取模式"
        );
        press_plus_one(&mut s, Key::char('1', false));
        assert!(!s.candidate_window, "選字成功要關窗");
        assert!(s.preedit().contains('甲'), "要選到第一個候選");
    }

    /// `press_char()` 提前 return：選單開著時數字選字（選單候選）。
    #[test]
    fn branch_digit_select_with_menu_bumps_epoch_once() {
        let mut s = session();
        s.command("symbol_menu");
        assert!(s.menu.is_some() && s.candidate_window, "前置：選單要開窗");
        press_plus_one(&mut s, Key::char('1', false));
        assert!(!s.candidate_window, "選字成功要關窗");
    }

    /// `press_char()` 提前 return：聲調鍵把待定按鍵的尾巴補成音節。
    ///
    /// 狀態是「候選窗開著但不在選取模式」：`select()` 開窗不設
    /// `navigating`，數字鍵因此不落數字選字，先補聲調。長字面 run
    /// （24 個 z）加注音尾巴 `su`，聲調鍵 `3`（ˇ）補成 ㄋㄧˇ＝你。
    #[test]
    fn branch_tone_completes_bumps_epoch_once() {
        let mut s = session();
        for _ in 0..24 {
            s.press(Key::char('z', false));
        }
        for ch in "su".chars() {
            s.press(Key::char(ch, false));
        }
        let run = format!("{}su", "z".repeat(24));
        assert_eq!(s.preedit(), run, "前置：長字面 run 連尾巴照字面留下");
        s.select(0);
        assert!(
            s.candidate_window && !s.navigating,
            "前置：select() 開窗但不進選取模式"
        );
        press_plus_one(&mut s, Key::char('3', false));
        assert!(
            s.preedit().ends_with('你'),
            "聲調鍵要補成音節，preedit={:?}",
            s.preedit()
        );
    }

    /// `press_char()`：選單開啟時的按鍵。表情選單的 `=` 照字面接進組字；
    /// 符號選單開著時其他按鍵關掉選單繼續走一般路徑。
    ///
    /// 符號選單的 `` ` `` 分支（`press_char()` 內 `ch == '`'`）在
    /// `press()` 流程不可達：反引號一律先被前導控制引擎攔下
    /// （`press()` 的 `prefix_engine_claims`），到不了這裡。
    #[test]
    fn branch_menu_keys_bump_epoch_once() {
        let mut s = session();
        s.command("emoji_palette");
        assert!(s.menu.is_some(), "前置：表情選單要開");
        press_plus_one(&mut s, Key::char('=', false));
        assert!(s.menu.is_none(), "`=` 在表情選單要關選單");
        assert!(s.preedit().contains('='), "`=` 要照字面接進組字");

        let mut s = session();
        s.command("symbol_menu");
        assert!(s.menu.is_some(), "前置：符號選單要開");
        // `a` 是注音鍵（ㄇ）：關掉選單後走一般路徑開注音 lane。
        press_plus_one(&mut s, Key::char('a', false));
        assert!(!s.menu.is_some(), "選單開著時一般按鍵要關選單");
        assert_eq!(s.preedit(), "ㄇ", "關選單後按鍵走一般路徑");
    }

    /// `press_char()` 提前 return：注音 lane 的撇號交回已完成音節，
    /// 再把自己的標點（、）接在後面。
    #[test]
    fn branch_zh_apostrophe_bumps_epoch_once() {
        let mut s = session();
        type_syllable(&mut s, "ㄕˋ");
        assert_eq!(s.preedit(), "甲", "前置：音節先解成第一個候選");
        press_plus_one(&mut s, Key::char('\'', false));
        assert_eq!(s.preedit(), "甲、", "撇號交回音節後接上、");
    }

    /// `press_char()` 提前 return：送出日文後的 grace 鍵走混打管線。
    #[test]
    fn branch_ja_lane_grace_bumps_epoch_once() {
        let mut s = session();
        // restore 刪除後直接建日文組字：`ja_run`＋字面就是舊 `restore`
        // ja lane 建立的內部狀態；送出後 `clear_composition()` 收掉
        // `ja_run`，下一鍵的 grace 分支才走混打。
        s.ja_run = true;
        s.literal("わたし");
        s.press(Key::new(KeyCode::Enter, None, false));
        s.commit();
        assert!(s.ja_lane_grace, "前置：送出日文後要裝 grace");
        press_plus_one(&mut s, Key::char('a', false));
        assert!(!s.ja_lane_grace, "grace 分支會清掉旗標");
    }

    /// 非鍵組字入口共用 `bump_epoch()`：每個入口恰好 +1。
    ///
    /// `undo_learning`／`forget_word` 無事可做時也 +1：epoch 只影響在飛
    /// 結果的過期方向，多 +1 只是丟得更嚴，不會放寬。
    #[test]
    fn non_key_entries_bump_epoch_once_each() {
        let mut s = session();
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Tab, None, false));
        let before = s.epoch();
        s.choose_candidate(0).expect("候選要能套用");
        assert_eq!(s.epoch(), before + 1, "choose_candidate 要 +1");

        let mut s = session();
        let before = s.epoch();
        s.set_mode(Mode::Mixed);
        assert_eq!(s.epoch(), before + 1, "set_mode 要 +1");

        let before = s.epoch();
        let _ = s.undo_learning();
        assert_eq!(s.epoch(), before + 1, "undo_learning 要 +1");

        // forget_word 第一次呼叫必回 true（插入 tombstone），回傳值不是
        // 這個測試的重點；重點是入口恰好 +1。
        let before = s.epoch();
        s.forget_word("甲");
        assert_eq!(s.epoch(), before + 1, "forget_word 要 +1");
    }

    /// `apply_config` 是非鍵入口：熱重載恰好 +1。
    #[test]
    fn apply_config_bumps_epoch_once() {
        let mut s = session();
        let before = s.epoch();
        s.apply_config(SessionConfig::new(Mode::Mixed));
        assert_eq!(s.epoch(), before + 1, "apply_config 要 +1");
    }

    /// `input_context()` 把 Session 的 epoch 填進 `InputContext`；引擎的
    /// 章全部來自這裡（§5：引擎只蓋章）。
    #[test]
    fn input_context_carries_session_epoch() {
        let mut s = session();
        press_plus_one(&mut s, Key::char('a', false));
        assert_eq!(s.input_context().epoch, s.epoch());
    }

    /// epoch 不進 `Snapshot`：`set_mode`（非鍵入口）把 epoch +1 但內容
    /// 不變，之後按同樣的鍵，快照必須與沒有那次 +1 的工作階段相同。
    /// 結構性的保證由既有 Snapshot／fast-path golden 測試守住。
    #[test]
    fn snapshot_is_unaffected_by_epoch() {
        let mut plain = session();
        let first = plain.press(Key::char('a', false));

        let mut bumped = session();
        bumped.set_mode(Mode::Mixed); // epoch +1，組字本來就是空的
        let second = bumped.press(Key::char('a', false));

        assert_eq!(first.preedit, second.preedit);
        assert_eq!(first.highlighted, second.highlighted);
        assert_eq!(first.navigating, second.navigating);
        assert_eq!(first.segments, second.segments);
    }

    #[test]
    fn all_public_mutators_bump_epoch() {
        // ST-1：非鍵 mutator 每個恰好 +1。
        let mut s = session();
        let check = |s: &mut Session, name: &str, f: &mut dyn FnMut(&mut Session)| {
            let before = s.epoch();
            f(s);
            assert_eq!(s.epoch(), before + 1, "{name} 要 bump epoch");
        };
        check(&mut s, "literal", &mut |s| {
            s.literal("A");
        });
        check(&mut s, "select", &mut |s| {
            s.select(0);
        });
        check(&mut s, "page", &mut |s| {
            s.page(0);
        });
        check(&mut s, "open_symbol_menu", &mut |s| {
            s.open_symbol_menu();
        });
        check(&mut s, "commit", &mut |s| {
            s.commit();
        });
        check(&mut s, "reset", &mut |s| s.reset());
        check(&mut s, "set_output_simplified", &mut |s| {
            s.set_output_simplified(false)
        });
        check(&mut s, "set_personal_store", &mut |s| {
            s.set_personal_store(crate::personal::Store::new())
        });
        check(&mut s, "clear_ja_lane_grace", &mut |s| {
            s.clear_ja_lane_grace()
        });
        check(&mut s, "add_composition_word", &mut |s| {
            s.add_composition_word(0, 1);
        });
    }

    #[test]
    fn private_commit_does_not_enter_left_context() {
        // SEC-5：私密送出不進左文；一般送出進左文。
        let mut s = session();
        type_syllable(&mut s, "ㄕˋ");
        let mut enter = Key::new(KeyCode::Enter, None, false);
        enter.private = true;
        s.press(enter);
        assert!(s.private);
        assert_eq!(s.commit(), "甲");
        assert_eq!(s.committed(), "", "私密文字不得進左文");
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "甲");
        assert_eq!(s.committed(), "甲");
    }
}
