//! Configuration and state types for `klear-win-audio`.

use klear_ai::DenoiserMode;
use klear_dsp::MicChainConfig;
use klear_ipc::AudioDeviceInfo;
use serde::{Deserialize, Serialize};

/// Windows audio endpoint roles updated when switching the default input or output device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioRoleScope {
    /// Updates `eConsole`, `eMultimedia`, and `eCommunications` (matches EarTrumpet/SoundSwitch).
    #[default]
    All,
    /// Updates `eConsole` and `eMultimedia` only (leaves Windows default communications unchanged).
    MultimediaOnly,
    /// Updates `eCommunications` only (Discord/Teams/voice chat default).
    CommunicationsOnly,
}

/// Channel extraction strategy for multi-channel or XLR audio interfaces.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputChannelMode {
    /// Downmixes all input channels evenly to mono.
    #[default]
    MonoMix,
    /// Captures only channel 0 (Left — common for single-mic XLR interfaces like Focusrite Scarlett).
    LeftOnly,
    /// Captures only channel 1 (Right, falls back to channel 0 on mono devices).
    RightOnly,
}

/// Signal tapped for live headphone sidetone monitoring (A/B voice preview).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidetoneSource {
    /// Monitors the fully processed microphone chain (HPF + AI denoiser + gate + EQ + comp + limiter).
    #[default]
    Processed,
    /// Monitors the raw, unprocessed microphone capture for instant A/B comparison.
    Raw,
}

/// Real-time microphone engine parameters updated lock-free via triple buffer (zero heap allocations).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveMicParams {
    /// Complete microphone DSP chain configuration.
    pub mic: MicChainConfig,
    /// Active AI noise suppression backend.
    pub denoiser_mode: DenoiserMode,
    /// Channel extraction mode for stereo/XLR capture devices.
    pub input_channel_mode: InputChannelMode,
    /// Whether live headphone sidetone monitoring is currently audible.
    pub sidetone_enabled: bool,
    /// Whether sidetone plays the processed or raw signal (A/B preview).
    pub sidetone_source: SidetoneSource,
    /// Monitoring gain trim applied only to sidetone playback in dB (`-30.0..=12.0`).
    pub sidetone_gain_db: f32,
}

impl Default for LiveMicParams {
    fn default() -> Self {
        Self {
            mic: MicChainConfig::default(),
            denoiser_mode: DenoiserMode::Rnnoise,
            input_channel_mode: InputChannelMode::MonoMix,
            sidetone_enabled: false,
            sidetone_source: SidetoneSource::Processed,
            sidetone_gain_db: 0.0,
        }
    }
}

/// Startup configuration for [`crate::MicEngine`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MicEngineConfig {
    /// Input microphone endpoint ID, or `None` to follow the Windows default capture device.
    pub input_device_id: Option<String>,
    /// Optional primary output sink (typically a virtual cable such as `CABLE Input`).
    /// When `None`, the engine runs in sidetone-only mode.
    pub virtual_cable_device_id: Option<String>,
    /// Sidetone monitoring output endpoint ID, or `None` to follow the Windows default render device.
    pub sidetone_device_id: Option<String>,
    /// Initial DSP, AI denoiser, and sidetone parameters.
    pub initial_params: LiveMicParams,
}

/// Lifecycle state of the real-time WASAPI microphone engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineStatus {
    /// Engine is stopped and holds no audio streams.
    Stopped,
    /// Capture and configured output streams are running normally.
    Running,
    /// An endpoint was invalidated or switched; supervisor is automatically reconnecting.
    Reconnecting { reason: String },
    /// Engine encountered a persistent error and stopped.
    Faulted { reason: String },
}

/// Recognized virtual audio cable family for v0.1 fallback routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VirtualCableKind {
    /// VB-Audio Virtual Cable / Hi-Fi Cable (`CABLE Input`).
    VbCable,
    /// VB-Audio `VoiceMeeter` virtual inputs.
    VoiceMeeter,
    /// Muzychenko Virtual Audio Cable (`Line 1 (Virtual Audio Cable)`).
    VirtualAudioCable,
    /// Other virtual cable driver matched generically.
    GenericVirtual,
}

/// Candidate virtual cable render endpoint detected on the system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualCableMatch {
    /// Endpoint details ready for display in device pickers.
    pub device: AudioDeviceInfo,
    /// Matched virtual cable family.
    pub kind: VirtualCableKind,
}
