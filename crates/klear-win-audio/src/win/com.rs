//! RAII wrappers for Windows COM initialization, MMCSS thread priority, Win32 handles,
//! and `PROPVARIANT` / `CoTaskMem` lifetime safety.

use std::ffi::c_void;

use windows::Win32::Foundation::{CloseHandle, HANDLE, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows_core::{PWSTR, w};

use crate::error::{Result, WinAudioError};

/// RAII guard that initializes COM (MTA) on the current thread and uninitializes it on drop
/// only if this guard actually incremented the thread's COM initialization count.
#[derive(Debug)]
pub struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    /// Initializes COM in multi-threaded apartment mode (`COINIT_MULTITHREADED`).
    ///
    /// If the current thread is already initialized in STA (`RPC_E_CHANGED_MODE`), succeeds
    /// without calling `CoUninitialize` on drop so callers on UI/test threads remain intact.
    pub fn init_mta() -> Result<Self> {
        // SAFETY: `CoInitializeEx` is safe to call with `None` reserved pointer and valid `COINIT`.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(WinAudioError::ComInit {
                message: windows_core::Error::from_hresult(hr).to_string(),
            })
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Balanced 1:1 with a successful `CoInitializeEx` call on this exact thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// RAII guard registering the current real-time audio thread with Windows MMCSS (`"Pro Audio"`).
#[derive(Debug)]
pub struct MmcssGuard {
    handle: Option<HANDLE>,
}

impl MmcssGuard {
    /// Elevates the current thread to Windows Multimedia Class Scheduler `"Pro Audio"` priority.
    ///
    /// If MMCSS registration is unavailable (e.g. restricted container), falls back silently to
    /// normal thread priority without failing the audio stream.
    #[must_use]
    pub fn enter_pro_audio() -> Self {
        let mut task_index: u32 = 0;
        // SAFETY: Static UTF-16 task name and valid mutable `task_index` pointer.
        let handle = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &raw mut task_index) }
            .ok()
            .filter(|h| !h.is_invalid());
        Self { handle }
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            // SAFETY: `handle` was returned by `AvSetMmThreadCharacteristicsW` on this thread.
            let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
        }
    }
}

/// RAII guard enabling hardware SSE Flush-To-Zero (FTZ) and Denormals-Are-Zero (DAZ)
/// on `x86_64` real-time audio threads so third-party DSP/AI kernels never incur x86 subnormal penalties.
#[derive(Debug)]
pub struct DenormalGuard {
    #[cfg(target_arch = "x86_64")]
    prev_mxcsr: u32,
}

impl DenormalGuard {
    /// Enables FTZ (`bit 15`) and DAZ (`bit 6`) in the current thread's MXCSR register.
    #[must_use]
    pub fn enable() -> Self {
        #[cfg(target_arch = "x86_64")]
        {
            const MXCSR_FTZ_DAZ: u32 = (1 << 15) | (1 << 6);
            let mut prev_mxcsr = 0_u32;
            // SAFETY: `stmxcsr`/`ldmxcsr` read and write the thread-local SSE2 MXCSR register
            // (SSE2 is mandatory on `x86_64-pc-windows-msvc`), and original bits are restored on drop.
            unsafe {
                std::arch::asm!(
                    "stmxcsr [{}]",
                    in(reg) &raw mut prev_mxcsr,
                    options(nostack, preserves_flags),
                );
                let next_mxcsr = prev_mxcsr | MXCSR_FTZ_DAZ;
                std::arch::asm!(
                    "ldmxcsr [{}]",
                    in(reg) &raw const next_mxcsr,
                    options(nostack, preserves_flags),
                );
            }
            Self { prev_mxcsr }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            Self {}
        }
    }
}

impl Drop for DenormalGuard {
    fn drop(&mut self) {
        #[cfg(target_arch = "x86_64")]
        {
            let prev = self.prev_mxcsr;
            // SAFETY: Restores the exact MXCSR value captured when `DenormalGuard::enable` ran.
            unsafe {
                std::arch::asm!(
                    "ldmxcsr [{}]",
                    in(reg) &raw const prev,
                    options(nostack, preserves_flags),
                );
            }
        }
    }
}

/// RAII wrapper for an owned Win32 `HANDLE` (events, process handles) that calls `CloseHandle`.
#[derive(Debug)]
pub struct OwnedHandle(HANDLE);

// SAFETY: Win32 kernel object handles (`HANDLE`) for events/processes are process-wide and safe
// to transfer or signal across threads.
unsafe impl Send for OwnedHandle {}
// SAFETY: Signaling or waiting on a valid kernel event `HANDLE` is thread-safe in Win32.
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    /// Wraps an owned Win32 `HANDLE`.
    #[must_use]
    pub const fn new(handle: HANDLE) -> Self {
        Self(handle)
    }

    /// Returns the underlying raw `HANDLE`.
    #[inline]
    #[must_use]
    pub const fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned Win32 handle not closed elsewhere.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// RAII wrapper around Win32 `PROPVARIANT` ensuring `PropVariantClear` is always called.
pub struct PropVariantGuard(PROPVARIANT);

impl PropVariantGuard {
    /// Wraps an owned `PROPVARIANT` returned by `IPropertyStore::GetValue`.
    #[must_use]
    pub const fn new(pv: PROPVARIANT) -> Self {
        Self(pv)
    }

    /// Extracts a UTF-8 `String` if this `PROPVARIANT` holds a `VT_LPWSTR`.
    #[must_use]
    pub fn as_string(&self) -> Option<String> {
        // SAFETY: We inspect the union tag `vt` first and only read `pwszVal` when `vt == VT_LPWSTR`.
        unsafe {
            let inner = &self.0.Anonymous.Anonymous;
            if inner.vt == VT_LPWSTR {
                let ptr = inner.Anonymous.pwszVal;
                if !ptr.is_null() {
                    return ptr.to_string().ok();
                }
            }
        }
        None
    }
}

impl Drop for PropVariantGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned `PROPVARIANT` initialized by COM.
        let _ = unsafe { PropVariantClear(&raw mut self.0) };
    }
}

/// Converts a COM task-allocated `PWSTR` into a Rust `String` and frees it via `CoTaskMemFree`.
#[must_use]
pub fn pwstr_to_string_and_free(pwstr: PWSTR) -> String {
    if pwstr.is_null() {
        return String::new();
    }
    // SAFETY: `pwstr` is a valid NUL-terminated UTF-16 string allocated by COM (`CoTaskMemAlloc`).
    let text = unsafe { pwstr.to_string() }.unwrap_or_default();
    // SAFETY: `pwstr` was allocated by COM and is freed exactly once here.
    unsafe {
        CoTaskMemFree(Some(pwstr.0.cast::<c_void>()));
    }
    text
}

/// Converts a `windows_core::Error` into a structured [`WinAudioError::Os`].
#[must_use]
pub fn map_win_err(context: &'static str, err: &windows_core::Error) -> WinAudioError {
    WinAudioError::Os {
        context,
        code: err.code().0 as u32,
        message: err.message(),
    }
}

/// Encodes a Rust `&str` as a NUL-terminated UTF-16 `Vec<u16>` for Win32 `PCWSTR` calls.
#[must_use]
pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
