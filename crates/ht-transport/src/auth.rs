//! Pipe 對端身分與授權判定（SEC-1／SEC-2）。
//!
//! 判定本身是純函式，Linux 也編、也測；Windows 才有取 token 的實作
//! （[`current_identity`]／[`pipe_client_identity`]／[`pipe_server_identity`]）。
//!
//! 設計取捨：
//! - 輸入（一般 op）只要求同使用者 SID＋同 session。AppContainer／低完整性
//!   宿主（Windows Terminal、Store app）因此仍能輸入，這是刻意保留的。
//! - 破壞性 op（`shutdown`／`reset_personal`／`drain`／`apply_settings`）
//!   額外要求非 AppContainer 且完整性不低於 Medium，或出示管理權杖
//!   （`admin_token`，由監督者產生、只給引擎子行程與 `--stop` 讀取）。
//! - 身分取不到（`None` 欄位）一律 fail-closed：Windows pipe 連線在
//!   accept／connect 當下就驗，驗不過直接關線，不進協定層。
//! - 非 Windows 的本機傳輸（stdio、unix socket）沒有對端身分概念，
//!   呼叫端傳 `peer = None` 代表「受信任的本機傳輸」，判定直接放行；
//!   這不是 fail-open，而是該傳輸本身由檔案系統權限把關。

/// Medium 完整性等級的 RID（`S-1-16-8192`）。
pub const INTEGRITY_MEDIUM: u32 = 0x2000;
/// Low 完整性等級的 RID（`S-1-16-4096`）。
pub const INTEGRITY_LOW: u32 = 0x1000;

/// 一個行程的身分快照。欄位取不到時為 `None`，判定時視為不符。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerIdentity {
    /// 行程 pid；`0` 視同取不到。
    pub pid: Option<u32>,
    /// 使用者 SID 字串（`S-1-5-21-…`）。
    pub sid: Option<String>,
    /// Windows session id。
    pub session_id: Option<u32>,
    /// 完整性等級 RID（`S-1-16-<rid>` 的尾段）。
    pub integrity_rid: Option<u32>,
    /// 是否為 AppContainer 行程。
    pub app_container: bool,
    /// 執行檔完整路徑（取不到時 `None`）。
    pub image_path: Option<String>,
}

impl PeerIdentity {
    /// 執行檔檔名（不含目錄），小寫比對用。
    pub fn image_name(&self) -> Option<String> {
        let path = self.image_path.as_deref()?;
        let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
        (!name.is_empty()).then(|| name.to_ascii_lowercase())
    }
}

/// op 的授權等級。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpClass {
    /// 一般輸入與查詢：同使用者、同 session 即可（含 AppContainer）。
    Input,
    /// 破壞性操作：額外要求非低完整性／非 AppContainer，或管理權杖。
    Destructive,
}

/// 授權拒絕原因；只給 log，不回給對端細節。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenyReason {
    /// 對端或自身 SID 取不到。
    MissingSid,
    /// SID 不同（不同使用者）。
    SidMismatch,
    /// session 取不到或不同。
    SessionMismatch,
    /// AppContainer 不得做破壞性 op。
    AppContainer,
    /// 完整性低於 Medium（或取不到）。
    LowIntegrity,
}

impl DenyReason {
    /// log 用的人類可讀原因。
    pub fn describe(self) -> &'static str {
        match self {
            DenyReason::MissingSid => "取不到 SID",
            DenyReason::SidMismatch => "SID 不同使用者",
            DenyReason::SessionMismatch => "session 不同或取不到",
            DenyReason::AppContainer => "AppContainer 不得執行破壞性 op",
            DenyReason::LowIntegrity => "完整性低於 Medium 或取不到",
        }
    }
}

