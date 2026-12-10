//! Small Windows helpers the app's services share.

use std::path::PathBuf;

use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

/// SHA-256 of `data` (Windows' CNG).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hash = [0u8; 32];
    unsafe {
        BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut hash)
            .ok()
            .expect("SHA-256 is always available");
    }
    hash
}

/// SHA-256 over data that comes in parts (a download).
pub struct Sha256(windows::Win32::Security::Cryptography::BCRYPT_HASH_HANDLE);

impl Sha256 {
    pub fn new() -> Self {
        use windows::Win32::Security::Cryptography::{BCRYPT_HASH_HANDLE, BCryptCreateHash};
        let mut handle = BCRYPT_HASH_HANDLE::default();
        unsafe {
            BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut handle, None, None, 0)
                .ok()
                .expect("SHA-256 is always available");
        }
        Self(handle)
    }

    pub fn update(&mut self, data: &[u8]) {
        unsafe {
            windows::Win32::Security::Cryptography::BCryptHashData(self.0, data, 0)
                .ok()
                .expect("a hash takes data");
        }
    }

    /// The digest in lower-case hex.
    pub fn finish_hex(self) -> String {
        let mut hash = [0u8; 32];
        unsafe {
            windows::Win32::Security::Cryptography::BCryptFinishHash(self.0, &mut hash, 0)
                .ok()
                .expect("a hash finishes");
        }
        hash.iter().map(|b| format!("{b:02x}")).collect()
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        unsafe {
            _ = windows::Win32::Security::Cryptography::BCryptDestroyHash(self.0);
        }
    }
}

fn known_folder(id: &windows_core::GUID) -> PathBuf {
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).expect("the user's profile folders exist");
        let result = PathBuf::from(path.to_string().unwrap_or_default());
        windows::Win32::System::Com::CoTaskMemFree(Some(path.0.cast()));
        result
    }
}

/// `%LOCALAPPDATA%`.
pub fn local_app_data() -> PathBuf {
    known_folder(&FOLDERID_LocalAppData)
}

/// This process runs with administrator rights (elevated).
pub fn is_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut length = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut length,
        );
        let _ = CloseHandle(token);
        ok.is_ok() && elevation.TokenIsElevated != 0
    }
}

/// A Windows error code for `error` (its HRESULT where it isn't one).
pub fn error_code(error: &windows_core::Error) -> u32 {
    windows::Win32::Foundation::WIN32_ERROR::from_error(error).map_or(error.code().0 as u32, |code| code.0)
}

/// The service's status, as anyone may query it; `None` when it isn't registered.
fn service_status(name: &str) -> Option<windows::Win32::System::Services::SERVICE_STATUS> {
    use windows::Win32::System::Services::{
        OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_STATUS,
    };
    unsafe {
        let manager = windows_core::Owned::new(OpenSCManagerW(None, None, SC_MANAGER_CONNECT).ok()?);
        let service = windows_core::Owned::new(
            OpenServiceW(*manager, &windows_core::HSTRING::from(name), SERVICE_QUERY_STATUS).ok()?,
        );
        let mut status = SERVICE_STATUS::default();
        QueryServiceStatus(*service, &mut status).ok().map(|()| status)
    }
}

/// The service is running or on its way.
pub fn service_running_or_starting(name: &str) -> bool {
    use windows::Win32::System::Services::{SERVICE_RUNNING, SERVICE_START_PENDING};
    matches!(service_status(name), Some(status)
        if status.dwCurrentState == SERVICE_RUNNING || status.dwCurrentState == SERVICE_START_PENDING)
}

