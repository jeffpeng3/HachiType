//! `HostSession`：engine 進程內的 host frontend。
//!
//! 包住 [`ht_core::Session`]，持有外殼原本自己保存的狀態（中英模式、Shift
//! 單按、Caps、焦點／欄位、畫面版本），並以事件驅動：adapter 送
//! [`HostEvent`]，拿回一個 [`Frame`]。
//!
//! 這裡不做任何平台動作：不開組字、不畫候選窗、不碰 TSF。adapter 的工作是
//! 「把原始按鍵送進來、把 Frame 畫出來、把 `committed` 寫進文件」。

use std::ops::{Deref, DerefMut};

use ht_core::session::Session;
use ht_core::{KeyCode, Snapshot};
use ht_proto::Response;

use super::decide::{self, KeyOutcome, SelectOutcome};
use super::event::{FieldClass, FocusObs, HostEvent, HostKey, ShiftSide};
use super::frame::{Frame, HostAction};
use super::route::{self, Route, RouteState, ShiftTap};
use super::HostConfig;

/// `OnTestKeyDown` 的答案。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    /// 這一鍵會不會被吃掉。
    pub consumed: bool,
    /// 交還宿主之前要不要先送出組字（#106）。
    ///
    /// `consumed = false` 且這裡是 `true` 時，adapter 要先送一次同一個鍵的
    /// [`HostEvent::Key`]（引擎會送出組字並回 `Pass`），再讓宿主處理這一鍵。
    /// 問的時候不改狀態，所以不能由 `probe` 自己送出。
    pub commit_first: bool,
}

/// 引擎進程內的 host frontend。
pub struct HostSession {
    core: Session,
    config: HostConfig,
    /// 最近一次呈現的畫面；路由的 composing／navigating 由它決定。
    presented: Snapshot,
    /// 中英模式由外殼持有（引擎的 `toggle` 是 no-op）。
    english: bool,
    /// 最近一次按鍵的 Caps Lock 狀態。
    caps: bool,
    /// 畫面版本；候選點選要帶回同一個值。
    revision: u32,
    /// 目前欄位類別。
    field: FieldClass,
    /// 是否在 TSF 的安全模式。
    secure: bool,
    left_shift: ShiftTap,
    right_shift: ShiftTap,
}

impl HostSession {
    /// 用既有的核心 session 與設定建立 frontend。
    pub fn new(core: Session, config: HostConfig) -> Self {
        Self {
            core,
            config,
            presented: Snapshot::default(),
            english: false,
            caps: false,
            revision: 0,
            field: FieldClass::Normal,
            secure: false,
            left_shift: ShiftTap::default(),
            right_shift: ShiftTap::default(),
        }
    }

    /// 用核心 session 自己的設定建立 frontend（idle_keys、Ctrl 標點都從
    /// `SessionConfig` 推出來）。
    pub fn from_session(core: Session) -> Self {
        let config = HostConfig::from_session(&core);
        Self::new(core, config)
    }

    /// 核心 session。
    pub fn core(&self) -> &Session {
        &self.core
    }

    /// 核心 session（可變）；設定熱重載與學習資料操作走這裡。
    pub fn core_mut(&mut self) -> &mut Session {
        &mut self.core
    }

    /// 目前的 host 設定。
    pub fn config(&self) -> &HostConfig {
        &self.config
    }

    /// 換一份 host 設定（設定熱重載）。
    pub fn set_config(&mut self, config: HostConfig) {
        self.config = config;
    }

    /// 最近一次呈現的畫面。
    pub fn presented(&self) -> &Snapshot {
        &self.presented
    }

    /// 目前的中英模式。
    pub fn english(&self) -> bool {
        self.english
    }

    /// 最近一次按鍵的 Caps Lock 狀態。
    pub fn caps(&self) -> bool {
        self.caps
    }

    /// 畫面版本。
    pub fn revision(&self) -> u32 {
        self.revision
    }

    /// 目前欄位類別。
    pub fn field(&self) -> FieldClass {
        self.field
    }

    /// 設定中英模式（開機的 `start_mode` 或狀態列）。
    pub fn set_english(&mut self, english: bool) {
        self.english = english;
    }

