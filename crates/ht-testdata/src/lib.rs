//! 測試資料定位工具。
//!
//! golden 題庫（注音 43 例與 mixed）已進版控，放在 repo 的 `testdata/golden/`；
//! [`golden_path`] 優先讀這一份。其餘題庫與詞典放在 repo 之外（repo 的兄弟目錄
//! `hachitype-data`，由 git 共同目錄推出，見 [`repo_data_root`]），可以用
//! `HT_TESTDATA` 覆寫。資料不存在時測試預設跳過而不是失敗，因此提供 [`path`]、
//! [`have`] 與 [`require_data!`]。
//!
//! CI 會設 `HT_REQUIRE_DATA=1`；走 [`report_missing`] 的測試缺資料時改成
//! 立刻 panic，避免在沒有資料的環境靜默通過。本機未設定時維持跳過，但
//! 輸出固定前綴 `SKIP：`，可用 `cargo nextest run --success-output immediate`
//! 辨識。

use std::env;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub mod cpu;
pub mod token;

/// repo 上一層的共用目錄（外部資料根目錄與評測快取都放在這裡）。
///
/// 用 `git rev-parse --path-format=absolute --git-common-dir` 從主 repo 推出：
/// worktree 的 `.git` 是檔案，只有主 repo 有 `.git` 目錄，所以同一個 worktree
/// 與主 repo 會得到同一個答案。命令在 crate 目錄（編譯期固定）執行，不依賴
/// 執行時的目前目錄；不在 git 工作區（例如安裝後的執行檔）時回 `None`。
/// 不寫死開發機絕對路徑。
pub fn shared_root() -> Option<&'static Path> {
    static SHARED: OnceLock<Option<PathBuf>> = OnceLock::new();
    SHARED
        .get_or_init(|| {
            let out = std::process::Command::new("git")
                .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
                .current_dir(env!("CARGO_MANIFEST_DIR"))
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let git_dir = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
            let repo = git_dir.parent()?;
            repo.parent().map(Path::to_path_buf)
        })
        .as_deref()
}

/// 外部資料根目錄（repo 的兄弟目錄 `hachitype-data`）。
///
/// 由 [`shared_root`] 推出；找不到 git 工作區時回 `None`。
pub fn repo_data_root() -> Option<&'static Path> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| shared_root().map(|dir| dir.join("hachitype-data")))
        .as_deref()
}

/// repo 內的測試資料根目錄（`<repo>/testdata`）。
///
/// 由 crate 位置推出，不寫死絕對路徑；安裝後的執行檔沒有這個目錄。
pub fn repo_testdata() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("testdata")
}

/// 解析 golden 題庫的相對路徑，優先讀 repo 內的 `testdata/`。
///
/// `rel` 是相對 `testdata/` 的路徑，例如 `golden/zh`。repo 內沒有時退回
/// 外部資料根的 `ht-testdata/<rel>`；兩者都不存在回傳 `None`。
pub fn golden_path(rel: &str) -> Option<PathBuf> {
    let rel = Path::new(rel);
    if rel.is_absolute() {
        return None;
    }
    let repo = repo_testdata().join(rel);
    if repo.exists() {
        return Some(repo);
    }
    let external = root()?.join("ht-testdata").join(rel);
    external.exists().then_some(external)
}

/// `HT_REQUIRE_DATA` 是否要求資料必須存在。
///
/// 空字串、`0`、`false`（不分大小寫）都視同未設定；其他值都算開啟。
pub fn require_data() -> bool {
    match env::var("HT_REQUIRE_DATA") {
        Ok(value) => {
            let value = value.trim();
            !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
        }
        Err(_) => false,
    }
}

/// 回報缺資料：`HT_REQUIRE_DATA` 開啟時 panic，否則印出可辨識的訊息。
///
/// 這個函式只負責回報；呼叫端仍要自己 `return`，才能保留原本的函式回傳型別。
pub fn report_missing(message: &str) {
    if require_data() {
        panic!("HT_REQUIRE_DATA=1，但缺少測試資料：{message}");
    }
    eprintln!("SKIP：{message}（設定 HT_REQUIRE_DATA=1 可讓缺資料直接失敗）");
}

/// 回報刻意允許缺席的開發者 fixture；不受 `HT_REQUIRE_DATA` 影響。
///
/// 只給「檔案本來就不在 shipped 測試資料包」的測試使用。一般缺資料一律走
/// [`report_missing`]。
pub fn report_optional_missing(message: &str) {
    eprintln!("SKIP（optional）：{message}");
}