/// Starts the service (needs administrator rights) and waits up to `timeout` until it runs. The error is a Windows error
/// code: why it could not be started, why it stopped again, or `ERROR_SERVICE_REQUEST_TIMEOUT` when it took too long.
pub fn start_service(name: &str, timeout: std::time::Duration) -> Result<(), u32> {
    use windows::Win32::Foundation::{
        ERROR_PROCESS_ABORTED, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST,
        ERROR_SERVICE_REQUEST_TIMEOUT, ERROR_SERVICE_SPECIFIC_ERROR,
    };
    use windows::Win32::System::Services::{
        OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT, SERVICE_RUNNING, SERVICE_START, SERVICE_STOPPED,
        StartServiceW,
    };
    let Some(status) = service_status(name) else {
        return Err(ERROR_SERVICE_DOES_NOT_EXIST.0);
    };
    if status.dwCurrentState == SERVICE_RUNNING {
        return Ok(());
    }
    if status.dwCurrentState == SERVICE_STOPPED {
        unsafe {
            let manager =
                windows_core::Owned::new(OpenSCManagerW(None, None, SC_MANAGER_CONNECT).map_err(|e| error_code(&e))?);
            let service = windows_core::Owned::new(
                OpenServiceW(*manager, &windows_core::HSTRING::from(name), SERVICE_START)
                    .map_err(|e| error_code(&e))?,
            );
            match StartServiceW(*service, None) {
                Ok(()) => {}
                Err(error) if error_code(&error) == ERROR_SERVICE_ALREADY_RUNNING.0 => {}
                Err(error) => return Err(error_code(&error)),
            }
        }
    }
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(250));
        match service_status(name) {
            Some(status) if status.dwCurrentState == SERVICE_RUNNING => return Ok(()),
            Some(status) if status.dwCurrentState == SERVICE_STOPPED => {
                return Err(match status.dwWin32ExitCode {
                    0 => ERROR_PROCESS_ABORTED.0,
                    code if code == ERROR_SERVICE_SPECIFIC_ERROR.0 => status.dwServiceSpecificExitCode,
                    code => code,
                });
            }
            Some(_) => {}
            None => return Err(ERROR_SERVICE_DOES_NOT_EXIST.0),
        }
    }
    Err(ERROR_SERVICE_REQUEST_TIMEOUT.0)
}

/// Opens `program` as the signed-in user, without this process's administrator rights: Explorer, the user's shell,
/// starts it.
pub fn open_as_user(program: &std::path::Path) -> bool {
    let windows = std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    std::process::Command::new(windows.join("explorer.exe"))
        .arg(program)
        .spawn()
        .is_ok()
}

/// How running this executable elevated went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Elevated {
    Started,
    /// The user declined the UAC prompt.
    Declined,
    Failed,
}

/// Runs this executable elevated with `arguments`; with `wait`, until it exits, and `Started` only if it returned 0.
pub fn run_elevated(arguments: &str, wait: bool) -> Elevated {
    let Ok(exe) = std::env::current_exe() else {
        return Elevated::Failed;
    };
    shell_execute(&exe, arguments, true, wait)
}

/// Runs `program` elevated (a downloaded setup), without waiting.
pub fn run_elevated_program(program: &std::path::Path, arguments: &str) -> Elevated {
    shell_execute(program, arguments, true, false)
}

/// Opens `program` through the shell, as a double-click would, in `directory`.
pub fn open_with_shell(program: &std::path::Path, directory: Option<&std::path::Path>) -> bool {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let file = windows_core::HSTRING::from(program.as_os_str());
    let directory = directory.map(|d| windows_core::HSTRING::from(d.as_os_str()));
    let result = unsafe {
        ShellExecuteW(
            None,
            windows_core::w!("open"),
            &file,
            None,
            directory
                .as_ref()
                .map_or(windows_core::PCWSTR::null(), |d| windows_core::PCWSTR(d.as_ptr())),
            SW_SHOWNORMAL,
        )
    };
    result.0 as usize > 32
}

