//! F-05：TIP 與引擎的正式入口必須解析出同一個 pipe 名稱。
//!
//! TIP 端走 `ht_tsf::pipe::server_pipe()`（或注入輸入的 `server_pipe_from`），
//! 引擎端走 `ht_engine::supervisor_pipe_name()`（或注入輸入的
//! `supervisor_pipe_name_from`）。兩邊都只是 `ht-transport` 的薄包裝；這個測試
//! 鎖住「薄包裝沒有再偷加規則」。

use ht_transport::{full_pipe_path, PipeNameInputs, RegistryOverride, ResolvedPipeName};
use ht_tsf::pipe::{resolve_pipe_name_from as tip_resolved, server_pipe_from};

fn tip_path(inputs: &PipeNameInputs) -> String {
    server_pipe_from(inputs)
}

fn engine_resolved(inputs: &PipeNameInputs) -> ResolvedPipeName {
    ht_engine::supervisor_pipe_name_from(inputs)
}

fn engine_path(inputs: &PipeNameInputs) -> String {
    full_pipe_path(&engine_resolved(inputs).name)
}

fn inputs(
    env_override: Option<&str>,
    registry_override: RegistryOverride,
    sid: Option<&str>,
) -> PipeNameInputs {
    PipeNameInputs {
        env_override: env_override.map(str::to_string),
        registry_override,
        sid: sid.map(str::to_string),
        warn_missing_sid: true,
        session_id: Some(1),
        allow_override: true,
    }
}

/// 同一組環境／機碼／SID 輸入，TIP 與引擎兩個正式入口得到同一個名稱。
#[test]
fn tip_and_engine_agree_for_env_registry_and_sid_inputs() {
    let sid = Some("S-1-5-21-1111-2222-3333-1001");
    let cases = [
        (
            "環境覆寫，機碼壞掉也應被跳過",
            inputs(
                Some("  env-pipe  "),
                RegistryOverride::Failed("機碼讀取失敗".into()),
                sid,
            ),
            r"\\.\pipe\env-pipe",
            false,
        ),
        (
            "機碼有值",
            inputs(None, RegistryOverride::Value("registry-pipe".into()), sid),
            r"\\.\pipe\registry-pipe",
            false,
        ),
        (
            "機碼未設定，用 SID",
            inputs(None, RegistryOverride::Unset, sid),
            r"\\.\pipe\hachitype-S-1-5-21-1111-2222-3333-1001-s1",
            false,
        ),
        (
            "機碼讀取失敗，退回 SID",
            inputs(None, RegistryOverride::Failed("機碼讀取失敗".into()), sid),
            r"\\.\pipe\hachitype-S-1-5-21-1111-2222-3333-1001-s1",
            true,
        ),
        (
            "機碼未設定且沒有 SID，退回共用名稱",
            inputs(None, RegistryOverride::Unset, None),
            r"\\.\pipe\hachitype",
            true,
        ),
        (
            "機碼讀取失敗且沒有 SID，兩個原因都要留",
            inputs(None, RegistryOverride::Failed("機碼讀取失敗".into()), None),
            r"\\.\pipe\hachitype",
            true,
        ),
    ];

    for (label, inputs, expected, expect_warning) in cases {
        let tip = tip_path(&inputs);
        let engine = engine_path(&inputs);
        assert_eq!(tip, engine, "{label}：TIP 與引擎名稱不同");
        assert_eq!(tip, expected, "{label}：名稱不如預期");

        let tip_result = tip_resolved(&inputs);
        let engine_result = engine_resolved(&inputs);
        assert_eq!(tip_result, engine_result, "{label}：解析結果不同");
        assert_eq!(
            tip_result.warning.is_some(),
            expect_warning,
            "{label}：warning 有無不如預期"
        );
    }
}

/// 機碼壞掉且沒有 SID 時，兩個原因都要寫進同一條警告。
#[test]
fn failed_registry_and_missing_sid_keep_both_warnings() {
    let resolved = engine_resolved(&inputs(
        None,
        RegistryOverride::Failed("機碼讀取失敗".into()),
        None,
    ));
    assert_eq!(resolved.name, "hachitype");
    let warning = resolved.warning.expect("要帶警告");
    assert!(warning.contains("機碼讀取失敗"), "{warning}");
    assert!(warning.contains("SID"), "{warning}");
}

#[cfg(windows)]
mod windows_registry {
    use std::ffi::OsString;
    use std::sync::Mutex;

