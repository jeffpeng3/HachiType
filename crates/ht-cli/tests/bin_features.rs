//! 出貨 bin 與 dev 工具的界線：`required-features = ["dev"]`。
//!
//! `cargo build --release --workspace` 不帶 feature 時只建出貨的 bin；八個
//! ht-cli 開發工具、`ht-jadic` 與 `ht-englishpack` 要 `--features dev` 才建。
//! 這個分界只寫在 Cargo.toml，漏標或誤標不會讓其他測試紅，卻會讓安裝包少檔
//! 或多出開發工具，所以在這裡用 `cargo metadata` 把它鎖住。
//!
//! `required-features` 是 Cargo 的 target 宣告，不是執行期開關：少了它就
//! 回到自動探索，`--workspace` 會把 dev 工具一起建出來。

use std::process::Command;

/// dev-only 的 bin：package 與 bin target 名稱。
const DEV_BINS: &[(&str, &str)] = &[
    ("ht-cli", "candle-zh-check"),
    ("ht-cli", "ja-cost"),
    ("ht-cli", "ja-eval"),
    ("ht-cli", "jinen-eval"),
    ("ht-cli", "jinen-gate"),
    ("ht-cli", "zh-calibrate"),
    ("ht-cli", "zh-lexmerge"),
    ("ht-cli", "settle-eval"),
    // 資料建置器：同樣只在不帶 dev feature 時不建。
    ("ht-jadic", "ht-jadic"),
    ("ht-englishpack", "ht-englishpack"),
];

/// 出貨的 bin：`installer/build.ps1` 的 `--bin` 清單與 Linux tar.gz 相同。
const SHIPPED_BINS: &[(&str, &str)] = &[
    ("ht-engine", "ht-engine"),
    ("ht-engine-launcher", "ht-engine-launcher"),
    ("ht-cli", "ht-cli"),
    ("ht-settings-ui", "ht-settings-ui"),
    ("ht-tsf-smoke", "ht-tsf-smoke"),
];

fn metadata() -> serde_json::Value {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .arg("metadata")
        .args(["--no-deps", "--format-version", "1"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("執行 cargo metadata 失敗");
    assert!(
        output.status.success(),
        "cargo metadata 失敗：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("cargo metadata 輸出不是 JSON")
}

/// target 的 `required-features`；Cargo 對空清單省略欄位，回傳空 Vec。
fn required_features(meta: &serde_json::Value, package: &str, target: &str) -> Vec<String> {
    let packages = meta["packages"].as_array().expect("metadata 沒有 packages");
    let package = packages
        .iter()
        .find(|entry| entry["name"] == package)
        .unwrap_or_else(|| panic!("metadata 找不到 package {package}"));
    let targets = package["targets"].as_array().expect("package 沒有 targets");
    let target = targets
        .iter()
        .find(|entry| entry["name"] == target && entry["kind"] == serde_json::json!(["bin"]))
        .unwrap_or_else(|| panic!("metadata 找不到 {package} 的 bin target {target}"));
    target["required-features"]
        .as_array()
        .map(|features| {
            features
                .iter()
                .map(|feature| feature.as_str().expect("feature 名稱不是字串").to_string())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn dev_bins_require_the_dev_feature() {
    let meta = metadata();
    for (package, bin) in DEV_BINS {
        assert_eq!(
            required_features(&meta, package, bin),
            vec!["dev".to_string()],
            "{package} 的 {bin} 是 dev 工具，要有 required-features = [\"dev\"]，\
             否則 cargo build --release --workspace 會一起建出來"
        );
    }
}

#[test]
fn shipped_bins_do_not_require_features() {
    let meta = metadata();
    for (package, bin) in SHIPPED_BINS {
        assert!(
            required_features(&meta, package, bin).is_empty(),
            "{package} 的 {bin} 要出貨，不能有 required-features；\
             build.ps1 的 --bin 清單在不帶 feature 時就要建得出來"
        );
    }
}

#[test]
fn dev_feature_only_gates_dev_tools() {
    // feature 只是開關。ht-cli 的 dev 只開啟轉檔工具需要的 ht-modelgen，
    // 其餘 package 是空清單；`cargo build --workspace --features dev` 不必
    // 逐 package 指定。
    let meta = metadata();
    let packages = meta["packages"].as_array().unwrap();
    for (name, expected) in [
        ("ht-cli", vec!["dep:ht-modelgen"]),
        ("ht-jadic", vec![]),
        ("ht-englishpack", vec![]),
    ] {
        let entry = packages
            .iter()
            .find(|entry| entry["name"] == name)
            .unwrap_or_else(|| panic!("metadata 找不到 package {name}"));
        let features = entry["features"]
            .as_object()
            .expect("package 沒有 features");
        let dev = features
            .get("dev")
            .unwrap_or_else(|| panic!("{name} 要有 [features] dev"))
            .as_array()
            .expect("feature 值不是陣列")
            .iter()
            .map(|feature| feature.as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert_eq!(dev, expected, "{name} 的 dev feature 內容不符");
    }
}