    /// `OnTestKeyDown`：只問這一鍵會不會被吃掉，不改任何狀態。
    ///
    /// 欄位被擋下時一律回「不吃」：密碼欄位的按鍵不能因為「問一下」就變成
    /// 輸入法的。
    pub fn probe(&self, key: &HostKey) -> Probe {
        if self.blocked() {
            return Probe {
                consumed: false,
                commit_first: false,
            };
        }
        match route::route(key, self.route_state(), &self.config) {
            Route::Pass { commit_first } => Probe {
                consumed: false,
                commit_first,
            },
            _ => Probe {
                consumed: true,
                commit_first: false,
            },
        }
    }

    /// 處理一個 host 事件。
    pub fn handle(&mut self, event: HostEvent) -> Frame {
        match event {
            HostEvent::Key(key) => self.handle_key(&key),
            HostEvent::KeyUp(key) => self.handle_key_up(&key),
            HostEvent::Probe(key) => {
                let probe = self.probe(&key);
                // Probe 只問答案，不改畫面也不推進 revision；否則畫面開著的
                // 候選點選（帶回同一個 revision）會被一次探測作廢。
                Frame {
                    route: Route::None,
                    action: if probe.consumed {
                        HostAction::Consume
                    } else {
                        HostAction::Pass
                    },
                    committed: None,
                    state: self.state_response(Some(probe.consumed)),
                    revision: self.revision,
                    english: self.english,
                    commit_first: probe.commit_first,
                }
            }
            HostEvent::Focus(obs) => self.focus(obs),
            HostEvent::Select { revision, id } => self.select(revision, id),
            HostEvent::Idle => self.idle(),
            HostEvent::Toggle => self.toggle(),
            HostEvent::CompositionTerminated => self.composition_terminated(),
            HostEvent::CompositionChanged => self.composition_changed(),
        }
    }

    /// 按下（`OnKeyDown`）。
    pub fn handle_key(&mut self, key: &HostKey) -> Frame {
        self.caps = key.caps;
        self.observe_shift(key);
        if self.blocked() {
            return self.blocked_frame(Route::Pass {
                commit_first: false,
            });
        }
        let route = route::route(key, self.route_state(), &self.config);
        match route.clone() {
            Route::Pass { commit_first } => {
                let committed = if commit_first {
                    let text = self.core.commit();
                    self.presented = self.core.snapshot();
                    (!text.is_empty()).then_some(text)
                } else {
                    None
                };
                let state = match &committed {
                    Some(text) => {
                        Response::state_with_committed(self.presented.clone(), Some(false), text)
                    }
                    None => self.state_response(Some(false)),
                };
                self.event_frame(route, HostAction::Pass, committed, state)
            }
            Route::Literal { text } => {
                // 與管線 `Request::Literal` 一致：字面不是羅馬字事件，日文
                // lane grace 不能跨過它。
                self.core.clear_ja_lane_grace();
                self.presented = self.core.literal(&text);
                // 字面已經接進組字；英文 printable 只有這一條路徑，引擎就算
                // 沒處理也不能交還宿主（否則同一鍵會被打進文件兩次）。
                self.event_frame(
                    route,
                    HostAction::Consume,
                    None,
                    self.state_response(Some(true)),
                )
            }
            Route::Chord { chord, action } => {
                // 快捷鍵走核心的 action；命中就吃掉，沒命中交還宿主。與管線
                // 的 `apply_keymap` 一樣，快捷鍵不是羅馬字事件，先清 ja grace。
                self.core.clear_ja_lane_grace();
                let accepted = self.core.command(&action);
                log::debug!("host chord {chord} action={action} accepted={accepted}");
                self.presented = self.core.snapshot();
                self.event_frame(
                    route,
                    if accepted {
                        HostAction::Consume
                    } else {
                        HostAction::Pass
                    },
                    None,
                    self.state_response(Some(accepted)),
                )
            }
            Route::Key { protocol }
            | Route::Convert { protocol }
            | Route::CtrlPunct { protocol } => {
                let Some(mut core_key) = route::core_key_from_protocol(&protocol) else {
                    return self.event_frame(
                        Route::Pass {
                            commit_first: false,
                        },
                        HostAction::Pass,
                        None,
                        self.state_response(Some(false)),
                    );
                };
                core_key.caps = key.caps;
                // 私密欄位照常輸入，但不寫入學習資料（fail-closed 不變）。
                core_key.private = self.field == FieldClass::Private;
                self.apply_core_key(route, core_key)
            }
            Route::None => self.event_frame(
                route,
                HostAction::Pass,
                None,
                self.state_response(Some(false)),
            ),
        }
    }

