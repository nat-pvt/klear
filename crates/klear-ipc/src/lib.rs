//! Shared IPC contract between `klear-tray`, `klear-ui`, and `klear-win-apo`.
//!
//! Uses length-prefixed JSON framing over Windows Named Pipes (`\\.\pipe\klear-daemon-v1`)
//! for low-frequency UI control commands, and compact snapshots for real-time metering and
//! Session 0 APO state synchronization.

#![forbid(unsafe_code)]

use klear_ai::{DenoiserMode, ModelStatus};
use klear_dsp::{MicChainConfig, MicTelemetry, OutputChainConfig, OutputTelemetry};
use klear_presets::KlearProfile;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Protocol version checked on handshake between `klear-ui` and `klear-tray`.
pub const PROTOCOL_VERSION: u32 = 1;

/// Windows Named Pipe endpoint served by `klear-tray.exe`.
pub const NAMED_PIPE_PATH: &str = r"\\.\pipe\klear-daemon-v1";

/// Relative path under `%ProgramData%` for atomic APO state snapshots (readable by `LOCAL SERVICE`).
pub const APO_STATE_REL_PATH: &str = r"Klear\state.bin";

/// Hard upper bound on a single IPC message frame (`1 MiB`) to prevent memory exhaustion.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// Health status of the Windows user-mode Audio Processing Object (`klear_apo.dll`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApoHealthStatus {
    /// APO is not enabled; Klear is operating in virtual-cable / WASAPI fallback mode.
    FallbackMode,
    /// APO is registered and actively processing audio on the selected devices.
    Active,
    /// Windows Update or driver reinstall cleared APO registration; 1-click repair available.
    NeedsRepair { reason: String },
    /// Safety fuse tripped inside `audiodg.exe`; audio is in pure pass-through mode.
    SafetyBypassed { reason: String },
}

/// Represents an active Windows application audio session in the per-app mixer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppAudioSession {
    /// Unique Windows audio session identifier.
    pub session_id: String,
    /// Process ID (`PID`).
    pub pid: u32,
    /// Friendly application display name (e.g. `"Discord"`, `"Firefox"`).
    pub display_name: String,
    /// Normalized linear volume (`0.0..=1.0`).
    pub volume: f32,
    /// Whether the session is muted.
    pub muted: bool,
    /// Instantaneous peak meter (`0.0..=1.0`).
    pub peak: f32,
}

/// Audio endpoint summary for input/output device pickers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    /// Windows `IMMDevice` endpoint ID.
    pub id: String,
    /// Friendly device name.
    pub name: String,
    /// Whether this device is currently the Windows default.
    pub is_default: bool,
}

/// Real-time metering frame streamed to `klear-ui` only while the window is open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct TelemetryFrame {
    /// Microphone DSP & level telemetry.
    pub mic: MicTelemetry,
    /// AI Voice Activity Detection probability (`0.0..=1.0`).
    pub vad_probability: f32,
    /// Stereo output / headphone telemetry.
    pub output: OutputTelemetry,
    /// Estimated DSP CPU load percentage of one core.
    pub dsp_cpu_pct: f32,
}

/// Complete daemon state snapshot sent when `klear-ui.exe` connects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonStateSnapshot {
    /// IPC protocol version.
    pub protocol_version: u32,
    /// Active profile configuration.
    pub profile: KlearProfile,
    /// Whether live A/B mic sidetone monitoring is currently active.
    pub sidetone_enabled: bool,
    /// APO registration & safety health.
    pub apo_health: ApoHealthStatus,
    /// On-demand `DeepFilterNet3` model installation status.
    pub deepfilter_status: ModelStatus,
    /// Active per-application audio sessions.
    pub sessions: Vec<AppAudioSession>,
    /// Available input microphones.
    pub input_devices: Vec<AudioDeviceInfo>,
    /// Available output headphones/speakers.
    pub output_devices: Vec<AudioDeviceInfo>,
}

