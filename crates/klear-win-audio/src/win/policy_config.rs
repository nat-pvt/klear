//! Isolated COM wrapper around the undocumented Windows `IPolicyConfig` interface
//! for programmatically switching default audio endpoints (matching `EarTrumpet` / `SoundSwitch`).

use std::ffi::c_void;

use windows::Win32::Media::Audio::{ERole, eCommunications, eConsole, eMultimedia};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows_core::{GUID, HRESULT, IUnknown, PCWSTR, interface};

use crate::config::AudioRoleScope;
use crate::error::{Result, WinAudioError};
use crate::win::com::{ComGuard, map_win_err, to_wide_null};
use crate::win::devices::create_enumerator;

/// `CLSID_CPolicyConfigClient` (`{870af99c-171d-4f9e-af0d-e63df40c2bc9}`) on Windows 10/11.
const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870a_f99c_171d_4f9e_af0d_e63d_f40c_2bc9);

/// Undocumented Windows 10/11 `IPolicyConfig` COM interface (`{f8679f50-850a-41cf-9c72-430f290290c8}`).
///
/// All 12 vtable slots following `IUnknown` are declared in exact ABI order so `SetDefaultEndpoint`
/// invokes slot 13 (`0`-indexed after `QueryInterface`, `AddRef`, `Release`).
#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn get_mix_format(&self, device_id: PCWSTR, format: *mut *mut c_void) -> HRESULT;
    fn get_device_format(
        &self,
        device_id: PCWSTR,
        default_format: i32,
        format: *mut *mut c_void,
    ) -> HRESULT;
    fn reset_device_format(&self, device_id: PCWSTR) -> HRESULT;
    fn set_device_format(
        &self,
        device_id: PCWSTR,
        endpoint_format: *const c_void,
        mix_format: *const c_void,
    ) -> HRESULT;
    fn get_processing_period(
        &self,
        device_id: PCWSTR,
        default_period: i32,
        default_duration: *mut i64,
        min_duration: *mut i64,
    ) -> HRESULT;
    fn set_processing_period(&self, device_id: PCWSTR, default_duration: *const i64) -> HRESULT;
    fn get_share_mode(&self, device_id: PCWSTR, mode: *mut c_void) -> HRESULT;
    fn set_share_mode(&self, device_id: PCWSTR, mode: *const c_void) -> HRESULT;
    fn get_property_value(
        &self,
        device_id: PCWSTR,
        store_type: i32,
        key: *const c_void,
        value: *mut c_void,
    ) -> HRESULT;
    fn set_property_value(
        &self,
        device_id: PCWSTR,
        store_type: i32,
        key: *const c_void,
        value: *const c_void,
    ) -> HRESULT;
    fn set_default_endpoint(&self, device_id: PCWSTR, role: ERole) -> HRESULT;
    fn set_endpoint_visibility(&self, device_id: PCWSTR, visible: i32) -> HRESULT;
}

/// Switches the Windows default audio endpoint for the roles specified by `scope`.
///
/// Validates that `device_id` exists via `IMMDeviceEnumerator::GetDevice` first so unknown IDs
/// return [`WinAudioError::DeviceNotFound`] cleanly.
pub fn set_default_device(device_id: &str, scope: AudioRoleScope) -> Result<()> {
    let _com = ComGuard::init_mta()?;
    let enumerator = create_enumerator()?;
    let wide_id = to_wide_null(device_id);

    // Verify the endpoint exists before invoking undocumented IPolicyConfig.
    // SAFETY: `wide_id` is NUL-terminated UTF-16 and lives across the COM call.
    unsafe { enumerator.GetDevice(PCWSTR(wide_id.as_ptr())) }.map_err(|_| {
        WinAudioError::DeviceNotFound {
            device_id: device_id.to_owned(),
        }
    })?;

    // SAFETY: COM is initialized via `ComGuard`; `CLSID_POLICY_CONFIG_CLIENT` implements
    // `IPolicyConfig` on Windows 10 (20H2+) and Windows 11.
    let policy: IPolicyConfig =
        unsafe { CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL) }
            .map_err(|e| map_win_err("CoCreateInstance(IPolicyConfig)", &e))?;

    let roles: &[ERole] = match scope {
        AudioRoleScope::All => &[eConsole, eMultimedia, eCommunications],
        AudioRoleScope::MultimediaOnly => &[eConsole, eMultimedia],
        AudioRoleScope::CommunicationsOnly => &[eCommunications],
    };

    for &role in roles {
        // SAFETY: `wide_id` is a valid NUL-terminated UTF-16 endpoint ID and `role` is a valid `ERole`.
        let hr = unsafe { policy.set_default_endpoint(PCWSTR(wide_id.as_ptr()), role) };
        hr.ok()
            .map_err(|e| map_win_err("IPolicyConfig::SetDefaultEndpoint", &e))?;
    }

    Ok(())
}
