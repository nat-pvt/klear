//! Shared IPC contract between `klear-tray`, `klear-ui`, and `klear-win-apo`.
//!
//! * **UI ↔ Tray:** Length-prefixed JSON framing over per-user Windows Named Pipes
//!   (`\\.\pipe\klear-daemon-v1-<sid>`) with strict frame caps.
//! * **Tray → Session 0 APO:** Versioned, CRC-32 checksummed atomic state envelope stored under
//!   `%ProgramData%\Klear\state.bin` (with read-only ACL for `LOCAL SERVICE`), ensuring `klear_apo.dll`
//!   never loads truncated or corrupted configuration snapshots.

#![forbid(unsafe_code)]

use klear_ai::{DenoiserMode, ModelStatus};
use klear_dsp::{MicChainConfig, MicTelemetry, OutputChainConfig, OutputTelemetry};
use klear_presets::KlearProfile;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Protocol version checked on handshake between `klear-ui` and `klear-tray`.
pub const PROTOCOL_VERSION: u32 = 1;

/// Default Windows Named Pipe prefix served by `klear-tray.exe`.
pub const NAMED_PIPE_PATH: &str = r"\\.\pipe\klear-daemon-v1";

/// Relative path under `%ProgramData%` for atomic APO state snapshots (readable by `LOCAL SERVICE`).
pub const APO_STATE_REL_PATH: &str = r"Klear\state.bin";

/// Hard upper bound on a single IPC message frame (`1 MiB`) to prevent memory exhaustion.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// Hard upper bound on serialized APO state file size (`64 KiB`).
pub const MAX_APO_STATE_BYTES: usize = 64 * 1024;

/// 4-byte magic prefix for `%ProgramData%\Klear\state.bin`.
pub const APO_STATE_MAGIC: [u8; 4] = *b"KLR1";

/// Binary envelope format version for `%ProgramData%\Klear\state.bin`.
pub const APO_STATE_FORMAT_VERSION: u32 = 1;

/// Header length in bytes: `magic(4) + format_version(4) + generation(8) + payload_len(4) + crc32(4)`.
const APO_HEADER_LEN: usize = 24;

/// Builds a per-user Windows Named Pipe path isolated by sanitized user SID to avoid
/// multi-session collisions on Fast User Switching hosts.
#[must_use]
pub fn named_pipe_path_for_user(user_sid: &str) -> String {
    let sanitized: String = user_sid
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(96)
        .collect();
    if sanitized.is_empty() {
        NAMED_PIPE_PATH.to_owned()
    } else {
        format!("{NAMED_PIPE_PATH}-{sanitized}")
    }
}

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

/// Atomic configuration snapshot synchronized from `klear-tray.exe` to Session 0 `klear_apo.dll`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApoStateSnapshot {
    /// Monotonically increasing revision number checked lock-free by the APO reload worker.
    pub generation: u64,
    /// Active AI denoiser mode.
    pub denoiser_mode: DenoiserMode,
    /// Microphone chain configuration.
    pub mic: MicChainConfig,
    /// Stereo headphone / output EQ configuration.
    pub output: OutputChainConfig,
}

/// Commands sent from `klear-ui.exe` to `klear-tray.exe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum UiCommand {
    /// Request the latest [`DaemonStateSnapshot`].
    GetState,
    /// Update microphone chain settings.
    SetMicConfig(Box<MicChainConfig>),
    /// Toggle microphone master bypass without resending full config.
    SetMicBypass { bypass: bool },
    /// Update headphone/output EQ settings.
    SetOutputConfig(Box<OutputChainConfig>),
    /// Toggle output EQ master bypass without resending full config.
    SetOutputBypass { bypass: bool },
    /// Switch active AI denoiser backend.
    SetDenoiserMode { mode: DenoiserMode },
    /// Apply a built-in voice preset by ID.
    ApplyVoicePreset { preset_id: String },
    /// Import raw Equalizer APO / `AutoEQ` `.txt` content into the output chain.
    ImportAutoEq { content: String },
    /// Switch active user profile by name.
    SwitchProfile { name: String },
    /// Save or update a named user profile.
    SaveProfile { profile: Box<KlearProfile> },
    /// Toggle live mic sidetone monitoring (A/B voice preview).
    SetSidetone { enabled: bool },
    /// Set per-application linear volume (`0.0..=1.0`).
    SetAppVolume { session_id: String, volume: f32 },
    /// Mute or unmute an individual application session.
    SetAppMute { session_id: String, muted: bool },
    /// Switch default Windows input (microphone) audio device.
    SetDefaultInputDevice { device_id: String },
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

