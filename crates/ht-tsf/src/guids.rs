//! Zuin 的 COM 識別碼。改了 CLSID 等於換一個輸入法，安裝程式與註冊都要一起改。
use windows_core::GUID;

/// 組字區的顯示屬性（底線）。
pub const GUID_DISPLAY_ATTR_INPUT: GUID = GUID::from_u128(0xa6ca2572_a961_4492_975f_29a4ebb7c312);

pub const GUID_DISPLAY_ATTR_LOCKED: GUID = GUID::from_u128(0x7a4b5f38_7c42_4315_95b8_6b29f72c5b3b);
pub const GUID_DISPLAY_ATTR_CORRECTED: GUID =
    GUID::from_u128(0x923cdd42_5c7e_4781_8fbe_12232f607742);
/// 加詞標示（#123）。
pub const GUID_DISPLAY_ATTR_MARKED: GUID = GUID::from_u128(0x7f850af6_4e7a_4b41_a24f_baeca02ce683);
/// 中英混打時按空白會組成中文的數字（#162）。
pub const GUID_DISPLAY_ATTR_READING: GUID = GUID::from_u128(0xcbedd798_5d14_4f4d_9917_26b934dfa003);
/// 日文変換中的一般文節（T15）。
pub const GUID_DISPLAY_ATTR_CLAUSE: GUID = GUID::from_u128(0x08933a6a_3bfa_4550_9423_15da82013a11);
/// 日文変換中目前的文節（T15）。
pub const GUID_DISPLAY_ATTR_CLAUSE_ACTIVE: GUID =
    GUID::from_u128(0x4f4e536f_ad3e_420b_9417_59e8bf791aa1);

/// Mixed profile 的宿主語言 ID。Windows 要求 profile 有語言；內容是混合語言，
/// 由引擎處理，不是這個語言 ID 決定的。
pub const LANGID: u16 = 0x0404;
pub const DESCRIPTION: &str = "Mixed";

// ---- 現行身分 ----
//
// 這一組是已發行的值，GUID 保留不改；改 CLSID 等於換一個輸入法。
// 描述是「HachiType」，pipe 與個人資料前綴不帶版本字樣。

/// 現行文字服務的 CLSID（InprocServer32）。已發行值，保留不改。
pub const CLSID_HT_TSF: GUID = GUID::from_u128(0x2f6b41d8_9e07_4c3a_b5f1_8d2c6a9e0473);

/// 現行注音 profile 的 GUID。已發行值，保留不改。
pub const GUID_PROFILE_HT_TSF: GUID = GUID::from_u128(0xc4e8d217_5b3f_4a96_8e0c_7f1a2b3d4e56);

/// 顯示名稱。
pub const PROFILE_DESCRIPTION: &str = "HachiType";

/// 引擎 pipe 前綴，解析後是 `hachitype-<SID 尾段>`。
pub const PIPE_PREFIX: &str = ht_transport::BASE_PIPE_NAME;

/// 個人學習檔名前綴，存成 `personal.json`。
pub const PERSONAL_FILE_PREFIX: &str = "personal";

/// 引擎 pipe 的環境覆寫變數；與引擎共用 `ht-transport` 的常數。
pub const PIPE_ENV: &str = ht_transport::PIPE_ENV;

#[cfg(test)]
mod identity_tests {
    use super::*;

    /// 身分值固定：描述與 pipe 前綴是使用者看得到、其他元件要對上的字串。
    #[test]
    fn current_identity_is_stable() {
        assert_eq!(PROFILE_DESCRIPTION, "HachiType");
        assert_eq!(PIPE_PREFIX, "hachitype");
        assert_eq!(PERSONAL_FILE_PREFIX, "personal");
    }
}
