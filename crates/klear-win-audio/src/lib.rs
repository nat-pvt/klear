//! Windows WASAPI audio hub integration for Klear (Phase 2).
//!
//! Provides:
//! * Active input/output endpoint enumeration (`IMMDeviceEnumerator`) and virtual-cable detection.
//! * Programmatic default endpoint switching (`IPolicyConfig`, configurable `AudioRoleScope`).
//! * Per-application WASAPI volume/mute/peak mixer grouped cleanly by application (`IAudioSessionManager2`).
//! * Real-time lock-free microphone engine (`MicEngine`) with `klear-dsp` + `klear-ai`,
//!   independent Virtual Cable and hot-toggleable click-free A/B Sidetone outputs, XLR channel
//!   selection, clock-drift recentering, and automatic hotplug/default-device recovery.
//!
//! All `unsafe` Win32/COM calls are isolated under `src/win/` with explicit `// SAFETY:` proofs.
//! On non-Windows targets, portable modules and zero-allocation primitives remain fully testable
//! while OS entry points return [`WinAudioError::UnsupportedPlatform`].

#![allow(unsafe_code)]

pub mod channel;
pub mod config;
pub mod error;
pub mod grouping;
pub mod ringbuf;
pub mod telemetry;
pub mod triple_buffer;
pub mod virtual_cable;

#[cfg(windows)]
mod win;

pub use config::{
    AudioRoleScope, EngineStatus, InputChannelMode, LiveMicParams, MicEngineConfig, SidetoneSource,
    VirtualCableKind, VirtualCableMatch,
};
pub use error::{Result, WinAudioError};
pub use grouping::{SYSTEM_SOUNDS_DISPLAY_NAME, SYSTEM_SOUNDS_SESSION_ID};
pub use telemetry::EngineTelemetrySnapshot;
pub use virtual_cable::{detect_virtual_cable_devices, detect_virtual_cable_kind};

use klear_ipc::{AppAudioSession, AudioDeviceInfo};

/// Lists all active Windows input (microphone / capture) devices.
///
/// # Errors
/// Returns [`WinAudioError::UnsupportedPlatform`] on non-Windows targets or an OS COM error.
pub fn list_input_devices() -> Result<Vec<AudioDeviceInfo>> {
    #[cfg(windows)]
    {
        win::devices::list_input_devices()
    }
    #[cfg(not(windows))]
    {
        Err(WinAudioError::UnsupportedPlatform)
    }
}

/// Lists all active Windows output (headphone / speaker / virtual cable) devices.
///
/// # Errors
/// Returns [`WinAudioError::UnsupportedPlatform`] on non-Windows targets or an OS COM error.
pub fn list_output_devices() -> Result<Vec<AudioDeviceInfo>> {
    #[cfg(windows)]
    {
        win::devices::list_output_devices()
    }
    #[cfg(not(windows))]
    {
        Err(WinAudioError::UnsupportedPlatform)
    }
}

/// Switches the Windows default input or output audio endpoint for the given [`AudioRoleScope`].
///
/// # Errors
/// Returns [`WinAudioError::DeviceNotFound`] if `device_id` does not match an endpoint,
/// [`WinAudioError::UnsupportedPlatform`] on non-Windows targets, or an OS COM error.
pub fn set_default_device(device_id: &str, scope: AudioRoleScope) -> Result<()> {
    #[cfg(windows)]
    {
        win::policy_config::set_default_device(device_id, scope)
    }
    #[cfg(not(windows))]
    {
        let _ = (device_id, scope);
        Err(WinAudioError::UnsupportedPlatform)
    }
}

/// Lists grouped per-application audio sessions on the default (or specified) output device.
///
/// Includes `System Sounds` and `Active`/`Inactive` applications (excluding `Expired` sessions).
///
/// # Errors
/// Returns [`WinAudioError::UnsupportedPlatform`] on non-Windows targets or an OS COM error.
pub fn list_app_sessions(output_device_id: Option<&str>) -> Result<Vec<AppAudioSession>> {
    #[cfg(windows)]
    {
        win::mixer::list_app_sessions(output_device_id)
    }
    #[cfg(not(windows))]
    {
        let _ = output_device_id;
        Err(WinAudioError::UnsupportedPlatform)
    }
}

