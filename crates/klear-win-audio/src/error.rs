//! Error types for `klear-win-audio`.

use thiserror::Error;

/// Errors returned by Windows audio device, mixer, and real-time engine operations.
#[derive(Debug, Error)]
pub enum WinAudioError {
    /// Operation requires Windows 10 (20H2+) or Windows 11.
    #[error("WASAPI audio operations are only supported on Windows")]
    UnsupportedPlatform,

    /// Requested input or output audio endpoint was not found.
    #[error("audio device '{device_id}' not found")]
    DeviceNotFound { device_id: String },

    /// Requested per-application mixer session group was not found.
    #[error("audio session '{session_id}' not found")]
    SessionNotFound { session_id: String },

    /// Caller passed an invalid configuration or parameter.
    #[error("invalid audio configuration: {reason}")]
    InvalidConfig { reason: String },

    /// Failed to initialize COM on the current thread.
    #[error("failed to initialize Windows COM: {message}")]
    ComInit { message: String },

    /// Underlying Win32 / COM / WASAPI call returned a failure `HRESULT`.
    #[error("Windows audio error in {context} (0x{code:08x}): {message}")]
    Os {
        context: &'static str,
        code: u32,
        message: String,
    },

    /// Real-time engine failed to start or encountered an unrecoverable thread error.
    #[error("audio engine error: {message}")]
    Engine { message: String },
}

/// Convenience result alias for `klear-win-audio`.
pub type Result<T> = std::result::Result<T, WinAudioError>;
