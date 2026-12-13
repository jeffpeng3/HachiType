//! 輸入指示器的純狀態：圖示文字、提示與右鍵選單。
//!
//! 這裡只做「目前狀態 → 顯示內容」的映射，不持有任何狀態，也不碰 COM；
//! Windows 的 `langbar` 與 Linux 測試共用同一份。選單勾選一律由呼叫端傳入
//! service 查到的 `Option<bool>`，避免指示器自己再存一份。

/// 選單項目 id。0c 的 id 依更新狀態位移；這裡固定三項。
pub const ID_SIMPLIFIED: u32 = 1;
pub const ID_RECHECK: u32 = 2;
pub const ID_SETTINGS: u32 = 3;
/// 分隔線沒有 id。
pub const ID_SEPARATOR: u32 = 0;

/// 一項選單。`args` 是送給 ht-settings-ui 的參數（目前只有「設定…」用得到）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItem {
    pub id: u32,
    pub label: &'static str,
    pub checked: bool,
    pub separator: bool,
}

/// 依 service 查到的「輸出簡體字」狀態組出選單。
///
/// `None` 代表引擎沒有回報這個能力；勾選狀態一律看目前值，不自行推算。
pub fn items(simplified: Option<bool>) -> Vec<MenuItem> {
    vec![
        MenuItem {
            id: ID_SIMPLIFIED,
            label: "輸出簡體字",
            checked: simplified.unwrap_or(false),
            separator: false,
        },
        MenuItem {
            id: ID_RECHECK,
            label: "重新檢查狀態",
            checked: false,
            separator: false,
        },
        MenuItem {
            id: ID_SEPARATOR,
            label: "",
            checked: false,
            separator: true,
        },
        MenuItem {
            id: ID_SETTINGS,
            label: "設定…",
            checked: false,
            separator: false,
        },
    ]
}

/// 輸入指示器的字：`英`／`简`／`中`。日文片段不改變外殼模式。
pub fn indicator_text(english: bool, simplified: bool) -> &'static str {
    match (english, simplified) {
        (true, _) => "英",
        (false, true) => "简",
        (false, false) => "中",
    }
}

/// 滑鼠停在輸入指示器上的說明。
pub fn tooltip_text(english: bool, simplified: bool) -> String {
    let mode = match (english, simplified) {
        (true, _) => "英文",
        (false, true) => "中・簡體輸出",
        (false, false) => "中文",
    };
    format!("HachiType Mixed（{mode}）")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_checked_follows_the_service_value() {
        let on = items(Some(true));
        let simplified = on.iter().find(|item| item.id == ID_SIMPLIFIED).unwrap();
        assert!(simplified.checked, "引擎說開啟時選單要打勾");

        let off = items(Some(false));
        let simplified = off.iter().find(|item| item.id == ID_SIMPLIFIED).unwrap();
        assert!(!simplified.checked, "引擎說關閉時選單不打勾");

        let unknown = items(None);
        let simplified = unknown
            .iter()
            .find(|item| item.id == ID_SIMPLIFIED)
            .unwrap();
        assert!(!simplified.checked, "不知道能力時不假裝打勾");
    }

    #[test]
    fn indicator_and_tooltip_use_the_same_value() {
        assert_eq!(indicator_text(false, true), "简");
        assert_eq!(indicator_text(false, false), "中");
        assert_eq!(indicator_text(true, true), "英");
        assert!(tooltip_text(false, true).contains("簡體輸出"));
        assert!(tooltip_text(false, false).contains("中文"));
    }
}
