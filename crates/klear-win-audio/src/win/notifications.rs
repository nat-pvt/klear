//! Windows `IMMNotificationClient` listener for endpoint hotplug and default-device changes.

// The `windows_core::implement` proc-macro expands helper impl blocks annotated with `#[inline(always)]`.
#![allow(clippy::inline_always)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    DEVICE_STATE, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, eCapture, eRender,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows_core::{PCWSTR, Result as WinResult, implement};

use crate::error::Result;
use crate::win::com::{OwnedHandle, map_win_err};

/// Atomic change flags populated by Windows' `IMMNotificationClient` callback thread.
#[derive(Debug)]
pub struct EndpointChangeSignal {
    capture_dirty: AtomicBool,
    render_dirty: AtomicBool,
    topology_dirty: AtomicBool,
    wake_event: OwnedHandle,
}

impl EndpointChangeSignal {
    /// Creates a new change signal backed by a Win32 auto-reset event.
    pub fn new() -> Result<Arc<Self>> {
        // SAFETY: Valid arguments for an unnamed auto-reset Win32 event.
        let handle = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|e| map_win_err("CreateEventW(EndpointChangeSignal)", &e))?;
        Ok(Arc::new(Self {
            capture_dirty: AtomicBool::new(false),
            render_dirty: AtomicBool::new(false),
            topology_dirty: AtomicBool::new(false),
            wake_event: OwnedHandle::new(handle),
        }))
    }

    /// Returns the Win32 `HANDLE` signaled whenever an audio endpoint event fires.
    #[must_use]
    pub const fn wake_handle(&self) -> windows::Win32::Foundation::HANDLE {
        self.wake_event.raw()
    }

    /// Signals the supervisor wake event manually (e.g. on engine shutdown or stream invalidation).
    pub fn notify_wake(&self) {
        // SAFETY: `wake_event` is an owned valid Win32 event handle.
        let _ = unsafe { SetEvent(self.wake_event.raw()) };
    }

    /// Consumes and returns `(capture_changed, render_changed, topology_changed)`.
    #[must_use]
    pub fn take_flags(&self) -> (bool, bool, bool) {
        (
            self.capture_dirty.swap(false, Ordering::AcqRel),
            self.render_dirty.swap(false, Ordering::AcqRel),
            self.topology_dirty.swap(false, Ordering::AcqRel),
        )
    }

    fn mark_default_changed(&self, flow: EDataFlow) {
        if flow == eCapture {
            self.capture_dirty.store(true, Ordering::Release);
        } else if flow == eRender {
            self.render_dirty.store(true, Ordering::Release);
        } else {
            self.capture_dirty.store(true, Ordering::Release);
            self.render_dirty.store(true, Ordering::Release);
        }
        self.notify_wake();
    }

    fn mark_topology_changed(&self) {
        self.topology_dirty.store(true, Ordering::Release);
        self.notify_wake();
    }
}

#[implement(IMMNotificationClient)]
struct NotificationClientImpl {
    signal: Arc<EndpointChangeSignal>,
}

#[allow(non_snake_case)]
impl IMMNotificationClient_Impl for NotificationClientImpl_Impl {
    fn OnDeviceStateChanged(&self, _device_id: &PCWSTR, _new_state: DEVICE_STATE) -> WinResult<()> {
        self.signal.mark_topology_changed();
        Ok(())
    }

    fn OnDeviceAdded(&self, _device_id: &PCWSTR) -> WinResult<()> {
        self.signal.mark_topology_changed();
        Ok(())
    }

    fn OnDeviceRemoved(&self, _device_id: &PCWSTR) -> WinResult<()> {
        self.signal.mark_topology_changed();
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        _role: ERole,
        _default_device_id: &PCWSTR,
    ) -> WinResult<()> {
        self.signal.mark_default_changed(flow);
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _device_id: &PCWSTR, _key: &PROPERTYKEY) -> WinResult<()> {
        Ok(())
    }
}

/// RAII registration of an `IMMNotificationClient` callback on an `IMMDeviceEnumerator`.
pub struct EndpointNotificationGuard {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
}

impl EndpointNotificationGuard {
    /// Registers a notification callback that updates `signal` when endpoints change.
    pub fn register(
        enumerator: IMMDeviceEnumerator,
        signal: Arc<EndpointChangeSignal>,
    ) -> Result<Self> {
        let client: IMMNotificationClient = NotificationClientImpl { signal }.into();
        // SAFETY: `enumerator` and `client` are valid COM interfaces; unregistered on drop.
        unsafe { enumerator.RegisterEndpointNotificationCallback(&client) }.map_err(|e| {
            map_win_err(
                "IMMDeviceEnumerator::RegisterEndpointNotificationCallback",
                &e,
            )
        })?;
        Ok(Self { enumerator, client })
    }
}

impl Drop for EndpointNotificationGuard {
    fn drop(&mut self) {
        // SAFETY: Matches `RegisterEndpointNotificationCallback` in `Self::register`.
        let _ = unsafe {
            self.enumerator
                .UnregisterEndpointNotificationCallback(&self.client)
        };
    }
}