    /// 放開（`OnKeyUp`）：只有單按 Shift 切換中英。
    ///
    /// 單按 Shift 的放開**不交給輸入法吃掉**（`HostAction::Pass`／
    /// `handled = false`）：與既有 TSF `OnKeyUp` 對 Shift 一律回
    /// `Ok(false)` 一致。切換中英是 edge 的副作用，宿主仍會收到這次 keyup。
    /// 「keydown 吃掉、keyup 也吃掉」的 vk 記錄留在 adapter：那是宿主訊息
    /// 配對，不是決策。
    pub fn handle_key_up(&mut self, key: &HostKey) -> Frame {
        let Some(side) = key.shift_side() else {
            return self.event_frame(
                Route::None,
                HostAction::Pass,
                None,
                self.state_response(Some(false)),
            );
        };
        if self.blocked() {
            return self.blocked_frame(Route::None);
        }
        let modified = key.modifiers.command();
        let tap = match side {
            ShiftSide::Left => &mut self.left_shift,
            ShiftSide::Right => &mut self.right_shift,
        };
        let released = tap.release(modified, key.mouse, key.time_ms, self.config.shift.tap_ms);
        if !released || !self.config.shift.toggles(side) {
            return self.event_frame(
                Route::None,
                HostAction::Pass,
                None,
                self.state_response(Some(false)),
            );
        }
        self.english = !self.english;
        self.event_frame(
            Route::None,
            HostAction::Pass,
            None,
            self.state_response(Some(false)),
        )
    }

    /// 焦點／欄位觀察更新。
    ///
    /// - 失焦：一律送出組字（使用者定案：不管候選窗開著與否）。
    /// - 欄位被擋下或安全模式：清掉畫面與 Shift 單按狀態，之後的按鍵全部
    ///   交還宿主。引擎端的組字不清：欄位回到可用時仍要看得到原本的組字。
    pub fn focus(&mut self, obs: FocusObs) -> Frame {
        self.field = obs.field;
        self.secure = obs.secure;
        if !obs.focused {
            let committed = Some(self.core.commit()).filter(|text| !text.is_empty());
            self.presented = self.core.snapshot();
            self.reset_shift();
            let state = match &committed {
                Some(text) => {
                    Response::state_with_committed(self.presented.clone(), Some(false), text)
                }
                None => self.state_response(Some(false)),
            };
            return self.event_frame(Route::None, HostAction::Pass, committed, state);
        }
        if self.blocked() {
            return self.blocked_frame(Route::None);
        }
        // 欄位恢復成可用時重新呈現引擎端保留的組字（blocked 時 presented 被
        // 清成空畫面，不清核心組字）。
        self.presented = self.core.snapshot();
        self.event_frame(
            Route::None,
            HostAction::Pass,
            None,
            self.state_response(Some(false)),
        )
    }

    /// 候選窗點選；帶回畫面上的 `revision` 與候選 `id`。
    pub fn select(&mut self, revision: u32, id: i64) -> Frame {
        if self.blocked() || revision != self.revision || id < 0 {
            return self.event_frame(
                Route::None,
                HostAction::Pass,
                None,
                self.state_response(Some(false)),
            );
        }
        match decide::apply_select(&mut self.core, id as usize) {
            SelectOutcome::Committed { text } => {
                self.presented = self.core.snapshot();
                let state = Response::committed(text.clone(), self.presented.clone());
                self.event_frame(Route::None, HostAction::Consume, Some(text), state)
            }
            SelectOutcome::Applied { snapshot, handled } => {
                self.presented = *snapshot;
                self.event_frame(
                    Route::None,
                    if handled {
                        HostAction::Consume
                    } else {
                        HostAction::Pass
                    },
                    None,
                    self.state_response(Some(handled)),
                )
            }
        }
    }