/// 判定對端能不能執行這一級 op。
///
/// `peer = None` 代表受信任的本機傳輸（stdio／unix socket／行程內測試），
/// 直接放行。`has_admin_token` 是呼叫端已驗證過的管理權杖結果；權杖只
/// 豁免完整性／AppContainer 要求，SID 與 session 仍須相符，避免權杖
/// 外洩後被其他使用者／session 拿來用。
pub fn authorize(
    peer: Option<&PeerIdentity>,
    own: &PeerIdentity,
    class: OpClass,
    has_admin_token: bool,
) -> Result<(), DenyReason> {
    let Some(peer) = peer else {
        return Ok(());
    };
    let (Some(peer_sid), Some(own_sid)) = (peer.sid.as_deref(), own.sid.as_deref()) else {
        return Err(DenyReason::MissingSid);
    };
    if peer_sid != own_sid {
        return Err(DenyReason::SidMismatch);
    }
    match (peer.session_id, own.session_id) {
        (Some(peer_session), Some(own_session)) if peer_session == own_session => {}
        _ => return Err(DenyReason::SessionMismatch),
    }
    if class == OpClass::Destructive && !has_admin_token {
        if peer.app_container {
            return Err(DenyReason::AppContainer);
        }
        match peer.integrity_rid {
            Some(rid) if rid >= INTEGRITY_MEDIUM => {}
            _ => return Err(DenyReason::LowIntegrity),
        }
    }
    Ok(())
}

/// TIP 端驗證 pipe server 是不是自家引擎（SEC-1）。
///
/// pipe 名稱可被同使用者其他行程搶先建立（squatting）；連上後必須核對
/// server 的 pid、執行檔名、SID 與 session，任一不符就拒絕，不送任何
/// 按鍵。`expected_images` 是允許的執行檔名（小寫）。
pub fn verify_server(
    server: &PeerIdentity,
    own: &PeerIdentity,
    expected_images: &[&str],
) -> Result<(), DenyReason> {
    if server.pid.is_none_or(|pid| pid == 0) {
        return Err(DenyReason::MissingSid);
    }
    let image_ok = server
        .image_name()
        .is_some_and(|name| expected_images.iter().any(|expected| *expected == name));
    if !image_ok {
        return Err(DenyReason::SidMismatch);
    }
    authorize(Some(server), own, OpClass::Input, false)
}

/// 管理權杖比對：長度先比，再逐 byte XOR 累積，避免提早結束的時序差。
/// 任一邊為空或格式不對（非 64 位小寫 hex）一律不符。
pub fn admin_token_matches(presented: Option<&str>, expected: Option<&str>) -> bool {
    let (Some(presented), Some(expected)) = (presented, expected) else {
        return false;
    };
    if !is_admin_token_format(presented) || !is_admin_token_format(expected) {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in presented.bytes().zip(expected.bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// 管理權杖格式：64 位小寫 hex（32 bytes 隨機數）。
pub fn is_admin_token_format(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// 目前行程的 session id；非 Windows 回 `None`。
#[cfg(windows)]
pub fn current_session_id() -> Option<u32> {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let mut session = 0u32;
    // SAFETY: session 是有效的輸出指標。
    let ok = unsafe { ProcessIdToSessionId(std::process::id(), &mut session) };
    (ok != 0).then_some(session)
}

/// 非 Windows 沒有 session 概念。
#[cfg(not(windows))]
pub fn current_session_id() -> Option<u32> {
    None
}

/// 目前行程的身分；非 Windows 只回 pid（其餘欄位 `None`）。
pub fn current_identity() -> PeerIdentity {
    #[cfg(windows)]
    {
        identity_of_pid(std::process::id()).unwrap_or(PeerIdentity {
            pid: Some(std::process::id()),
            ..PeerIdentity::default()
        })
    }
    #[cfg(not(windows))]
    {
        PeerIdentity {
            pid: Some(std::process::id()),
            ..PeerIdentity::default()
        }
    }
}

/// Windows：取 named pipe client 端行程身分。`handle` 是 pipe handle 的
/// 原始值（`isize`），避免把 windows-sys 型別洩漏到呼叫端簽名。
#[cfg(windows)]
pub fn pipe_client_identity(handle: isize) -> Option<PeerIdentity> {
    use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
    let mut pid = 0u32;
    // SAFETY: handle 由呼叫端保證是有效的 pipe handle；pid 是輸出指標。
    let ok = unsafe {
        GetNamedPipeClientProcessId(handle as windows_sys::Win32::Foundation::HANDLE, &mut pid)
    };
    if ok == 0 || pid == 0 {
        return None;
    }
    identity_of_pid(pid)
}

/// Windows：取 named pipe server 端行程身分；`handle` 語意同
/// [`pipe_client_identity`]。
#[cfg(windows)]
pub fn pipe_server_identity(handle: isize) -> Option<PeerIdentity> {
    use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
    let mut pid = 0u32;
    // SAFETY: handle 由呼叫端保證是有效的 pipe handle；pid 是輸出指標。
    let ok = unsafe {
        GetNamedPipeServerProcessId(handle as windows_sys::Win32::Foundation::HANDLE, &mut pid)
    };
    if ok == 0 || pid == 0 {
        return None;
    }
    identity_of_pid(pid)
}

/// Windows：由 pid 取行程身分。任一步失敗就回已取得的部分，判定端
/// fail-closed；連行程都開不了才回 `None`。
#[cfg(windows)]
fn identity_of_pid(pid: u32) -> Option<PeerIdentity> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::TOKEN_QUERY;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // SAFETY: pid 是要查詢的行程；成功時 handle 由 OwnedHandle 負責關閉。
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: raw 是剛開啟且未被接管的 handle。
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };

    let mut identity = PeerIdentity {
        pid: Some(pid),
        session_id: {
            use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
            let mut session = 0u32;
            // SAFETY: session 是有效的輸出指標。
            let ok = unsafe { ProcessIdToSessionId(pid, &mut session) };
            (ok != 0).then_some(session)
        },
        ..PeerIdentity::default()
    };

    // 執行檔路徑。
    let mut buffer = [0u16; 1024];
    let mut size = buffer.len() as u32;
    // SAFETY: buffer 與 size 長度一致；成功時 size 是寫入的字元數。
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
            PROCESS_NAME_WIN32,
            buffer.as_mut_ptr(),
            &mut size,
        )
    };
    if ok != 0 && size > 0 {
        identity.image_path = Some(String::from_utf16_lossy(&buffer[..size as usize]));
    }

    // token：SID、完整性、AppContainer。
    let mut token: windows_sys::Win32::Foundation::HANDLE = std::ptr::null_mut();
    // SAFETY: process handle 有效；token 成功時由這裡負責關閉。
    let ok = unsafe {
        OpenProcessToken(
            process.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
            TOKEN_QUERY,
            &mut token,
        )
    };
    if ok != 0 && !token.is_null() {
        identity.sid = crate::pipe_name::token_sid_string(token);
        identity.integrity_rid = token_integrity_rid(token);
        identity.app_container = token_is_app_container(token);
        // SAFETY: token 由上面的 OpenProcessToken 取得，只關一次。
        unsafe { CloseHandle(token) };
    }
    Some(identity)
}