/// Opens a web page in the user's browser.
pub fn open_url(url: &str) -> bool {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let result = unsafe {
        ShellExecuteW(
            None,
            windows_core::w!("open"),
            &windows_core::HSTRING::from(url),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    result.0 as usize > 32
}

fn shell_execute(program: &std::path::Path, arguments: &str, elevated: bool, wait: bool) -> Elevated {
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let file = windows_core::HSTRING::from(program.as_os_str());
    let parameters = windows_core::HSTRING::from(arguments);
    let verb = if elevated {
        windows_core::w!("runas")
    } else {
        windows_core::w!("open")
    };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: verb,
        lpFile: windows_core::PCWSTR(file.as_ptr()),
        lpParameters: windows_core::PCWSTR(parameters.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        if let Err(error) = ShellExecuteExW(&mut info) {
            return if error.code() == ERROR_CANCELLED.to_hresult() {
                Elevated::Declined
            } else {
                Elevated::Failed
            };
        }
        let process = info.hProcess;
        if process.is_invalid() {
            return Elevated::Started;
        }
        let mut result = Elevated::Started;
        if wait {
            let mut code = 1u32;
            if WaitForSingleObject(process, INFINITE) != WAIT_OBJECT_0
                || GetExitCodeProcess(process, &mut code).is_err()
                || code != 0
            {
                result = Elevated::Failed;
            }
        }
        let _ = CloseHandle(process);
        result
    }
}

/// Waits (up to `timeout`) for process `pid` to exit; at once if it is gone. False if it is still running.
pub fn wait_for_process(pid: u32, timeout: std::time::Duration) -> bool {
    use windows::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return true;
        };
        let waited = WaitForSingleObject(process, timeout.as_millis().min(u32::MAX as u128) as u32);
        let _ = CloseHandle(process);
        waited != WAIT_TIMEOUT
    }
}

/// The WinRT time (100 ns ticks since 1601, UTC) `after` from now.
pub fn date_time_after(after: std::time::Duration) -> windows_time::DateTime {
    /// From 1601-01-01 to 1970-01-01, in 100 ns ticks.
    const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
    let since_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .saturating_add(after);
    windows_time::DateTime {
        universal_time: UNIX_EPOCH_TICKS + (since_epoch.as_nanos() / 100) as i64,
    }
}

/// A warning message box with no owner (the portable update's failure, before any window exists).
pub fn message_box(text: &str, caption: &str, right_to_left: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_RIGHT, MB_RTLREADING, MessageBoxW};
    let mut style = MB_ICONWARNING;
    if right_to_left {
        style |= MB_RTLREADING | MB_RIGHT;
    }
    unsafe {
        MessageBoxW(
            None,
            &windows_core::HSTRING::from(text),
            &windows_core::HSTRING::from(caption),
            style,
        );
    }
}

/// Windows' "Animation effects" setting.
pub fn animations_enabled() -> bool {
    windows::UI::ViewManagement::UISettings::new()
        .and_then(|s| s.AnimationsEnabled())
        .unwrap_or(true)
}

/// Calls `changed` (on a worker thread) whenever Windows' accent colour changes, for as long as the result is kept.
pub fn watch_accent(changed: impl Fn() + Send + Sync + 'static) -> Option<windows::UI::ViewManagement::UISettings> {
    use windows::Foundation::TypedEventHandler;
    use windows::UI::ViewManagement::UISettings;
    let settings = UISettings::new().ok()?;
    let handler = TypedEventHandler::<UISettings, windows_core::IInspectable>::new(move |_, _| {
        changed();
        Ok(())
    });
    settings.ColorValuesChanged(&handler).ok()?;
    Some(settings)
}

/// The display scale of `hwnd`'s monitor (1.0 at 100 %); 1.0 without a window.
pub fn window_scale(hwnd: Option<isize>) -> f64 {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    let dpi = hwnd.map_or(0, |hwnd| unsafe { GetDpiForWindow(HWND(hwnd as *mut _)) });
    if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 }
}

/// Puts `text` on the clipboard, owned by `owner` (the main window).
pub fn copy_text(owner: Option<isize>, text: &str) -> windows_core::Result<()> {
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;

    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        OpenClipboard(owner.map(|hwnd| HWND(hwnd as *mut _)))?;
        let result = (|| {
            EmptyClipboard()?;
            let memory = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2)?;
            let target = GlobalLock(memory) as *mut u16;
            if target.is_null() {
                _ = GlobalFree(Some(memory));
                return Err(windows_core::Error::from_thread());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), target, wide.len());
            _ = GlobalUnlock(memory);
            // The clipboard owns the memory once this succeeds.
            if let Err(error) = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(memory.0))) {
                _ = GlobalFree(Some(memory));
                return Err(error);
            }
            Ok(())
        })();
        _ = CloseClipboard();
        result
    }
}

/// Starts this executable again with `arguments`, with this process's rights (not through the shell).
pub fn start_self(arguments: &[&str]) -> bool {
    std::env::current_exe().is_ok_and(|exe| std::process::Command::new(exe).args(arguments).spawn().is_ok())
}