    /// 停頓：注音 settle 重解與日文ライブ変換。
    pub fn idle(&mut self) -> Frame {
        if self.blocked() {
            return self.blocked_frame(Route::None);
        }
        let (snapshot, handled) = decide::apply_idle(&mut self.core);
        self.presented = snapshot;
        self.event_frame(
            Route::None,
            HostAction::Consume,
            None,
            self.state_response(Some(handled)),
        )
    }

    /// 狀態列／輸入指示器切換中英。
    pub fn toggle(&mut self) -> Frame {
        self.english = !self.english;
        self.event_frame(
            Route::None,
            HostAction::Consume,
            None,
            self.state_response(Some(true)),
        )
    }

    /// 宿主終止了組字：丟掉組字，不送出。
    ///
    /// 對應 0c 的 `cancel`（`ht-tsf` 也是送 Escape）。CUAS 完成組字那一條路
    /// 不走這裡，它由 adapter 判定。
    pub fn composition_terminated(&mut self) -> Frame {
        self.presented = self
            .core
            .press(ht_core::Key::new(KeyCode::Escape, None, false));
        self.event_frame(
            Route::None,
            HostAction::Pass,
            None,
            self.state_response(Some(true)),
        )
    }

    /// 宿主改寫了組字：重新呈現目前狀態。
    ///
    /// 被擋下的欄位／安全模式一律 fail-closed：不得把核心保留的組字放回
    /// `presented`，與 [`Self::blocked_frame`] 相同。
    pub fn composition_changed(&mut self) -> Frame {
        if self.blocked() {
            return self.blocked_frame(Route::None);
        }
        self.presented = self.core.snapshot();
        self.event_frame(
            Route::None,
            HostAction::Pass,
            None,
            self.state_response(Some(false)),
        )
    }

    /// 欄位被擋下或安全模式：fail-closed。
    fn blocked(&self) -> bool {
        self.secure || self.field == FieldClass::Blocked
    }

    /// 欄位被擋下時的畫面：空的、交還宿主。
    fn blocked_frame(&mut self, route: Route) -> Frame {
        self.presented = Snapshot::default();
        self.reset_shift();
        self.event_frame(
            route,
            HostAction::Pass,
            None,
            Response::state_with_handled(Snapshot::default(), Some(false)),
        )
    }

    /// 把語意鍵送進核心，並依 `KeyOutcome` 產生 Frame。
    fn apply_core_key(&mut self, route: Route, core_key: ht_core::Key) -> Frame {
        match decide::apply_key(&mut self.core, core_key) {
            KeyOutcome::Committed { text } => {
                self.presented = self.core.snapshot();
                let state = Response::committed(text.clone(), self.presented.clone());
                self.event_frame(route, HostAction::Consume, Some(text), state)
            }
            KeyOutcome::Handled { snapshot, handled } => {
                self.presented = *snapshot;
                self.event_frame(
                    route,
                    if handled {
                        HostAction::Consume
                    } else {
                        HostAction::Pass
                    },
                    None,
                    self.state_response(Some(handled)),
                )
            }
        }
    }

    /// 路由用的 host 狀態。
    fn route_state(&self) -> RouteState {
        RouteState {
            english: self.english,
            composing: self.presented.composing(),
            navigating: self.presented.navigating,
            menu_open: self.presented.menu.is_some(),
        }
    }

    /// 目前的畫面轉成協定狀態。
    fn state_response(&self, handled: Option<bool>) -> Response {
        Response::state_with_handled(self.presented.clone(), handled)
    }

    /// 建立 Frame 並推進畫面版本。
    fn event_frame(
        &mut self,
        route: Route,
        action: HostAction,
        committed: Option<String>,
        state: Response,
    ) -> Frame {
        self.revision = self.revision.wrapping_add(1).max(1);
        Frame {
            route,
            action,
            committed,
            state,
            revision: self.revision,
            english: self.english,
            commit_first: false,
        }
    }

