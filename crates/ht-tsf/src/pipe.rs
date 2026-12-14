//! 引擎 pipe 名稱：TSF 與引擎共用 `ht-transport` 的同一份解析規則。
//!
//! 順序固定為 `HT_IME_PIPE` > `HKCU\Software\hachitype\EnginePipe` >
//! `hachitype-<完整 SID>-s<session>` > `hachitype`。這裡不再自己讀環境變數或推 SID；只把
//! [`resolve_pipe_name`] 的結果加上 Win32 前綴，並把警告寫進 log。使用者只設
//! 機碼值時，兩端因此還是會算出同一個名稱。

use ht_transport::{PipeNameInputs, ResolvedPipeName};

use crate::log::zlog;

/// 解析目前使用者的 pipe 名稱，並把 `ht-transport` 的警告寫進 log。
///
/// 找不到 SID、或註冊機碼讀取失敗時，`ht-transport` 會在 `warning` 說明原因與
/// 退回的名稱；這裡只負責輸出，兩端因此記錄同一件事。
pub fn resolve_pipe_name() -> ResolvedPipeName {
    resolve_pipe_name_from(&PipeNameInputs::from_os())
}

/// 用注入的輸入解析 pipe 名稱；測試用它餵假的機碼結果。
pub fn resolve_pipe_name_from(inputs: &PipeNameInputs) -> ResolvedPipeName {
    let resolved = ht_transport::resolve_pipe_name_from(inputs);
    if let Some(warning) = &resolved.warning {
        zlog!("pipe: {warning}");
    }
    resolved
}

/// 把不含前綴的名稱轉成完整 Win32 路徑。
pub fn full_pipe_path(name: &str) -> String {
    ht_transport::full_pipe_path(name)
}

/// 引擎 pipe 的完整 Win32 路徑：`\\.\pipe\<name>`。
pub fn server_pipe() -> String {
    server_pipe_from(&PipeNameInputs::from_os())
}

/// 用注入的輸入組出 engine pipe 的完整路徑；production [`server_pipe`]
/// 只是把 [`PipeNameInputs::from_os`] 的結果交給它。
pub fn server_pipe_from(inputs: &PipeNameInputs) -> String {
    let resolved = resolve_pipe_name_from(inputs);
    let full = full_pipe_path(&resolved.name);
    zlog!("server_pipe: name={} full={full}", resolved.name);
    full
}

#[cfg(test)]
mod tests {
    use super::*;
    use ht_transport::{RegistryOverride, BASE_PIPE_NAME};
    use std::sync::Mutex;

    /// 只有需要動 `HT_IME_PIPE` 的測試拿這把鎖；`cargo test` 同一個 binary
    /// 內的測試會平行跑，環境變數是行程全域。
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// TIP 端收到注入輸入時，名稱與警告都照共用規則。
    #[test]
    fn server_pipe_from_uses_injected_inputs() {
        let sid = Some("S-1-5-21-1111-2222-3333-1001".to_string());
        let registry = server_pipe_from(&PipeNameInputs {
            env_override: None,
            registry_override: RegistryOverride::Value("registry-pipe".into()),
            sid: sid.clone(),
            warn_missing_sid: true,
            session_id: Some(1),
            allow_override: true,
        });
        assert_eq!(registry, r"\\.\pipe\registry-pipe");

        let failed = resolve_pipe_name_from(&PipeNameInputs {
            env_override: None,
            registry_override: RegistryOverride::Failed("機碼讀取失敗".into()),
            sid,
            warn_missing_sid: true,
            session_id: Some(1),
            allow_override: true,
        });
        assert_eq!(failed.name, "hachitype-S-1-5-21-1111-2222-3333-1001-s1");
        assert!(failed.warning.is_some());

        let fallback = resolve_pipe_name_from(&PipeNameInputs {
            env_override: None,
            registry_override: RegistryOverride::Unset,
            sid: None,
            warn_missing_sid: true,
            session_id: Some(1),
            allow_override: true,
        });
        assert_eq!(fallback.name, BASE_PIPE_NAME);
        assert!(fallback.warning.is_some());
    }

    /// 環境變數優先於機碼，且不因機碼壞掉多記一條警告。
    #[test]
    fn environment_override_skips_registry_failure() {
        let resolved = resolve_pipe_name_from(&PipeNameInputs {
            env_override: Some("  env-pipe  ".into()),
            registry_override: RegistryOverride::Failed("機碼讀取失敗".into()),
            sid: Some("S-1-5-21-1-2-3-1001".into()),
            warn_missing_sid: true,
            session_id: Some(1),
            allow_override: true,
        });
        assert_eq!(resolved.name, "env-pipe");
        assert!(resolved.warning.is_none());
    }

    /// production 入口必須包著共用解析，而不是另寫一份規則。
    #[test]
    fn production_server_pipe_uses_os_inputs() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let previous = std::env::var_os(ht_transport::PIPE_ENV);
        std::env::set_var(ht_transport::PIPE_ENV, "shared-test-pipe");

        let tip = server_pipe();
        let expected = full_pipe_path(&ht_transport::resolve_pipe_name().name);

        match previous {
            Some(value) => std::env::set_var(ht_transport::PIPE_ENV, value),
            None => std::env::remove_var(ht_transport::PIPE_ENV),
        }

        assert_eq!(tip, r"\\.\pipe\shared-test-pipe");
        assert_eq!(tip, expected);
    }
}