/// Commands sent from `klear-ui.exe` to `klear-tray.exe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum UiCommand {
    /// Request the latest [`DaemonStateSnapshot`].
    GetState,
    /// Update microphone chain settings.
    SetMicConfig(Box<MicChainConfig>),
    /// Update headphone/output EQ settings.
    SetOutputConfig(Box<OutputChainConfig>),
    /// Switch active AI denoiser backend.
    SetDenoiserMode { mode: DenoiserMode },
    /// Apply a built-in voice preset by ID.
    ApplyVoicePreset { preset_id: String },
    /// Import raw Equalizer APO / `AutoEQ` `.txt` content into the output chain.
    ImportAutoEq { content: String },
    /// Toggle live mic sidetone monitoring (A/B voice preview).
    SetSidetone { enabled: bool },
    /// Set per-application linear volume (`0.0..=1.0`).
    SetAppVolume { session_id: String, volume: f32 },
    /// Mute or unmute an individual application session.
    SetAppMute { session_id: String, muted: bool },
    /// Switch default Windows output audio device.
    SetDefaultOutputDevice { device_id: String },
    /// Begin on-demand download of `DeepFilterNet3` weights.
    DownloadDeepFilterModel,
    /// Trigger 1-click APO repair (spawns elevated helper).
    RepairApo,
    /// Trigger 1-click APO rollback to native Windows audio.
    RollbackApo,
}

/// Responses and events sent from `klear-tray.exe` to `klear-ui.exe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum DaemonEvent {
    /// Full state snapshot reply.
    State(Box<DaemonStateSnapshot>),
    /// Periodic live VU-meter telemetry.
    Telemetry(TelemetryFrame),
    /// Operation acknowledged.
    Ok,
    /// Error message surfaced cleanly in the UI.
    Error { message: String },
}

/// Framing errors for IPC encoding/decoding.
#[derive(Debug, Error)]
pub enum FramingError {
    /// Frame exceeds [`MAX_FRAME_BYTES`].
    #[error("IPC frame size {size} exceeds maximum allowed {MAX_FRAME_BYTES} bytes")]
    FrameTooLarge { size: usize },
    /// Truncated length header or payload.
    #[error("incomplete IPC frame")]
    IncompleteFrame,
    /// JSON serialization/deserialization error.
    #[error("IPC JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Encodes a serializable message as a 4-byte little-endian length prefix followed by UTF-8 JSON.
///
/// # Errors
/// Returns [`FramingError`] if JSON encoding fails or the payload exceeds [`MAX_FRAME_BYTES`].
pub fn encode_frame<T: Serialize>(value: &T) -> Result<Vec<u8>, FramingError> {
    let payload = serde_json::to_vec(value)?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(FramingError::FrameTooLarge {
            size: payload.len(),
        });
    }
    let len = u32::try_from(payload.len()).map_err(|_| FramingError::FrameTooLarge {
        size: payload.len(),
    })?;
    let mut framed = Vec::with_capacity(4 + payload.len());
    framed.extend_from_slice(&len.to_le_bytes());
    framed.extend_from_slice(&payload);
    Ok(framed)
}

/// Decodes a single length-prefixed JSON frame.
///
/// # Errors
/// Returns [`FramingError`] on truncated input, oversized header, or invalid JSON.
pub fn decode_frame<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, FramingError> {
    if bytes.len() < 4 {
        return Err(FramingError::IncompleteFrame);
    }
    let declared_len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if declared_len > MAX_FRAME_BYTES {
        return Err(FramingError::FrameTooLarge { size: declared_len });
    }
    let body = bytes
        .get(4..4 + declared_len)
        .ok_or(FramingError::IncompleteFrame)?;
    Ok(serde_json::from_slice(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_and_event_frame_roundtrip() {
        let cmd = UiCommand::SetDenoiserMode {
            mode: DenoiserMode::Rnnoise,
        };
        let encoded = encode_frame(&cmd).expect("encode should succeed");
        let decoded: UiCommand = decode_frame(&encoded).expect("decode should succeed");
        assert_eq!(cmd, decoded);

        let evt = DaemonEvent::Telemetry(TelemetryFrame {
            vad_probability: 0.92,
            dsp_cpu_pct: 0.41,
            ..TelemetryFrame::default()
        });
        let encoded_evt = encode_frame(&evt).expect("encode event should succeed");
        let decoded_evt: DaemonEvent = decode_frame(&encoded_evt).expect("decode event");
        assert_eq!(evt, decoded_evt);
    }

    #[test]
    fn rejects_oversized_ipc_frame_header() {
        let bad_len = (MAX_FRAME_BYTES as u32 + 1).to_le_bytes();
        let err = decode_frame::<UiCommand>(&bad_len).unwrap_err();
        assert!(matches!(err, FramingError::FrameTooLarge { .. }));
    }
}