    /// 觀察 Shift 按下（左右各自）。
    fn observe_shift(&mut self, key: &HostKey) {
        let modified = key.modifiers.command();
        let right = key.shift_side() == Some(ShiftSide::Right);
        let left = key.shift_side() == Some(ShiftSide::Left);
        self.right_shift
            .observe(right, key.repeat, modified, key.time_ms, key.mouse);
        self.left_shift
            .observe(left, key.repeat, modified, key.time_ms, key.mouse);
    }

    /// 清掉 Shift 單按狀態（失焦、欄位被擋）。
    fn reset_shift(&mut self) {
        self.left_shift = ShiftTap::default();
        self.right_shift = ShiftTap::default();
    }
}

impl HostSession {
    /// 把 `presented` 對齊到核心目前快照；舊 `Request` op 直接動核心後呼叫。
    ///
    /// 畫面真的變了才推進 revision：舊 op 的呼叫端不帶 revision，但之後若
    /// 有人用同一個 session 送 `Select`，舊 revision 就不能再命中。
    pub fn sync_presented(&mut self) {
        let snapshot = self.core.snapshot();
        if snapshot != self.presented {
            self.presented = snapshot;
            self.revision = self.revision.wrapping_add(1).max(1);
        }
    }
}

impl Deref for HostSession {
    type Target = Session;

    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

impl DerefMut for HostSession {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.core
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::event::{Modifiers, NamedKey};
    use ht_core::session::SessionConfig;
    use ht_core::Mode;

    fn session() -> HostSession {
        let config = SessionConfig {
            mode: Mode::Mixed,
            learning: false,
            ..SessionConfig::default()
        };
        let host = HostConfig::from_session_config(&config)
            .with_idle_keys("`abcdefghijklmnopqrstuvwxyz,./;12345");
        HostSession::new(Session::new(config), host)
    }

    fn press(host: &mut HostSession, key: HostKey) -> Frame {
        host.handle(HostEvent::Key(key))
    }

    #[test]
    fn typing_letters_starts_a_composition_and_enter_commits() {
        let mut host = session();
        for ch in "ji3".chars() {
            let frame = press(&mut host, HostKey::char(ch));
            assert_eq!(frame.action, HostAction::Consume, "{ch} 要被吃掉");
        }
        let preedit = host.presented().preedit.clone();
        assert!(!preedit.is_empty(), "字母要開一段組字");
        let frame = press(&mut host, HostKey::named(NamedKey::Enter));
        assert_eq!(frame.committed(), Some(preedit.as_str()));
        assert_eq!(frame.action, HostAction::Consume);
        assert!(host.presented().preedit.is_empty());
    }

    #[test]
    fn probe_answers_without_changing_anything() {
        let host = session();
        let before = host.presented().clone();
        let revision = host.revision();
        assert!(
            host.probe(&HostKey::char('j')).consumed,
            "j 在 idle_keys 內"
        );
        assert!(
            !host.probe(&HostKey::char('6')).consumed,
            "6 不在 idle_keys 內"
        );
        assert_eq!(host.presented(), &before);
        assert_eq!(host.revision(), revision, "probe 不改畫面版本");
    }

    #[test]
    fn english_mode_passes_printables_but_literals_during_composition() {
        let mut host = session();
        host.set_english(true);
        let frame = press(&mut host, HostKey::char('a'));
        assert_eq!(frame.action, HostAction::Pass, "英文模式沒有組字時交還宿主");
        assert!(host.presented().preedit.is_empty());

        // 先切回中文打一段組字，再切英文：組字中的英文 printable 走字面。
        host.set_english(false);
        press(&mut host, HostKey::char('j'));
        host.set_english(true);
        let frame = press(&mut host, HostKey::char('A').with_shift());
        assert_eq!(frame.action, HostAction::Consume);
        assert_eq!(frame.route, Route::Literal { text: "A".into() });
        assert!(host.presented().preedit.contains('A'));
    }

