//! The machine settings' folder, which only the service (or an elevated portable copy) may write.

use std::io;

use opensense_contract::settings::paths;

/// Creates `%ProgramData%\OpenSense` (or locks an existing one down) so that only SYSTEM and administrators can change
/// the machine settings, which the engine acts on as SYSTEM. Needs administrator rights.
#[cfg(windows)]
pub fn secure_machine_directory() -> io::Result<()> {
    windows_impl::secure_machine_directory()
}

/// Creates `/etc/opensense` (or the configured machine settings directory) with mode `0o755`.
#[cfg(unix)]
pub fn secure_machine_directory() -> io::Result<()> {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let directory = paths::machine_directory();
    fs::create_dir_all(&directory)?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o755))
}

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
    };
    use windows::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
    };
    use windows::Win32::Storage::FileSystem::CreateDirectoryW;
    use windows::core::{BOOL, HSTRING, PCWSTR};

    /// Owned by Administrators; SYSTEM and Administrators full control, Users read and execute; nothing inherited from
    /// ProgramData, everything inside inheriting this.
    const MACHINE_DIRECTORY_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)";

    pub(super) fn secure_machine_directory() -> io::Result<()> {
        let directory = paths::machine_directory();
        let path = HSTRING::from(directory.as_os_str());
        let sddl = HSTRING::from(MACHINE_DIRECTORY_SDDL);
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the strings live across the calls; the descriptor is freed below.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(&sddl, SDDL_REVISION_1, &mut descriptor, None)
                .map_err(io::Error::other)?;
        }
        let result = if directory.is_dir() {
            apply(&path, descriptor)
        } else {
            create(&directory, &path, descriptor)
        };
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe {
            LocalFree(Some(HLOCAL(descriptor.0)));
        }
        result
    }

    fn create(directory: &std::path::Path, path: &HSTRING, descriptor: PSECURITY_DESCRIPTOR) -> io::Result<()> {
        if let Some(parent) = directory.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: BOOL(0),
        };
        // SAFETY: the path and the descriptor outlive the call.
        match unsafe { CreateDirectoryW(path, Some(&attributes)) } {
            Ok(()) => Ok(()),
            // Created meanwhile (another process starting): lock it down as an existing one.
            Err(_) if directory.is_dir() => apply(path, descriptor),
            Err(error) => Err(io::Error::other(error)),
        }
    }

    fn apply(path: &HSTRING, descriptor: PSECURITY_DESCRIPTOR) -> io::Result<()> {
        let mut owner = PSID::default();
        let mut defaulted = BOOL(0);
        let mut present = BOOL(0);
        let mut dacl = std::ptr::null_mut();
        // SAFETY: the descriptor is valid; the owner and DACL point into it and are used while it lives.
        unsafe {
            GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted).map_err(io::Error::other)?;
            GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted).map_err(io::Error::other)?;
            let status = SetNamedSecurityInfoW(
                PCWSTR(path.as_ptr()),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                Some(owner),
                None,
                Some(dacl),
                None,
            );
            if status.is_err() {
                return Err(io::Error::from_raw_os_error(status.0 as i32));
            }
        }
        Ok(())
    }
}
