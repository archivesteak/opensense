//! RAII wrapper around named cross-process mutexes shared with other system tools and vendor services.

#[cfg(target_os = "linux")]
pub(crate) use crate::linux::system::LinuxNamedMutex as NamedMutex;

#[cfg(windows)]
mod windows_impl {
    use std::marker::PhantomData;

    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        CreateMutexW, MUTEX_MODIFY_STATE, OpenMutexW, ReleaseMutex, SYNCHRONIZATION_ACCESS_RIGHTS,
        SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject,
    };
    use windows::core::HSTRING;

    /// A named Windows mutex handle closed on drop.
    pub(crate) struct NamedMutex(HANDLE);

    // SAFETY: a mutex handle may be waited on from any thread; ownership is tracked per thread by `NamedMutexGuard`.
    unsafe impl Send for NamedMutex {}
    unsafe impl Sync for NamedMutex {}

    impl Drop for NamedMutex {
        fn drop(&mut self) {
            // SAFETY: owned, valid handle closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// Holds a [`NamedMutex`] until dropped on the thread that acquired it.
    pub(crate) struct NamedMutexGuard<'a> {
        mutex: &'a NamedMutex,
        /// Windows mutex ownership is thread-affine (`ReleaseMutex` must run on the acquiring thread).
        _not_send: PhantomData<*const ()>,
    }

    impl Drop for NamedMutexGuard<'_> {
        fn drop(&mut self) {
            // SAFETY: held by this thread since `WaitForSingleObject` returned `WAIT_OBJECT_0` or `WAIT_ABANDONED`.
            unsafe {
                let _ = ReleaseMutex(self.mutex.0);
            }
        }
    }

    impl NamedMutex {
        /// Opens an existing named mutex, or creates it if none exists yet.
        pub(crate) fn open(name: &str) -> windows::core::Result<Self> {
            let wide = HSTRING::from(name);
            // SAFETY: plain calls; the returned handle is owned by `NamedMutex`.
            let handle = unsafe {
                OpenMutexW(
                    SYNCHRONIZATION_ACCESS_RIGHTS(SYNCHRONIZATION_SYNCHRONIZE.0 | MUTEX_MODIFY_STATE.0),
                    false,
                    &wide,
                )
                .or_else(|_| CreateMutexW(None, false, &wide))?
            };
            if handle.is_invalid() {
                return Err(windows::core::Error::from_thread());
            }
            Ok(Self(handle))
        }

        /// Waits up to `timeout_ms` milliseconds to acquire the mutex, returning a guard that releases it on drop.
        pub(crate) fn lock(&self, timeout_ms: u32) -> Option<NamedMutexGuard<'_>> {
            // SAFETY: valid handle; released on drop by `NamedMutexGuard`.
            let result = unsafe { WaitForSingleObject(self.0, timeout_ms) };
            // An abandoned mutex means its previous owner died mid-operation; ownership is ours now.
            (result == WAIT_OBJECT_0 || result == WAIT_ABANDONED).then_some(NamedMutexGuard {
                mutex: self,
                _not_send: PhantomData,
            })
        }
    }
}

#[cfg(windows)]
pub(crate) use windows_impl::NamedMutex;
