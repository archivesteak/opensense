//! One OpenSense per session. The running instance (elevated when it is a portable copy) owns a named event; a second
//! launch, elevated or not, signals it to show its window and exits. The event's DACL grants authenticated users only
//! modify/synchronize, so an unelevated launch can signal without a UAC prompt. The names are the C# app's, so the two
//! never run side by side.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, INFINITE, OpenEventW, OpenProcessToken, SYNCHRONIZATION_ACCESS_RIGHTS,
    SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForMultipleObjects,
};
use windows_core::{HSTRING, PWSTR};

const EVENT_MODIFY_STATE: u32 = 0x0002;

fn event_name(purpose: &str) -> HSTRING {
    HSTRING::from(format!(r"Local\OpenSense.{purpose}"))
}

/// Signals an already running instance. Returns false if there is none.
pub fn signal_existing() -> bool {
    signal("Activate")
}

/// Asks the running instance to quit and waits (up to `timeout`) until it has.
pub fn request_exit(timeout: Duration) -> bool {
    if !signal("Exit") {
        return true; // nothing running
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &event_name("Activate")) } {
            Ok(alive) => unsafe {
                let _ = CloseHandle(alive);
            },
            Err(_) => return true,
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

fn signal(purpose: &str) -> bool {
    let Ok(existing) = (unsafe {
        OpenEventW(
            SYNCHRONIZATION_ACCESS_RIGHTS(EVENT_MODIFY_STATE),
            false,
            &event_name(purpose),
        )
    }) else {
        return false;
    };
    unsafe {
        let _ = SetEvent(existing);
        let _ = CloseHandle(existing);
    }
    true
}

/// The running instance's two events, watched by a thread of their own.
pub struct SingleInstance {
    activate: HANDLE,
    exit: HANDLE,
    stop: HANDLE,
    watcher: Option<std::thread::JoinHandle<()>>,
}

// The handles are kernel objects, usable from any thread.
unsafe impl Send for SingleInstance {}

impl SingleInstance {
    /// Becomes the running instance, or returns `None` if another one won the race (and was signalled).
    pub fn claim() -> Option<SingleInstance> {
        let descriptor = SecurityDescriptor::new();
        let attributes = descriptor.as_ref().map(|d| SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: d.0.0,
            bInheritHandle: false.into(),
        });
        let activate = match unsafe {
            CreateEventW(
                attributes.as_ref().map(|a| a as *const _),
                false,
                false,
                &event_name("Activate"),
            )
        } {
            Ok(handle) => handle,
            Err(error) => {
                log::error!("Could not create single-instance Activate event: {error}");
                return None;
            }
        };
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                let _ = SetEvent(activate);
                let _ = CloseHandle(activate);
            }
            return None;
        }
        let exit = match unsafe {
            CreateEventW(
                attributes.as_ref().map(|a| a as *const _),
                false,
                false,
                &event_name("Exit"),
            )
        } {
            Ok(handle) => handle,
            Err(error) => {
                log::error!("Could not create single-instance Exit event: {error}");
                unsafe {
                    let _ = CloseHandle(activate);
                }
                return None;
            }
        };
        let stop = match unsafe { CreateEventW(None, true, false, None) } {
            Ok(handle) => handle,
            Err(error) => {
                log::error!("Could not create single-instance Stop event: {error}");
                unsafe {
                    let _ = CloseHandle(activate);
                    let _ = CloseHandle(exit);
                }
                return None;
            }
        };
        Some(SingleInstance {
            activate,
            exit,
            stop,
            watcher: None,
        })
    }

    /// Calls `activated` when another launch asks this instance to show itself, and `exit_requested` (once) when the
    /// installer asks it to quit. Both run on the watcher thread.
    pub fn watch(&mut self, activated: impl Fn() + Send + 'static, exit_requested: impl FnOnce() + Send + 'static) {
        let handles = [self.activate.0 as isize, self.exit.0 as isize, self.stop.0 as isize];
        self.watcher = Some(std::thread::spawn(move || {
            let handles = handles.map(|h| HANDLE(h as *mut _));
            let mut exit_requested = Some(exit_requested);
            loop {
                let which = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) }.0;
                match which {
                    0 => activated(),
                    1 => {
                        if let Some(exit) = exit_requested.take() {
                            exit();
                        }
                    }
                    _ => return,
                }
            }
        }));
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe {
            let _ = SetEvent(self.stop);
        }
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
        unsafe {
            let _ = CloseHandle(self.activate);
            let _ = CloseHandle(self.exit);
            let _ = CloseHandle(self.stop);
        }
    }
}

/// Authenticated users may signal (modify, synchronize); the current user has full control.
struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

impl SecurityDescriptor {
    fn new() -> Option<Self> {
        let user = current_user_sid()?;
        let sddl = HSTRING::from(format!("D:(A;;0x100002;;;AU)(A;;0x1F0003;;;{user})"));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(&sddl, SDDL_REVISION_1, &mut descriptor, None).ok()?;
        }
        Some(SecurityDescriptor(descriptor))
    }
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

/// The signed-in user's SID ("S-1-5-21-…").
pub fn current_user_sid() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut length = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut length);
        let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
        let ok = GetTokenInformation(token, TokenUser, Some(buffer.as_mut_ptr().cast()), length, &mut length);
        let _ = CloseHandle(token);
        ok.ok()?;
        let user = &*(buffer.as_ptr() as *const TOKEN_USER);
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text).ok()?;
        let sid = text.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        sid
    }
}
