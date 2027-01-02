//! Windows Core Audio endpoint enumeration (`IMMDeviceEnumerator`).

use klear_ipc::AudioDeviceInfo;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, STGM_READ};
use windows_core::PCWSTR;

use crate::error::{Result, WinAudioError};
use crate::win::com::{
    ComGuard, PropVariantGuard, map_win_err, pwstr_to_string_and_free, to_wide_null,
};

/// Creates a new `IMMDeviceEnumerator` COM instance (caller must have COM initialized).
pub fn create_enumerator() -> Result<IMMDeviceEnumerator> {
    // SAFETY: COM is initialized on the calling thread; `MMDeviceEnumerator` is a standard Windows class.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|e| map_win_err("CoCreateInstance(MMDeviceEnumerator)", &e))
}

/// Lists all active Windows input (capture / microphone) endpoints.
pub fn list_input_devices() -> Result<Vec<AudioDeviceInfo>> {
    list_devices_for_flow(eCapture)
}

/// Lists all active Windows output (render / headphone / speaker) endpoints.
pub fn list_output_devices() -> Result<Vec<AudioDeviceInfo>> {
    list_devices_for_flow(eRender)
}

/// Resolves an `IMMDevice` by explicit `device_id` or by current Windows default (`eConsole`).
pub fn resolve_device(
    enumerator: &IMMDeviceEnumerator,
    flow: EDataFlow,
    device_id: Option<&str>,
) -> Result<IMMDevice> {
    match device_id {
        Some(id) => {
            let wide = to_wide_null(id);
            // SAFETY: `wide` is NUL-terminated UTF-16 and lives across the COM call.
            unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr())) }.map_err(|_| {
                WinAudioError::DeviceNotFound {
                    device_id: id.to_owned(),
                }
            })
        }
        None => {
            // SAFETY: Valid `EDataFlow` and `ERole` enum values.
            unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) }.map_err(|e| {
                WinAudioError::DeviceNotFound {
                    device_id: format!("default ({})", e.message()),
                }
            })
        }
    }
}

/// Reads an endpoint's unique Windows ID and friendly name (`PKEY_Device_FriendlyName`).
pub fn device_id_and_name(device: &IMMDevice) -> Result<(String, String)> {
    // SAFETY: `device` is a valid `IMMDevice` COM pointer; returned `PWSTR` is freed via helper.
    let id_pwstr = unsafe { device.GetId() }.map_err(|e| map_win_err("IMMDevice::GetId", &e))?;
    let id = pwstr_to_string_and_free(id_pwstr);

    // SAFETY: `STGM_READ` opens the endpoint property store in read-only mode.
    let name = match unsafe { device.OpenPropertyStore(STGM_READ) } {
        Ok(store) => {
            // SAFETY: `PKEY_Device_FriendlyName` is a valid static `PROPERTYKEY`.
            match unsafe { store.GetValue(&PKEY_Device_FriendlyName) } {
                Ok(pv) => PropVariantGuard::new(pv)
                    .as_string()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| id.clone()),
                Err(_) => id.clone(),
            }
        }
        Err(_) => id.clone(),
    };

    Ok((id, name))
}

/// Returns the default endpoint ID for `(flow, role)` if one is currently active.
pub fn default_device_id(
    enumerator: &IMMDeviceEnumerator,
    flow: EDataFlow,
    role: ERole,
) -> Option<String> {
    // SAFETY: Valid COM enumerator and enum parameters.
    let dev = unsafe { enumerator.GetDefaultAudioEndpoint(flow, role) }.ok()?;
    // SAFETY: Valid `IMMDevice`; `PWSTR` freed via helper.
    let id_pwstr = unsafe { dev.GetId() }.ok()?;
    Some(pwstr_to_string_and_free(id_pwstr))
}

fn list_devices_for_flow(flow: EDataFlow) -> Result<Vec<AudioDeviceInfo>> {
    let _com = ComGuard::init_mta()?;
    let enumerator = create_enumerator()?;
    let default_id = default_device_id(&enumerator, flow, eConsole);

    // SAFETY: Valid enumerator, flow, and `DEVICE_STATE_ACTIVE` mask.
    let collection = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }
        .map_err(|e| map_win_err("IMMDeviceEnumerator::EnumAudioEndpoints", &e))?;

    // SAFETY: `collection` is a valid `IMMDeviceCollection`.
    let count = unsafe { collection.GetCount() }
        .map_err(|e| map_win_err("IMMDeviceCollection::GetCount", &e))?;

    let mut devices = Vec::with_capacity(count as usize);
    for idx in 0..count {
        // SAFETY: `idx < count` is within bounds of `collection`.
        let Ok(dev) = (unsafe { collection.Item(idx) }) else {
            continue;
        };
        if let Ok((id, name)) = device_id_and_name(&dev) {
            let is_default = default_id.as_deref() == Some(id.as_str());
            devices.push(AudioDeviceInfo {
                id,
                name,
                is_default,
            });
        }
    }

    devices.sort_by(|a, b| {
        b.is_default.cmp(&a.is_default).then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
    });

    Ok(devices)
}
