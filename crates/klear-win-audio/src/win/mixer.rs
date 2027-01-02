//! Windows WASAPI per-application audio session mixer (`IAudioSessionManager2`).

use klear_ipc::AppAudioSession;
use windows::Win32::Foundation::S_OK;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, AudioSessionStateExpired, IAudioSessionControl2,
    IAudioSessionManager2, ISimpleAudioVolume, eRender,
};
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_core::{GUID, Interface, PWSTR};

use crate::error::{Result, WinAudioError};
use crate::grouping::{RawSessionSample, group_key_for_session, group_sessions};
use crate::win::com::{ComGuard, OwnedHandle, map_win_err, pwstr_to_string_and_free};
use crate::win::devices::{create_enumerator, resolve_device};

/// Lists grouped per-application audio sessions on the default (or specified) output device.
///
/// Includes `System Sounds` and all `Active` / `Inactive` sessions (excluding `Expired` ones).
pub fn list_app_sessions(output_device_id: Option<&str>) -> Result<Vec<AppAudioSession>> {
    let _com = ComGuard::init_mta()?;
    let enumerator = create_enumerator()?;
    let device = resolve_device(&enumerator, eRender, output_device_id)?;

    // SAFETY: `device` is a valid render `IMMDevice`; `IAudioSessionManager2` is supported on Vista+.
    let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|e| map_win_err("IMMDevice::Activate(IAudioSessionManager2)", &e))?;

    // SAFETY: `manager` is a valid `IAudioSessionManager2`.
    let session_enum = unsafe { manager.GetSessionEnumerator() }
        .map_err(|e| map_win_err("IAudioSessionManager2::GetSessionEnumerator", &e))?;

    // SAFETY: `session_enum` is a valid `IAudioSessionEnumerator`.
    let count = unsafe { session_enum.GetCount() }
        .map_err(|e| map_win_err("IAudioSessionEnumerator::GetCount", &e))?;

    let mut samples = Vec::with_capacity(count as usize);

    for idx in 0..count {
        // SAFETY: `idx < count` is within bounds of `session_enum`.
        let Ok(control) = (unsafe { session_enum.GetSession(idx) }) else {
            continue;
        };
        let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
            continue;
        };

        // SAFETY: Valid `IAudioSessionControl2`.
        let Ok(state) = (unsafe { control2.GetState() }) else {
            continue;
        };
        if state == AudioSessionStateExpired {
            continue;
        }

        // SAFETY: Valid `IAudioSessionControl2`.
        let is_system_sounds = unsafe { control2.IsSystemSoundsSession() } == S_OK;
        // SAFETY: Valid `IAudioSessionControl2`.
        let pid = unsafe { control2.GetProcessId() }.unwrap_or(0);
        // SAFETY: Valid `IAudioSessionControl2`; returned `PWSTR` freed via helper.
        let raw_id = unsafe { control2.GetSessionInstanceIdentifier() }
            .map(pwstr_to_string_and_free)
            .unwrap_or_default();
        // SAFETY: Valid `IAudioSessionControl2`; returned `PWSTR` freed via helper.
        let display_name = unsafe { control2.GetDisplayName() }
            .map(pwstr_to_string_and_free)
            .unwrap_or_default();

        let process_path = if is_system_sounds || pid == 0 {
            None
        } else {
            query_process_image_path(pid)
        };

        let (volume, muted) = if let Ok(simple_vol) = control.cast::<ISimpleAudioVolume>() {
            // SAFETY: Valid `ISimpleAudioVolume`.
            let vol = unsafe { simple_vol.GetMasterVolume() }.unwrap_or(1.0);
            // SAFETY: Valid `ISimpleAudioVolume`.
            let is_muted = unsafe { simple_vol.GetMute() }.is_ok_and(windows_core::BOOL::as_bool);
            (vol, is_muted)
        } else {
            (1.0, false)
        };

        let peak = if let Ok(meter) = control.cast::<IAudioMeterInformation>() {
            // SAFETY: Valid `IAudioMeterInformation`.
            unsafe { meter.GetPeakValue() }.unwrap_or(0.0)
        } else {
            0.0
        };

        samples.push(RawSessionSample {
            raw_id,
            pid,
            is_system_sounds,
            display_name,
            process_path,
            volume,
            muted,
            peak,
            is_active: state == AudioSessionStateActive,
        });
    }

    Ok(group_sessions(&samples))
}

