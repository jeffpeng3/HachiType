//! 註冊用的固定 CLSID 與 profile GUID。
//!
//! 這些值一旦發佈就不能改：註冊機碼、TSF 的 profile 資料庫與使用者的輸入法
//! 設定都以它們為鍵。與 `crates/ht-tsf/src/guids.rs` 是同一組值，兩邊的測試
//! 各自鎖住數值；改動其中一邊必須同步另一邊。

use windows::core::GUID;

/// 現行文字服務物件的 CLSID；兩個架構共用。已發行值，保留不改。
pub const CLSID_HT_TSF: GUID = GUID::from_u128(0x2f6b41d8_9e07_4c3a_b5f1_8d2c6a9e0473);

/// 現行注音 profile 的 GUID；兩個架構共用。已發行值，保留不改。
pub const GUID_PROFILE_HT_TSF: GUID = GUID::from_u128(0xc4e8d217_5b3f_4a96_8e0c_7f1a2b3d4e56);

/// 文字服務註冊的語言。第一版只有繁體中文（台灣）。
pub const LANGID_ZH_TW: u16 = 0x0404;

/// profile 的顯示名稱。
pub const PROFILE_DESCRIPTION: &str = "HachiType";

/// 引擎 pipe 前綴，與 `crates/ht-tsf/src/guids.rs` 一致。
pub const PIPE_PREFIX: &str = "hachitype";

/// 把 GUID 格式化成註冊機碼用的 `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`。
pub fn registry_key(guid: &GUID) -> String {
    let d4 = guid.data4;
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        guid.data1, guid.data2, guid.data3, d4[0], d4[1], d4[2], d4[3], d4[4], d4[5], d4[6], d4[7]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_key_uses_braces_and_upper_hex() {
        assert_eq!(
            registry_key(&CLSID_HT_TSF),
            "{2F6B41D8-9E07-4C3A-B5F1-8D2C6A9E0473}"
        );
    }

    #[test]
    fn current_identity_is_locked() {
        assert_eq!(
            registry_key(&CLSID_HT_TSF),
            "{2F6B41D8-9E07-4C3A-B5F1-8D2C6A9E0473}"
        );
        assert_eq!(
            registry_key(&GUID_PROFILE_HT_TSF),
            "{C4E8D217-5B3F-4A96-8E0C-7F1A2B3D4E56}"
        );
        assert_eq!(PROFILE_DESCRIPTION, "HachiType");
        assert_eq!(PIPE_PREFIX, "hachitype");
    }
}