/// 回傳測試資料根目錄。
///
/// 依序採用 `HT_TESTDATA` 環境變數與 [`repo_data_root`]；兩者都不存在時
/// 回傳 `None`。空字串視同未設定。
pub fn root() -> Option<PathBuf> {
    let candidate = match env::var_os("HT_TESTDATA") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => repo_data_root()?.to_path_buf(),
    };
    candidate.is_dir().then_some(candidate)
}

/// 把相對於資料根目錄的路徑解析成絕對路徑。
///
/// 資料根目錄或目標不存在時回傳 `None`；`rel` 不可以是絕對路徑。
pub fn path(rel: &str) -> Option<PathBuf> {
    let rel = Path::new(rel);
    if rel.is_absolute() {
        return None;
    }
    let p = root()?.join(rel);
    p.exists().then_some(p)
}

/// 回報相對於資料根目錄的檔案或目錄是否存在。
pub fn have(rel: &str) -> bool {
    path(rel).is_some()
}

/// 取得測試資料路徑；資料不存在時回報並從測試 `return`。
///
/// `HT_REQUIRE_DATA=1` 時改走 [`report_missing`] 的 panic，不讓缺資料靜默通過。
///
/// ```ignore
/// #[test]
/// fn lexicon_loads() {
///     let p = ht_testdata::require_data!("build-zh/lexicon.bin");
///     assert!(p.is_file());
/// }
/// ```
#[macro_export]
macro_rules! require_data {
    ($rel:expr) => {
        match $crate::path($rel) {
            Some(p) => p,
            None => {
                $crate::report_missing(&format!(
                    "缺少測試資料：{}（HT_TESTDATA 未設定或路徑不存在）",
                    $rel
                ));
                return;
            }
        }
    };
}

/// 取得 golden 題庫路徑；repo 內沒有時退回外部資料根。
///
/// 路徑語意同 [`golden_path`]。資料不存在時走 [`report_missing`]，
/// `HT_REQUIRE_DATA=1` 會 panic，否則跳過目前測試。
#[macro_export]
macro_rules! require_golden {
    ($rel:expr) => {
        match $crate::golden_path($rel) {
            Some(p) => p,
            None => {
                $crate::report_missing(&format!(
                    "缺少 golden 題庫：{}（repo 的 testdata/ 與 HT_TESTDATA 都沒有）",
                    $rel
                ));
                return;
            }
        }
    };
}