    #[test]
    fn blocked_field_passes_every_key_and_clears_the_presentation() {
        let mut host = session();
        press(&mut host, HostKey::char('j'));
        assert!(!host.presented().preedit.is_empty());

        let frame = host.handle(HostEvent::Focus(FocusObs {
            field: FieldClass::Blocked,
            secure: false,
            focused: true,
        }));
        assert_eq!(frame.action, HostAction::Pass);
        assert_eq!(host.presented().preedit, "", "被擋下的欄位不呈現組字");
        assert!(
            !host.probe(&HostKey::char('j')).consumed,
            "被擋下時什麼鍵都不吃"
        );

        let frame = press(&mut host, HostKey::char('j'));
        assert_eq!(frame.action, HostAction::Pass);
        assert!(host.presented().preedit.is_empty());
    }

    #[test]
    fn probing_a_pass_key_reports_the_commit_first() {
        let mut host = session();
        for ch in "ji".chars() {
            press(&mut host, HostKey::char(ch));
        }
        let probe = host.probe(&HostKey::named(NamedKey::PageDown));
        assert!(!probe.consumed, "PageDown 交還宿主");
        assert!(probe.commit_first, "但組字要先送出");
        assert_eq!(host.presented().preedit, "ㄨㄛ", "probe 不改狀態");
        let revision = host.revision();
        let frame = host.handle(HostEvent::Probe(HostKey::named(NamedKey::PageDown)));
        assert_eq!(frame.action, HostAction::Pass);
        assert!(
            frame.commit_first,
            "Frame 要帶 adapter 可執行的 commit_first"
        );
        assert_eq!(frame.revision, revision, "Probe 不推進 revision");
        assert_eq!(host.presented().preedit, "ㄨㄛ", "Probe 不改呈現");
        let wire = frame.into_host_frame();
        assert!(wire.commit_first, "HostFrame 要保留 commit_first");
        wire.validate()
            .expect("commit_first probe frame 要能 validate");

        // 真正的 Key 事件本身已經 commit 再 pass，不需第二次 commit_first。
        let frame = press(&mut host, HostKey::named(NamedKey::PageDown));
        assert_eq!(frame.action, HostAction::Pass);
        assert_eq!(frame.committed(), Some("ㄨㄛ"));
        assert!(!frame.commit_first, "Key 事件不重複要求 commit_first");
        assert!(host.presented().preedit.is_empty());
    }

    #[test]
    fn composition_changed_is_fail_closed_in_a_blocked_field() {
        let mut host = session();
        press(&mut host, HostKey::char('j'));
        assert_eq!(host.presented().preedit, "ㄨ");
        host.handle(HostEvent::Focus(FocusObs {
            field: FieldClass::Blocked,
            secure: false,
            focused: true,
        }));
        let frame = host.handle(HostEvent::CompositionChanged);
        assert_eq!(frame.action, HostAction::Pass);
        assert_eq!(frame.handled(), Some(false));
        assert_eq!(
            frame.preedit(),
            "",
            "blocked 時 composition_changed 不得露出組字"
        );
        assert_eq!(host.presented().preedit, "");
    }

    #[test]
    fn losing_focus_commits_the_composition() {
        let mut host = session();
        for ch in "ji3".chars() {
            press(&mut host, HostKey::char(ch));
        }
        let preedit = host.presented().preedit.clone();
        assert!(!preedit.is_empty());
        let frame = host.handle(HostEvent::Focus(FocusObs {
            field: FieldClass::Normal,
            secure: false,
            focused: false,
        }));
        assert_eq!(frame.committed(), Some(preedit.as_str()), "失焦要送出組字");
        assert!(host.presented().preedit.is_empty());
    }