/// Sets linear volume (`0.0..=1.0`) for all WASAPI sessions in application group `session_id`.
///
/// # Errors
/// Returns [`WinAudioError::SessionNotFound`] if no matching sessions exist,
/// [`WinAudioError::InvalidConfig`] if `volume` is non-finite, or an OS COM error.
pub fn set_app_volume(session_id: &str, volume: f32, output_device_id: Option<&str>) -> Result<()> {
    #[cfg(windows)]
    {
        win::mixer::set_app_volume(session_id, volume, output_device_id)
    }
    #[cfg(not(windows))]
    {
        let _ = (session_id, volume, output_device_id);
        Err(WinAudioError::UnsupportedPlatform)
    }
}

/// Mutes or unmutes all WASAPI sessions in application group `session_id`.
///
/// # Errors
/// Returns [`WinAudioError::SessionNotFound`] if no matching sessions exist, or an OS COM error.
pub fn set_app_mute(session_id: &str, muted: bool, output_device_id: Option<&str>) -> Result<()> {
    #[cfg(windows)]
    {
        win::mixer::set_app_mute(session_id, muted, output_device_id)
    }
    #[cfg(not(windows))]
    {
        let _ = (session_id, muted, output_device_id);
        Err(WinAudioError::UnsupportedPlatform)
    }
}

#[cfg(windows)]
pub use win::engine::MicEngine;

/// Cross-platform stub for [`MicEngine`] on non-Windows targets so workspace builds stay green.
#[cfg(not(windows))]
#[derive(Debug)]
pub struct MicEngine {
    config: MicEngineConfig,
    current_params: LiveMicParams,
}

#[cfg(not(windows))]
impl MicEngine {
    /// Returns [`WinAudioError::UnsupportedPlatform`] on non-Windows operating systems.
    ///
    /// # Errors
    /// Always returns [`WinAudioError::UnsupportedPlatform`].
    #[allow(clippy::needless_pass_by_value)]
    pub fn start(config: MicEngineConfig) -> Result<Self> {
        let _ = config;
        Err(WinAudioError::UnsupportedPlatform)
    }

    /// Returns the startup configuration.
    #[must_use]
    pub const fn config(&self) -> &MicEngineConfig {
        &self.config
    }

    /// Returns the latest live parameters.
    #[must_use]
    pub const fn current_params(&self) -> &LiveMicParams {
        &self.current_params
    }

    /// No-op on non-Windows targets.
    pub fn update_params(&mut self, params: LiveMicParams) {
        self.current_params = params;
    }

    /// No-op on non-Windows targets.
    pub fn set_mic_config(&mut self, mic: klear_dsp::MicChainConfig) {
        self.current_params.mic = mic;
    }

    /// No-op on non-Windows targets.
    pub fn set_mic_bypass(&mut self, bypass: bool) {
        self.current_params.mic.bypass = bypass;
    }

    /// No-op on non-Windows targets.
    pub fn set_denoiser_mode(&mut self, mode: klear_ai::DenoiserMode) {
        self.current_params.denoiser_mode = mode;
    }

    /// No-op on non-Windows targets.
    pub fn set_sidetone_enabled(&mut self, enabled: bool) {
        self.current_params.sidetone_enabled = enabled;
    }

    /// No-op on non-Windows targets.
    pub fn set_sidetone_source(&mut self, source: SidetoneSource) {
        self.current_params.sidetone_source = source;
    }

    /// No-op on non-Windows targets.
    pub fn set_sidetone_gain_db(&mut self, gain_db: f32) {
        self.current_params.sidetone_gain_db = gain_db;
    }

    /// Returns empty telemetry on non-Windows targets.
    #[must_use]
    pub fn telemetry(&self) -> EngineTelemetrySnapshot {
        EngineTelemetrySnapshot::default()
    }

    /// Always returns [`EngineStatus::Stopped`] on non-Windows targets.
    #[must_use]
    pub fn status(&self) -> EngineStatus {
        EngineStatus::Stopped
    }

    /// No-op on non-Windows targets.
    pub fn stop(&mut self) {}
}