/// 回報缺資料並從目前函式 `return`。
///
/// 給手寫的 `let Some(...) = ... else` 使用；`require_data!` 之外的地方也要
/// 走同一套 `HT_REQUIRE_DATA` 判定。
#[macro_export]
macro_rules! skip_missing {
    ($($arg:tt)*) => {{
        $crate::report_missing(&format!($($arg)*));
        return;
    }};
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::sync::Mutex;

    /// 序列化所有會改動 `HT_TESTDATA` 的測試，避免平行執行時互相覆蓋。
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn with_env<T>(value: Option<&str>, f: impl FnOnce() -> T) -> T {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let old: Option<OsString> = env::var_os("HT_TESTDATA");
        match value {
            Some(v) => env::set_var("HT_TESTDATA", v),
            None => env::remove_var("HT_TESTDATA"),
        }
        let result = f();
        match old {
            Some(v) => env::set_var("HT_TESTDATA", v),
            None => env::remove_var("HT_TESTDATA"),
        }
        result
    }

    #[test]
    fn golden_path_prefers_repo_testdata() {
        let got = golden_path("golden/zh/cases.json").expect("repo 應有 golden 題庫");
        assert_eq!(got, repo_testdata().join("golden/zh/cases.json"));
        assert!(got.is_file());
        assert_eq!(golden_path("/etc/hostname"), None);
    }

    #[test]
    fn root_uses_env_when_it_points_to_a_directory() {
        let tmp = env::temp_dir();
        let got = with_env(Some(tmp.to_str().unwrap()), root);
        assert_eq!(got.as_deref(), Some(tmp.as_path()));
    }

    #[test]
    fn root_returns_none_when_env_points_to_missing_path() {
        let missing = env::temp_dir().join(format!(
            "ht-testdata-does-not-exist-{}-4f1b",
            std::process::id()
        ));
        let got = with_env(Some(missing.to_str().unwrap()), root);
        assert_eq!(got, None);
    }

    #[test]
    fn root_ignores_empty_env_and_falls_back_to_default() {
        let got = with_env(Some(""), root);
        let expected = repo_data_root().map(Path::to_path_buf);
        assert_eq!(
            got,
            expected.filter(|root| root.is_dir()),
            "空字串要退回由 git 推出的外部資料根目錄（存在才算）"
        );
    }

    /// 測試自己用 `git rev-parse` 重算主 repo 的上一層；不呼叫被測函式。
    fn git_shared_root() -> Option<PathBuf> {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .ok()?;
        assert!(out.status.success(), "測試必須在 git 工作區執行");
        let git_dir = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
        git_dir.parent()?.parent().map(Path::to_path_buf)
    }

    #[test]
    fn repo_data_root_is_the_sibling_of_the_main_repo() {
        let expected = git_shared_root().map(|dir| dir.join("hachitype-data"));
        assert_eq!(
            repo_data_root().map(Path::to_path_buf),
            expected,
            "外部資料根目錄要由 git 共同目錄推出（主 repo 的兄弟目錄），不能寫死開發機路徑"
        );
    }

    fn fixture_root(tag: &str) -> PathBuf {
        // 帶 pid：兩個並行的測試 run 不會踩到同一個暫存目錄。
        let root = env::temp_dir().join(format!("ht-testdata-{tag}-{}-9c2e", std::process::id()));
        std::fs::create_dir_all(root.join("nested")).expect("建立測試資料夾");
        std::fs::write(root.join("nested/file.txt"), b"ok").expect("建立測試檔");
        root
    }

    #[test]
    fn path_resolves_relative_to_root_and_rejects_absolute() {
        let root = fixture_root("path");
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let old = env::var_os("HT_TESTDATA");
        env::set_var("HT_TESTDATA", &root);

        assert_eq!(path("nested/file.txt"), Some(root.join("nested/file.txt")));
        assert_eq!(path("nested"), Some(root.join("nested")));
        assert!(have("nested/file.txt"));
        assert!(!have("nested/other.txt"));

        assert_eq!(path("nested/other.txt"), None);
        assert_eq!(path("/etc/hostname"), None);

        match old {
            Some(v) => env::set_var("HT_TESTDATA", v),
            None => env::remove_var("HT_TESTDATA"),
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn require_data_returns_path_when_present() {
        let root = fixture_root("present");
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let old = env::var_os("HT_TESTDATA");
        env::set_var("HT_TESTDATA", &root);

        let p = require_data!("nested/file.txt");
        assert_eq!(p, root.join("nested/file.txt"));
        assert_eq!(std::fs::read(&p).expect("讀取測試檔"), b"ok");

        match old {
            Some(v) => env::set_var("HT_TESTDATA", v),
            None => env::remove_var("HT_TESTDATA"),
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn require_data_skips_without_panicking_when_missing() {
        let missing =
            env::temp_dir().join(format!("ht-testdata-missing-{}-9c2e", std::process::id()));
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let old_testdata = env::var_os("HT_TESTDATA");
        let old_require = env::var_os("HT_REQUIRE_DATA");
        env::set_var("HT_TESTDATA", &missing);
        env::remove_var("HT_REQUIRE_DATA");

        // 這裡真的會提早 return；用 closure 讓 `return` 只離開 closure，
        // 才能斷言它真的跳過，而不是執行到後面的程式。
        let mut reached_after_macro = false;
        (|| {
            let _p = require_data!("anything");
            reached_after_macro = true;
        })();

        match old_testdata {
            Some(v) => env::set_var("HT_TESTDATA", v),
            None => env::remove_var("HT_TESTDATA"),
        }
        match old_require {
            Some(v) => env::set_var("HT_REQUIRE_DATA", v),
            None => env::remove_var("HT_REQUIRE_DATA"),
        }
        assert!(
            !reached_after_macro,
            "缺資料且未設 HT_REQUIRE_DATA 時應跳過，不能 panic"
        );
    }

    #[test]
    fn report_missing_panics_when_required() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let old_require = env::var_os("HT_REQUIRE_DATA");
        env::set_var("HT_REQUIRE_DATA", "1");

        let result = std::panic::catch_unwind(|| report_missing("anything"));

        match old_require {
            Some(v) => env::set_var("HT_REQUIRE_DATA", v),
            None => env::remove_var("HT_REQUIRE_DATA"),
        }
        assert!(
            result.is_err(),
            "HT_REQUIRE_DATA=1 時缺資料要 panic，不能靜默 return"
        );
    }
}