    #[test]
    fn right_shift_tap_toggles_but_chords_and_long_presses_do_not() {
        let mut host = session();
        let shift = NamedKey::Shift(ShiftSide::Right);
        press(&mut host, HostKey::named(shift).at(0));
        let frame = host.handle(HostEvent::KeyUp(HostKey::named(shift).at(100)));
        assert_eq!(
            frame.action,
            HostAction::Pass,
            "Shift keyup 不吃，與 TSF 一致"
        );
        assert_eq!(frame.handled(), Some(false), "Shift keyup 不算輸入法處理");
        assert!(host.english(), "單按右 Shift 切換中英");

        // 長按（超過時限）不切換。
        press(&mut host, HostKey::named(shift).at(1_000));
        let frame = host.handle(HostEvent::KeyUp(HostKey::named(shift).at(1_500)));
        assert_eq!(frame.action, HostAction::Pass);
        assert!(host.english(), "超過時限不切換");

        // Shift＋字母不切換。
        press(&mut host, HostKey::named(shift).at(2_000));
        press(
            &mut host,
            HostKey::char('A')
                .with_modifiers(Modifiers::SHIFT)
                .at(2_010),
        );
        host.handle(HostEvent::KeyUp(HostKey::named(shift).at(2_050)));
        assert!(host.english(), "Shift＋字母不切換");
    }

    #[test]
    fn left_shift_does_not_toggle_by_default() {
        let mut host = session();
        let shift = NamedKey::Shift(ShiftSide::Left);
        press(&mut host, HostKey::named(shift).at(0));
        let frame = host.handle(HostEvent::KeyUp(HostKey::named(shift).at(50)));
        assert_eq!(frame.action, HostAction::Pass);
        assert!(!host.english());
    }

    #[test]
    fn selecting_an_old_revision_is_ignored() {
        let mut host = session();
        for ch in "ji3".chars() {
            press(&mut host, HostKey::char(ch));
        }
        press(&mut host, HostKey::named(NamedKey::Down));
        let revision = host.revision();
        let frame = host.select(revision, 0);
        assert_eq!(
            frame.action,
            HostAction::Consume,
            "同一個 revision 可以點選"
        );
        let frame = host.select(revision - 1, 0);
        assert_eq!(frame.action, HostAction::Pass, "舊 revision 的點選要忽略");
    }

    #[test]
    fn host_terminated_composition_is_discarded() {
        let mut host = session();
        for ch in "ji3".chars() {
            press(&mut host, HostKey::char(ch));
        }
        let frame = host.handle(HostEvent::CompositionTerminated);
        assert_eq!(frame.committed(), None, "宿主終止不送出文字");
        assert!(host.presented().preedit.is_empty());
    }

    #[test]
    fn probe_event_does_not_bump_revision_or_invalidate_select() {
        let mut host = session();
        for ch in "ji3".chars() {
            press(&mut host, HostKey::char(ch));
        }
        press(&mut host, HostKey::named(NamedKey::Down));
        let revision = host.revision();
        let frame = host.handle(HostEvent::Probe(HostKey::char('j')));
        assert_eq!(frame.action, HostAction::Consume);
        assert_eq!(frame.revision, revision, "Probe 不得推進畫面版本");
        assert_eq!(host.revision(), revision);
        let frame = host.select(revision, 0);
        assert_eq!(
            frame.action,
            HostAction::Consume,
            "Probe 之後同一個 revision 的候選點選仍然有效"
        );
    }

    #[test]
    fn field_restore_shows_the_preserved_composition_again() {
        let mut host = session();
        press(&mut host, HostKey::char('j'));
        assert_eq!(host.presented().preedit, "ㄨ");
        let frame = host.handle(HostEvent::Focus(FocusObs {
            field: FieldClass::Blocked,
            secure: false,
            focused: true,
        }));
        assert_eq!(frame.preedit(), "", "被擋下時畫面清空");
        let frame = host.handle(HostEvent::Focus(FocusObs {
            field: FieldClass::Normal,
            secure: false,
            focused: true,
        }));
        assert_eq!(
            frame.preedit(),
            "ㄨ",
            "欄位恢復後要重新呈現引擎端保留的組字"
        );
    }