/// Sets linear volume (`0.0..=1.0`) for all WASAPI sessions belonging to application group `session_id`.
pub fn set_app_volume(session_id: &str, volume: f32, output_device_id: Option<&str>) -> Result<()> {
    let clamped = if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        return Err(WinAudioError::InvalidConfig {
            reason: "volume must be a finite number in 0.0..=1.0".to_owned(),
        });
    };

    apply_to_session_group(session_id, output_device_id, |simple_vol| {
        // SAFETY: Valid `ISimpleAudioVolume` and valid `GUID::zeroed()` event context pointer.
        unsafe { simple_vol.SetMasterVolume(clamped, &GUID::zeroed()) }
            .map_err(|e| map_win_err("ISimpleAudioVolume::SetMasterVolume", &e))
    })
}

/// Mutes or unmutes all WASAPI sessions belonging to application group `session_id`.
pub fn set_app_mute(session_id: &str, muted: bool, output_device_id: Option<&str>) -> Result<()> {
    apply_to_session_group(session_id, output_device_id, |simple_vol| {
        // SAFETY: Valid `ISimpleAudioVolume` and valid `GUID::zeroed()` event context pointer.
        unsafe { simple_vol.SetMute(muted, &GUID::zeroed()) }
            .map_err(|e| map_win_err("ISimpleAudioVolume::SetMute", &e))
    })
}

fn apply_to_session_group<F>(
    target_group_id: &str,
    output_device_id: Option<&str>,
    mut action: F,
) -> Result<()>
where
    F: FnMut(&ISimpleAudioVolume) -> Result<()>,
{
    let _com = ComGuard::init_mta()?;
    let enumerator = create_enumerator()?;
    let device = resolve_device(&enumerator, eRender, output_device_id)?;

    // SAFETY: `device` is a valid render `IMMDevice`.
    let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|e| map_win_err("IMMDevice::Activate(IAudioSessionManager2)", &e))?;
    // SAFETY: `manager` is a valid `IAudioSessionManager2`.
    let session_enum = unsafe { manager.GetSessionEnumerator() }
        .map_err(|e| map_win_err("IAudioSessionManager2::GetSessionEnumerator", &e))?;
    // SAFETY: `session_enum` is a valid `IAudioSessionEnumerator`.
    let count = unsafe { session_enum.GetCount() }
        .map_err(|e| map_win_err("IAudioSessionEnumerator::GetCount", &e))?;

    let mut matched = 0_usize;

    for idx in 0..count {
        // SAFETY: `idx < count` is within bounds of `session_enum`.
        let Ok(control) = (unsafe { session_enum.GetSession(idx) }) else {
            continue;
        };
        let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
            continue;
        };
        // SAFETY: Valid `IAudioSessionControl2`.
        if unsafe { control2.GetState() }.ok() == Some(AudioSessionStateExpired) {
            continue;
        }

        // SAFETY: Valid `IAudioSessionControl2`.
        let is_system_sounds = unsafe { control2.IsSystemSoundsSession() } == S_OK;
        // SAFETY: Valid `IAudioSessionControl2`.
        let pid = unsafe { control2.GetProcessId() }.unwrap_or(0);
        // SAFETY: Valid `IAudioSessionControl2`; `PWSTR` freed via helper.
        let raw_id = unsafe { control2.GetSessionInstanceIdentifier() }
            .map(pwstr_to_string_and_free)
            .unwrap_or_default();
        let process_path = if is_system_sounds || pid == 0 {
            None
        } else {
            query_process_image_path(pid)
        };

        let group_key =
            group_key_for_session(is_system_sounds, process_path.as_deref(), pid, &raw_id);

        if group_key == target_group_id || raw_id == target_group_id {
            if let Ok(simple_vol) = control.cast::<ISimpleAudioVolume>() {
                action(&simple_vol)?;
                matched += 1;
            }
        }
    }

    if matched == 0 {
        return Err(WinAudioError::SessionNotFound {
            session_id: target_group_id.to_owned(),
        });
    }

    Ok(())
}

/// Resolves the executable path for `pid` using minimal `PROCESS_QUERY_LIMITED_INFORMATION` rights.
fn query_process_image_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    // SAFETY: `OpenProcess` with `PROCESS_QUERY_LIMITED_INFORMATION` does not require admin rights
    // for standard user processes; handle is closed via `OwnedHandle`.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let handle = OwnedHandle::new(handle);

    let mut buf = [0_u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` is valid writable UTF-16 memory of length `len` elements.
    unsafe {
        QueryFullProcessImageNameW(
            handle.raw(),
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &raw mut len,
        )
    }
    .ok()?;

    let slice = buf.get(..len as usize)?;
    Some(String::from_utf16_lossy(slice))
}
