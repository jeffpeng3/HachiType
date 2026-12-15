//! 讀不到 InputScope 屬性時的欄位政策（Linux 也編、也測）。
//!
//! 傳統文字框（記事本類的 `Edit`／`RichEdit`）與 IMM32 程式經系統相容層（CUAS）
//! 橋接的欄位都沒有 InputScope 屬性：那是「沒有實作這個屬性的舊程式」，不是
//! 「不知道是不是密碼欄」。欄位類別只能從焦點視窗的原生樣式與 MSAA 判定；觀察值
//! 由 `privacy` 收集（Win32），判斷本身不碰任何 Win32 型別，所以 Linux 也能測。

/// 欄位政策。密碼、PIN、唯讀欄位不送引擎；無法判斷（不確定）時 fail-closed
/// 視為 Private，且該 context 在目前 epoch 的第一鍵回 Blocked、不送引擎，
/// 之後才以 Private 組字（SEC-11）。只標 IS_PRIVATE 的欄位
/// （Chrome 無痕／訪客、Firefox 私密視窗的所有欄位都是）照常組字，但整段組字以
/// private 送引擎：不學習、不補標點、不做神經重排，外殼也不讀前文。
///
/// 「沒有 InputScope 屬性」不算不確定：那是沒有實作這個屬性的舊程式（傳統
/// EDIT／RichEdit、CUAS 橋接欄位），欄位類別由原生樣式與 MSAA 判定，見
/// [`legacy_field`]。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Blocked,
    Private,
    Open,
}

/// 焦點視窗的種類（只有類別與狀態，不含文字與鍵碼）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FocusKind {
    /// 原生 EDIT／RichEdit。`plain`：不是密碼（ES_PASSWORD／EM_GETPASSWORDCHAR）
    /// 也不是唯讀（ES_READONLY）樣式。
    NativeEdit { plain: bool },
    /// OneNote 的文件畫布：沒有 InputScope，MSAA 在行程內也查不到。
    DocumentCanvas,
    /// Windows App SDK（WinUI 3）XAML island 的文字框。`touch_prediction`：宿主開了
    /// 觸控鍵盤的文字預測或自動校正（TS_SS_TKB*）。
    XamlIsland { touch_prediction: bool },
    /// 其他自訂視窗。`msaa_secret`：MSAA 標成保護（密碼）、唯讀或停用。
    Other { msaa_secret: bool },
}

/// 讀不到 InputScope 屬性時對焦點視窗的觀察。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FocusObservation {
    /// 焦點屬於這個 context 的 view（或它的子視窗）、本行程、可用。
    pub in_context: bool,
    /// context 是 IMM32 程式經系統相容層（CUAS）的暫時 context：TS_SS_TRANSITORY
    /// 有、TS_SS_NOHIDDENTEXT 沒有。
    pub imm32_transient: bool,
    pub kind: FocusKind,
}

/// 讀不到 InputScope 屬性時的欄位政策；`None` 是「不知道按鍵會進哪個欄位」，由
/// 呼叫端維持 SEC-11 的 fail-closed（Private 分類、該 context 第一鍵 Blocked）。
///
/// 焦點屬於這個 context 的 view 時照觀察到的類別判定。CUAS 的暫時 context 的
/// active view 是系統的 IME 視窗、不是文字框（install-smoke 第 13 項的 tsf.log：
/// `IMM32 程式經系統相容層 status=0x4 focus=Edit`），焦點因此對不上 view；
/// IMM32 的文字框（EDIT、RichEdit）一樣用原生樣式判定：一般 EDIT 照常組字，
/// ES_PASSWORD／唯讀每一鍵都擋。焦點不是原生 EDIT（Photoshop 的畫布等）時仍回
/// `None`。
pub(crate) fn legacy_field(observation: FocusObservation) -> Option<Field> {
    let field = match observation.kind {
        FocusKind::NativeEdit { plain: true } => Field::Open,
        FocusKind::NativeEdit { plain: false } => Field::Blocked,
        FocusKind::DocumentCanvas => Field::Open,
        FocusKind::XamlIsland {
            touch_prediction: true,
        } => Field::Open,
        FocusKind::XamlIsland {
            touch_prediction: false,
        } => Field::Private,
        FocusKind::Other { msaa_secret: true } => Field::Blocked,
        FocusKind::Other { msaa_secret: false } => Field::Private,
    };
    // 焦點屬於這個 context 的 view 才算數；唯一的例外是 IMM32 程式經系統相容層的
    // 暫時 context：view 是系統的 IME 視窗，焦點的原生 EDIT 才是文字框。
    let trusted = observation.in_context
        || (observation.imm32_transient
            && matches!(observation.kind, FocusKind::NativeEdit { .. }));
    trusted.then_some(field)
}