    #[test]
    fn private_field_does_not_write_learning() {
        use ht_core::lattice::{InMemoryLexicon, LexEntry};
        use ht_core::zh::keyboard::Keyboard;
        use ht_core::zh::syllable::parse_reading;
        use std::sync::Arc;

        let mut lexicon = InMemoryLexicon::new();
        for (surface, reading) in [("風", "ㄈㄥ"), ("景", "ㄐㄧㄥˇ"), ("風景", "ㄈㄥ ㄐㄧㄥˇ")]
        {
            lexicon.push(LexEntry::new(surface, reading, 0, 0));
        }
        let config = SessionConfig {
            mode: Mode::Mixed,
            learning: true,
            zh_lexicon: Some(Arc::new(lexicon)),
            ..SessionConfig::default()
        };
        let host_config = HostConfig::from_session_config(&config)
            .with_idle_keys("`abcdefghijklmnopqrstuvwxyz1234567890,./;");
        let mut host = HostSession::new(Session::new(config), host_config);
        let type_reading = |host: &mut HostSession, reading: &str| {
            let keyboard = Keyboard::standard();
            for syllable in parse_reading(reading) {
                let keys = keyboard.keys(&syllable).expect("音節要有按鍵");
                for ch in keys.chars() {
                    press(host, HostKey::char(ch));
                }
            }
        };
        let commit_current = |host: &mut HostSession| {
            let frame = press(host, HostKey::named(NamedKey::Enter));
            let mut text = frame.committed().map(str::to_string);
            if text.is_none() {
                let frame = press(host, HostKey::named(NamedKey::Enter));
                text = frame.committed().map(str::to_string);
            }
            text.or_else(|| {
                let text = host.core_mut().commit();
                (!text.is_empty()).then_some(text)
            })
        };

        let before = host.core().personal().clone();
        host.handle(HostEvent::Focus(FocusObs {
            field: FieldClass::Private,
            secure: false,
            focused: true,
        }));
        type_reading(&mut host, "ㄈㄥ");
        type_reading(&mut host, "ㄐㄧㄥˇ");
        press(&mut host, HostKey::named(NamedKey::Down));
        let text = commit_current(&mut host).expect("要送出風景");
        assert_eq!(text, "風景");
        assert_eq!(
            host.core().personal(),
            &before,
            "private 欄位不得寫入個人學習"
        );

        // 對照組：同樣的輸入在一般欄位會學習，證明上面的斷言真的看到學習路徑。
        host.handle(HostEvent::Focus(FocusObs {
            field: FieldClass::Normal,
            secure: false,
            focused: true,
        }));
        type_reading(&mut host, "ㄈㄥ");
        type_reading(&mut host, "ㄐㄧㄥˇ");
        press(&mut host, HostKey::named(NamedKey::Down));
        let text = commit_current(&mut host).expect("要再送出風景");
        assert_eq!(text, "風景");
        assert_ne!(
            host.core().personal(),
            &before,
            "一般欄位要能學習；private 的斷言才有意義"
        );
    }

    #[test]
    fn literal_route_clears_the_japanese_lane_grace() {
        let mut host = session();
        // 用字面「あ」組字再送出，讓核心裝上日文 lane grace（不需外部資料）。
        host.presented = host.core_mut().literal("あ");
        let frame = press(&mut host, HostKey::named(NamedKey::Enter));
        assert_eq!(frame.committed(), Some("あ"));
        assert!(host.presented().preedit.is_empty());
        // 日文送出後畫面是空的，但 grace 還在；人工讓路線看到組字中，才能
        // 走 Route::Literal（正常流程第一個字母按鍵會先消耗 grace）。
        host.presented = Snapshot::from_preedit("x");
        let before = host.core().epoch();
        let literal = press(&mut host, HostKey::char('J').with_shift());
        assert_eq!(literal.route.as_str(), "literal");
        assert_eq!(
            host.core().epoch(),
            before + 2,
            "Route::Literal 要先 clear_ja_lane_grace（+1）再 literal（+1），與管線 Request::Literal 相同"
        );
    }

    #[test]
    fn toggle_flips_the_mode_and_keeps_the_composition() {
        let mut host = session();
        press(&mut host, HostKey::char('j'));
        let frame = host.handle(HostEvent::Toggle);
        assert_eq!(frame.action, HostAction::Consume);
        assert!(host.english());
        assert!(!host.presented().preedit.is_empty(), "切換模式不動組字");
    }
}