/// Errors encountered while encoding or validating Session 0 APO state envelopes.
#[derive(Debug, Error)]
pub enum ApoStateError {
    /// File is too short to contain the fixed 24-byte header or declared payload.
    #[error("incomplete APO state envelope")]
    Incomplete,
    /// Magic header does not match [`APO_STATE_MAGIC`].
    #[error("invalid APO state magic header")]
    InvalidMagic,
    /// Envelope format version is not supported.
    #[error("unsupported APO state format version {found} (expected {APO_STATE_FORMAT_VERSION})")]
    UnsupportedVersion { found: u32 },
    /// Payload exceeds [`MAX_APO_STATE_BYTES`].
    #[error("APO state payload size {size} exceeds maximum {MAX_APO_STATE_BYTES} bytes")]
    PayloadTooLarge { size: usize },
    /// CRC-32 integrity check failed (torn write or tampering).
    #[error("APO state checksum mismatch (expected {expected:#010x}, actual {actual:#010x})")]
    ChecksumMismatch { expected: u32, actual: u32 },
    /// JSON payload decode/encode failure.
    #[error("APO state JSON error: {0}")]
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

/// Decodes a single length-prefixed JSON frame, returning both the value and total consumed bytes
/// (`4 + payload_len`) for stream buffer advancement.
///
/// # Errors
/// Returns [`FramingError`] on truncated input, oversized header, or invalid JSON.
pub fn decode_frame_with_len<T: for<'de> Deserialize<'de>>(
    bytes: &[u8],
) -> Result<(T, usize), FramingError> {
    if bytes.len() < 4 {
        return Err(FramingError::IncompleteFrame);
    }
    let declared_len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if declared_len > MAX_FRAME_BYTES {
        return Err(FramingError::FrameTooLarge { size: declared_len });
    }
    let total_len = 4_usize
        .checked_add(declared_len)
        .ok_or(FramingError::FrameTooLarge { size: declared_len })?;
    let body = bytes
        .get(4..total_len)
        .ok_or(FramingError::IncompleteFrame)?;
    Ok((serde_json::from_slice(body)?, total_len))
}

/// Decodes a single length-prefixed JSON frame.
///
/// # Errors
/// Returns [`FramingError`] on truncated input, oversized header, or invalid JSON.
pub fn decode_frame<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, FramingError> {
    decode_frame_with_len(bytes).map(|(value, _)| value)
}

/// Encodes an [`ApoStateSnapshot`] into the versioned, CRC-32 verified binary envelope written
/// atomically to `%ProgramData%\Klear\state.bin`.
///
/// # Errors
/// Returns [`ApoStateError`] if JSON serialization fails or exceeds [`MAX_APO_STATE_BYTES`].
pub fn encode_apo_state(snapshot: &ApoStateSnapshot) -> Result<Vec<u8>, ApoStateError> {
    let payload = serde_json::to_vec(snapshot)?;
    if payload.len() > MAX_APO_STATE_BYTES {
        return Err(ApoStateError::PayloadTooLarge {
            size: payload.len(),
        });
    }
    let payload_len = u32::try_from(payload.len()).map_err(|_| ApoStateError::PayloadTooLarge {
        size: payload.len(),
    })?;
    let checksum = crc32_ieee(&payload);

    let mut out = Vec::with_capacity(APO_HEADER_LEN + payload.len());
    out.extend_from_slice(&APO_STATE_MAGIC);
    out.extend_from_slice(&APO_STATE_FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&snapshot.generation.to_le_bytes());
    out.extend_from_slice(&payload_len.to_le_bytes());
    out.extend_from_slice(&checksum.to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Validates and decodes an [`ApoStateSnapshot`] from a binary envelope produced by
/// [`encode_apo_state`].
///
/// # Errors
/// Returns [`ApoStateError`] if magic, version, size, CRC-32 checksum, or JSON is invalid.
pub fn decode_apo_state(bytes: &[u8]) -> Result<ApoStateSnapshot, ApoStateError> {
    if bytes.len() < APO_HEADER_LEN {
        return Err(ApoStateError::Incomplete);
    }
    if bytes[0..4] != APO_STATE_MAGIC {
        return Err(ApoStateError::InvalidMagic);
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if version != APO_STATE_FORMAT_VERSION {
        return Err(ApoStateError::UnsupportedVersion { found: version });
    }
    let header_gen = u64::from_le_bytes([
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    ]);
    let payload_len = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize;
    if payload_len > MAX_APO_STATE_BYTES {
        return Err(ApoStateError::PayloadTooLarge { size: payload_len });
    }
    let expected_crc = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    let end = APO_HEADER_LEN
        .checked_add(payload_len)
        .ok_or(ApoStateError::PayloadTooLarge { size: payload_len })?;
    let payload = bytes
        .get(APO_HEADER_LEN..end)
        .ok_or(ApoStateError::Incomplete)?;

    let actual_crc = crc32_ieee(payload);
    if actual_crc != expected_crc {
        return Err(ApoStateError::ChecksumMismatch {
            expected: expected_crc,
            actual: actual_crc,
        });
    }

    let mut snapshot: ApoStateSnapshot = serde_json::from_slice(payload)?;
    snapshot.generation = header_gen;
    Ok(snapshot)
}

/// Pure-Rust IEEE 802.3 CRC-32 (zero external dependencies, `#![forbid(unsafe_code)]`).
fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_and_event_frame_roundtrip_and_stream_advance() {
        let cmd1 = UiCommand::SetDenoiserMode {
            mode: DenoiserMode::Rnnoise,
        };
        let cmd2 = UiCommand::SetMicBypass { bypass: true };
        let mut stream = encode_frame(&cmd1).expect("encode 1");
        let second = encode_frame(&cmd2).expect("encode 2");
        stream.extend_from_slice(&second);

        let (dec1, used1): (UiCommand, usize) = decode_frame_with_len(&stream).expect("decode 1");
        assert_eq!(dec1, cmd1);
        let (dec2, used2): (UiCommand, usize) =
            decode_frame_with_len(&stream[used1..]).expect("decode 2");
        assert_eq!(dec2, cmd2);
        assert_eq!(used1 + used2, stream.len());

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

    #[test]
    fn per_user_named_pipe_path_sanitizes_sid() {
        assert_eq!(
            named_pipe_path_for_user("S-1-5-21-123456-7890"),
            r"\\.\pipe\klear-daemon-v1-S-1-5-21-123456-7890"
        );
        assert_eq!(
            named_pipe_path_for_user(r"..\evil/sid"),
            r"\\.\pipe\klear-daemon-v1-evilsid"
        );
    }

    #[test]
    fn apo_state_envelope_roundtrips_and_detects_corruption() {
        let state = ApoStateSnapshot {
            generation: 42,
            denoiser_mode: DenoiserMode::Rnnoise,
            mic: MicChainConfig::default(),
            output: OutputChainConfig::default(),
        };
        let mut bytes = encode_apo_state(&state).expect("encode APO state");
        let decoded = decode_apo_state(&bytes).expect("decode APO state");
        assert_eq!(decoded, state);

        // Flip one payload bit to verify CRC-32 tamper/torn-write detection
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        assert!(matches!(
            decode_apo_state(&bytes),
            Err(ApoStateError::ChecksumMismatch { .. })
        ));
    }
}