/// `RequestEditSession` 沒有給出 InputScope 的結果時的欄位政策：宿主選擇非同步
/// （`TF_S_ASYNC`，`DoEditSession` 稍後才跑）、讀不到選取範圍或 scope 內容、或直接拒絕
/// edit session，當下都拿不到結果，但焦點的原生樣式／MSAA 是同步讀得到的事實。
///
/// 判得出明確的 `Open`／`Blocked` 就採用它（IMM32／CUAS 暫時 context 的原生 EDIT 走
/// [`legacy_field`] 的 native EDIT 路徑），呼叫端不必等排水；`Private`（自訂欄位、XAML
/// island 沒開預測）與 `None` 仍回 `None`：只知道「大概是自訂欄位」時維持 SEC-11 的
/// fail-closed（第一鍵 Blocked、之後 Private）。
pub(crate) fn unresolved_field(observation: Option<FocusObservation>) -> Option<Field> {
    match legacy_field(observation?)? {
        // 原生樣式、MSAA 或文件畫布已經說清楚按鍵會進哪種欄位。
        field @ (Field::Open | Field::Blocked) => Some(field),
        // `Private` 是「自訂欄位／只知道大概可編輯」那一邊：沒有 InputScope 的結果時照舊
        // fail-closed，等真正的結果或下一鍵再決定。
        Field::Private => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation(in_context: bool, imm32_transient: bool, kind: FocusKind) -> FocusObservation {
        FocusObservation {
            in_context,
            imm32_transient,
            kind,
        }
    }

    fn edit(plain: bool) -> FocusKind {
        FocusKind::NativeEdit { plain }
    }

    #[test]
    fn imm32_transient_edit_is_judged_by_the_native_style() {
        // install-smoke 第 13 項：探針的 EDIT 是 IMM32 程式經系統相容層（CUAS）的
        // 暫時 context（tsf.log：status=0x4、focus=Edit）。CUAS 的 active view 是
        // 系統的 IME 視窗，焦點對不上 view，但欄位類別由原生樣式判定得出來：
        // 一般 EDIT 照常組字（第一鍵要進引擎，不能變成字面 `j`）。
        assert_eq!(
            legacy_field(observation(false, true, edit(true))),
            Some(Field::Open),
            "IMM32 相容層的一般 EDIT 要照常組字"
        );
        // 密碼／唯讀樣式仍然擋，而且每一鍵都擋。
        assert_eq!(
            legacy_field(observation(false, true, edit(false))),
            Some(Field::Blocked),
            "IMM32 相容層的密碼 EDIT 每一鍵都擋"
        );
    }

    #[test]
    fn imm32_transient_focus_that_is_not_a_native_edit_stays_fail_closed() {
        // 焦點不是原生 EDIT（Photoshop 的畫布、自繪的文字框）：不知道按鍵會進哪裡，
        // 維持 SEC-11 的 fail-closed（第一鍵 Blocked、之後 Private），不因為是 IMM32
        // 程式就放行。
        for kind in [
            FocusKind::Other { msaa_secret: false },
            FocusKind::Other { msaa_secret: true },
            FocusKind::DocumentCanvas,
            FocusKind::XamlIsland {
                touch_prediction: true,
            },
        ] {
            assert_eq!(
                legacy_field(observation(false, true, kind)),
                None,
                "{kind:?}"
            );
        }
    }

    #[test]
    fn focus_outside_the_context_needs_an_imm32_transient_context() {
        // 自己實作 TSF 文字儲存的程式（UE 的 UnrealWindow、Chromium）不是 IMM32 的
        // 暫時 context：焦點對不上 view 時不能拿焦點視窗猜欄位。
        assert_eq!(legacy_field(observation(false, false, edit(true))), None);
        assert_eq!(legacy_field(observation(false, false, edit(false))), None);
    }

    #[test]
    fn missing_inputscope_result_uses_a_definite_native_edit_style() {
        // install-smoke 第 13 項：CUAS 的 EDIT context 對同步唯讀 edit session 回
        // TF_S_ASYNC（也可能讀不到選取範圍）。焦點是 IMM32 暫時 context 的原生 EDIT 時，
        // 原生樣式同步讀得到，不必等排水：一般 EDIT 第一鍵就進引擎（不能變成字面 `j`）。
        assert_eq!(
            unresolved_field(Some(observation(false, true, edit(true)))),
            Some(Field::Open),
            "IMM32 相容層的一般 EDIT：第一鍵要進引擎"
        );
        // 密碼／唯讀樣式同步判得出來，每一鍵都擋。
        assert_eq!(
            unresolved_field(Some(observation(false, true, edit(false)))),
            Some(Field::Blocked),
            "IMM32 相容層的密碼 EDIT：不必等排水就擋"
        );
        // 焦點屬於這個 context 的 view 時也一樣：原生 EDIT、OneNote 的文件畫布、
        // 開了文字預測的 XAML 文字框。
        assert_eq!(
            unresolved_field(Some(observation(true, false, edit(true)))),
            Some(Field::Open)
        );
        assert_eq!(
            unresolved_field(Some(observation(true, false, FocusKind::DocumentCanvas))),
            Some(Field::Open)
        );
        assert_eq!(
            unresolved_field(Some(observation(
                true,
                false,
                FocusKind::XamlIsland {
                    touch_prediction: true
                }
            ))),
            Some(Field::Open)
        );
        // MSAA 標成保護的自訂密碼欄：明確 Blocked。
        assert_eq!(
            unresolved_field(Some(observation(
                true,
                false,
                FocusKind::Other { msaa_secret: true }
            ))),
            Some(Field::Blocked)
        );
    }

    #[test]
    fn missing_inputscope_result_stays_fail_closed_for_unknown_fields() {
        // 讀不到焦點視窗（沒有焦點、焦點屬於別的行程）：還是不確定。
        assert_eq!(unresolved_field(None), None);
        // Chromium 的 0xc 不是 IMM32 相容層、焦點又對不上 view：不拿焦點視窗猜欄位。
        assert_eq!(
            unresolved_field(Some(observation(false, false, edit(true)))),
            None
        );
        assert_eq!(
            unresolved_field(Some(observation(false, false, edit(false)))),
            None
        );
        // IMM32 程式的畫布（焦點不是原生 EDIT）：不知道按鍵會進哪裡。
        assert_eq!(
            unresolved_field(Some(observation(
                false,
                true,
                FocusKind::Other { msaa_secret: false }
            ))),
            None
        );
        // 自訂欄位與關掉預測的 XAML 文字框是 Private（不學習、不讀前文），不是明確的
        // Open／Blocked：沒有 InputScope 的結果時照舊 fail-closed（第一鍵 Blocked、
        // 之後 Private）。
        assert_eq!(
            unresolved_field(Some(observation(
                true,
                false,
                FocusKind::Other { msaa_secret: false }
            ))),
            None
        );
        assert_eq!(
            unresolved_field(Some(observation(
                true,
                false,
                FocusKind::XamlIsland {
                    touch_prediction: false
                }
            ))),
            None
        );
    }

    #[test]
    fn focus_inside_the_context_keeps_the_observed_class() {
        assert_eq!(
            legacy_field(observation(true, false, edit(true))),
            Some(Field::Open)
        );
        assert_eq!(
            legacy_field(observation(true, false, edit(false))),
            Some(Field::Blocked)
        );
        assert_eq!(
            legacy_field(observation(true, false, FocusKind::DocumentCanvas)),
            Some(Field::Open)
        );
        assert_eq!(
            legacy_field(observation(
                true,
                false,
                FocusKind::XamlIsland {
                    touch_prediction: true
                }
            )),
            Some(Field::Open)
        );
        assert_eq!(
            legacy_field(observation(
                true,
                false,
                FocusKind::XamlIsland {
                    touch_prediction: false
                }
            )),
            Some(Field::Private)
        );
        assert_eq!(
            legacy_field(observation(
                true,
                false,
                FocusKind::Other { msaa_secret: true }
            )),
            Some(Field::Blocked)
        );
        assert_eq!(
            legacy_field(observation(
                true,
                false,
                FocusKind::Other { msaa_secret: false }
            )),
            Some(Field::Private)
        );
    }
}