    use ht_transport::PIPE_ENV;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegQueryValueExW, RegSetValueExW,
        HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
        REG_VALUE_TYPE,
    };

    use super::*;

    /// 同一個 test binary 內的 env／機碼操作要序列化。
    static LOCK: Mutex<()> = Mutex::new(());

    const KEY: &str = r"Software\hachitype";
    const VALUE: &str = "EnginePipe";

    struct EnvRestore(Option<OsString>);

    impl EnvRestore {
        fn unset() -> Self {
            let previous = std::env::var_os(PIPE_ENV);
            std::env::remove_var(PIPE_ENV);
            Self(previous)
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => std::env::set_var(PIPE_ENV, value),
                None => std::env::remove_var(PIPE_ENV),
            }
        }
    }

    struct RegistryRestore {
        key: windows_sys::Win32::System::Registry::HKEY,
        previous: Option<(REG_VALUE_TYPE, Vec<u8>)>,
    }

    impl RegistryRestore {
        fn set(name: &str) -> Option<Self> {
            let subkey: Vec<u16> = KEY.encode_utf16().chain(std::iter::once(0)).collect();
            let mut key = std::ptr::null_mut();
            let status = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                    0,
                    std::ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_QUERY_VALUE | KEY_SET_VALUE,
                    std::ptr::null(),
                    &mut key,
                    std::ptr::null_mut(),
                )
            };
            if status != ERROR_SUCCESS {
                return None;
            }

            let value_name: Vec<u16> = VALUE.encode_utf16().chain(std::iter::once(0)).collect();
            let previous = read_value(key, value_name.as_ptr());
            let data: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes: Vec<u8> = data.iter().flat_map(|unit| unit.to_le_bytes()).collect();
            let status = unsafe {
                RegSetValueExW(
                    key,
                    value_name.as_ptr(),
                    0,
                    REG_SZ,
                    bytes.as_ptr(),
                    bytes.len() as u32,
                )
            };
            if status != ERROR_SUCCESS {
                unsafe { RegCloseKey(key) };
                return None;
            }
            Some(Self { key, previous })
        }
    }

    impl Drop for RegistryRestore {
        fn drop(&mut self) {
            let value_name: Vec<u16> = VALUE.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                match &self.previous {
                    Some((kind, bytes)) => {
                        let _ = RegSetValueExW(
                            self.key,
                            value_name.as_ptr(),
                            0,
                            *kind,
                            bytes.as_ptr(),
                            bytes.len() as u32,
                        );
                    }
                    None => {
                        let _ = RegDeleteValueW(self.key, value_name.as_ptr());
                    }
                }
                let _ = RegCloseKey(self.key);
            }
        }
    }

    fn read_value(
        key: windows_sys::Win32::System::Registry::HKEY,
        value_name: *const u16,
    ) -> Option<(REG_VALUE_TYPE, Vec<u8>)> {
        let mut kind = REG_SZ;
        let mut size = 0u32;
        let status = unsafe {
            RegQueryValueExW(
                key,
                value_name,
                std::ptr::null(),
                &mut kind,
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if status != ERROR_SUCCESS || size == 0 {
            return None;
        }
        let mut bytes = vec![0u8; size as usize];
        let status = unsafe {
            RegQueryValueExW(
                key,
                value_name,
                std::ptr::null(),
                &mut kind,
                bytes.as_mut_ptr(),
                &mut size,
            )
        };
        (status == ERROR_SUCCESS).then_some((kind, bytes))
    }

    /// 真的寫使用者機碼：只設 `EnginePipe`、不設 `HT_IME_PIPE`，TIP 與引擎
    /// 都必須解析到同一個自訂名稱。測試結束會還原原值。
    #[test]
    fn real_registry_override_matches_tip() {
        let _guard = LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let _env = EnvRestore::unset();
        let name = format!("hachitype-registry-test-{}", std::process::id());
        let Some(_registry) = RegistryRestore::set(&name) else {
            // 沒有 HKCU 寫入權限時跳過，不讓測試因環境失敗。
            return;
        };

        let tip = ht_tsf::pipe::server_pipe();
        let engine = ht_engine::supervisor_pipe_name();
        assert_eq!(engine.name, name);
        assert_eq!(tip, full_pipe_path(&name));
        assert_eq!(full_pipe_path(&engine.name), tip);
    }
}