/// Windows：token 的完整性等級 RID。
#[cfg(windows)]
fn token_integrity_rid(token: windows_sys::Win32::Foundation::HANDLE) -> Option<u32> {
    use std::ffi::c_void;

    use windows_sys::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
        TOKEN_MANDATORY_LABEL,
    };

    let mut needed = 0u32;
    // SAFETY: 第一次呼叫只查詢所需長度。
    unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
    }
    if needed == 0 {
        return None;
    }
    let mut buffer = vec![0usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
    let mut returned = 0u32;
    // SAFETY: buffer 位元組長度不小於 needed。
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            buffer.as_mut_ptr() as *mut c_void,
            needed,
            &mut returned,
        )
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: API 成功時 buffer 內是完整的 TOKEN_MANDATORY_LABEL。
    let label = unsafe { &*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL) };
    let sid = label.Label.Sid;
    if sid.is_null() {
        return None;
    }
    // SAFETY: sid 指向 buffer 內的有效 SID；sub-authority 計數至少 1。
    unsafe {
        let count = *GetSidSubAuthorityCount(sid);
        if count == 0 {
            return None;
        }
        Some(*GetSidSubAuthority(sid, u32::from(count - 1)))
    }
}

/// Windows：token 是否為 AppContainer。
#[cfg(windows)]
fn token_is_app_container(token: windows_sys::Win32::Foundation::HANDLE) -> bool {
    use std::ffi::c_void;

    use windows_sys::Win32::Security::{GetTokenInformation, TokenIsAppContainer};

    let mut value = 0u32;
    let mut returned = 0u32;
    // SAFETY: value 是 4 bytes 的輸出緩衝，與長度參數一致。
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenIsAppContainer,
            &mut value as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
            &mut returned,
        )
    };
    ok != 0 && value != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own() -> PeerIdentity {
        PeerIdentity {
            pid: Some(100),
            sid: Some("S-1-5-21-1-2-3-1001".into()),
            session_id: Some(1),
            integrity_rid: Some(INTEGRITY_MEDIUM),
            app_container: false,
            image_path: Some(r"C:\Program Files\hachitype\ht-engine.exe".into()),
        }
    }

    fn peer() -> PeerIdentity {
        PeerIdentity {
            pid: Some(200),
            image_path: Some(r"C:\Windows\System32\notepad.exe".into()),
            ..own()
        }
    }

    #[test]
    fn trusted_local_transport_is_allowed() {
        assert_eq!(authorize(None, &own(), OpClass::Destructive, false), Ok(()));
    }

    #[test]
    fn same_user_same_session_can_input_even_from_app_container() {
        let mut store_app = peer();
        store_app.app_container = true;
        store_app.integrity_rid = Some(INTEGRITY_LOW);
        assert_eq!(
            authorize(Some(&store_app), &own(), OpClass::Input, false),
            Ok(())
        );
    }

    #[test]
    fn app_container_and_low_integrity_cannot_run_destructive_ops() {
        let mut store_app = peer();
        store_app.app_container = true;
        store_app.integrity_rid = Some(INTEGRITY_LOW);
        assert_eq!(
            authorize(Some(&store_app), &own(), OpClass::Destructive, false),
            Err(DenyReason::AppContainer)
        );
        // 有管理權杖才放行（監督者／--stop 的路徑）。
        assert_eq!(
            authorize(Some(&store_app), &own(), OpClass::Destructive, true),
            Ok(())
        );

        let mut low = peer();
        low.integrity_rid = Some(INTEGRITY_LOW);
        assert_eq!(
            authorize(Some(&low), &own(), OpClass::Destructive, false),
            Err(DenyReason::LowIntegrity)
        );
        assert_eq!(authorize(Some(&low), &own(), OpClass::Input, false), Ok(()));
    }

    #[test]
    fn other_user_or_session_is_rejected_for_every_op() {
        let mut other_user = peer();
        other_user.sid = Some("S-1-5-21-1-2-3-1002".into());
        assert_eq!(
            authorize(Some(&other_user), &own(), OpClass::Input, true),
            Err(DenyReason::SidMismatch)
        );

        let mut other_session = peer();
        other_session.session_id = Some(2);
        assert_eq!(
            authorize(Some(&other_session), &own(), OpClass::Input, true),
            Err(DenyReason::SessionMismatch)
        );
        assert_eq!(
            authorize(Some(&other_session), &own(), OpClass::Destructive, true),
            Err(DenyReason::SessionMismatch),
            "權杖不能跨 session 使用"
        );
    }

    #[test]
    fn missing_identity_fields_fail_closed() {
        let mut unknown = peer();
        unknown.sid = None;
        assert_eq!(
            authorize(Some(&unknown), &own(), OpClass::Input, false),
            Err(DenyReason::MissingSid)
        );
        let mut unknown = peer();
        unknown.session_id = None;
        assert_eq!(
            authorize(Some(&unknown), &own(), OpClass::Input, false),
            Err(DenyReason::SessionMismatch)
        );
        let mut unknown = peer();
        unknown.integrity_rid = None;
        assert_eq!(
            authorize(Some(&unknown), &own(), OpClass::Destructive, false),
            Err(DenyReason::LowIntegrity)
        );
    }

    #[test]
    fn verify_server_requires_engine_image_sid_and_session() {
        let mut server = peer();
        server.image_path = Some(r"C:\Program Files\hachitype\HT-ENGINE.EXE".into());
        assert_eq!(verify_server(&server, &own(), &["ht-engine.exe"]), Ok(()));

        // pipe squatting：同使用者其他程式搶了 pipe 名稱。
        let squatter = peer();
        assert!(verify_server(&squatter, &own(), &["ht-engine.exe"]).is_err());

        let mut no_pid = server.clone();
        no_pid.pid = Some(0);
        assert!(verify_server(&no_pid, &own(), &["ht-engine.exe"]).is_err());

        let mut other_session = server;
        other_session.session_id = Some(2);
        assert_eq!(
            verify_server(&other_session, &own(), &["ht-engine.exe"]),
            Err(DenyReason::SessionMismatch)
        );
    }

    #[test]
    fn admin_token_comparison_is_strict() {
        let token = "ab".repeat(32);
        assert!(admin_token_matches(Some(&token), Some(&token)));
        assert!(!admin_token_matches(Some(&"ac".repeat(32)), Some(&token)));
        assert!(!admin_token_matches(None, Some(&token)));
        assert!(!admin_token_matches(Some(&token), None));
        assert!(!admin_token_matches(Some(""), Some("")));
        assert!(!admin_token_matches(
            Some(&"AB".repeat(32)),
            Some(&"AB".repeat(32))
        ));
    }
}
