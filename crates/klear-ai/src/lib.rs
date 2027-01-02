//! Modular CPU-only real-time AI noise suppression backends for Klear.
//!
//! * **Built-in default:** [`RnnoiseDenoiser`] via `nnnoiseless` (pure Rust, BSD-3-Clause,
//!   < 1 MB binary footprint, 10 ms frame size at 48 kHz).
//! * **Optional on-demand (Phase 4):** `DeepFilterNet3` downloaded by the user into
//!   `%ProgramData%\Klear\models\` (read-only ACL for `LOCAL SERVICE` so Phase 5 `klear_apo.dll`
//!   in Session 0 `audiodg.exe` can load verified weights) with mandatory SHA-256 verification.

#![forbid(unsafe_code)]

use std::fmt;
use std::path::PathBuf;

use klear_dsp::sanitize_sample;
use nnnoiseless::DenoiseState;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Canonical 48 kHz sample rate required by `RNNoise` and `DeepFilterNet3`.
pub const AI_SAMPLE_RATE: u32 = 48_000;

/// Canonical 10 ms frame size at 48 kHz (`480` samples).
pub const AI_FRAME_SIZE: usize = 480;

/// Scaling factor between normalized `[-1.0, 1.0]` audio and `RNNoise`'s `i16`-range float input.
const RNNOISE_SCALE: f32 = 32_768.0;
const RNNOISE_INV_SCALE: f32 = 1.0 / RNNOISE_SCALE;

/// Sub-24-bit silence floor (`-180 dBFS`) below which samples are zeroed before `nnnoiseless`
/// so upstream IIR anti-denormal offsets (`~1e-18`) cannot trigger x86 subnormal slowdowns
/// inside `nnnoiseless`'s FFT/pitch/GRU pipelines on muted or silent microphones.
const RNNOISE_SILENCE_FLOOR: f32 = 1.0e-9;

/// Relative directory under `%ProgramData%` storing user-downloaded AI models
/// (readable by `LOCAL SERVICE` for Phase 5 Session 0 APO access).
pub const MODELS_REL_DIR: &str = r"Klear\models";

/// Selectable noise suppression mode exposed to the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiserMode {
    /// No AI noise suppression (zero latency, zero CPU).
    Bypass,
    /// Built-in `RNNoise` (`nnnoiseless`, ~0.3–1% CPU, 10 ms frame).
    #[default]
    Rnnoise,
    /// On-demand `DeepFilterNet3` (Phase 4 backend, ~1–3% CPU, 0% GPU).
    DeepFilter3,
}

/// Errors produced when configuring or loading optional AI models.
#[derive(Debug, Error)]
pub enum AiError {
    /// Requested backend requires an on-demand model that is not yet downloaded.
    #[error("AI model '{model}' is not installed yet")]
    ModelNotInstalled { model: &'static str },
    /// Downloaded model failed SHA-256 integrity verification.
    #[error("checksum mismatch for '{model}': expected {expected}, got {actual}")]
    ChecksumMismatch {
        model: &'static str,
        expected: String,
        actual: String,
    },
}

/// On-demand model installation status reported to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelStatus {
    /// Model has not been downloaded yet.
    NotInstalled,
    /// Model is currently downloading (`0..=100`).
    Downloading { progress_pct: u8 },
    /// Model is installed on disk and verified.
    Ready { path: PathBuf },
    /// Model file exists but failed SHA-256 verification.
    Corrupted,
}

/// Upstream metadata for on-demand `DeepFilterNet3` model download (Phase 4).
///
/// Weights are NEVER bundled in Git or installers; they are fetched on user request
/// into `%ProgramData%\Klear\models\` and verified against the pinned SHA-256 digest
/// both on download and before loading inside the Phase 5 Session 0 APO.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelManifest {
    /// Human-readable model identifier.
    pub id: &'static str,
    /// Pinned upstream download URL.
    pub url: &'static str,
    /// Expected lowercase hex SHA-256 digest of the archive.
    pub sha256: &'static str,
    /// Approximate download size in bytes.
    pub approx_bytes: u64,
    /// Upstream repository and license notice displayed in the UI.
    pub attribution: &'static str,
}

/// Pinned `DeepFilterNet3` upstream metadata (Phase 4 downloader target).
pub const DEEPFILTERNET3_MANIFEST: ModelManifest = ModelManifest {
    id: "deepfilternet3-onnx",
    url: "https://github.com/Rikorose/DeepFilterNet/releases",
    sha256: "pending-phase4-pin",
    approx_bytes: 12_500_000,
    attribution: "DeepFilterNet3 by Hendrik Schroter (Rikorose/DeepFilterNet, MIT/Apache-2.0 code; verify upstream checkpoint terms for commercial redistribution).",
};

/// Real-time audio noise suppressor contract.
///
/// Implementations MUST NOT allocate heap memory or block inside [`Denoiser::process_frame`].
pub trait Denoiser: Send {
    /// Human-readable backend name.
    fn name(&self) -> &'static str;

    /// Expected sample rate in Hz (typically `48_000`).
    fn sample_rate(&self) -> u32 {
        AI_SAMPLE_RATE
    }

    /// Required frame length in samples (typically `480` = 10 ms at 48 kHz).
    fn frame_size(&self) -> usize {
        AI_FRAME_SIZE
    }

    /// Algorithmic latency in samples introduced by this denoiser.
    fn latency_samples(&self) -> usize;

    /// Resets internal recurrent state.
    ///
    /// Note: Full recurrent state re-initialization is intended for stream setup / control
    /// threads (off the real-time audio hot path).
    fn reset(&mut self);

    /// Processes exactly `self.frame_size()` mono samples in place (`[-1.0, 1.0]`).
    ///
    /// Returns the estimated Voice Activity Detection (VAD) probability in `[0.0, 1.0]`.
    fn process_frame(&mut self, frame: &mut [f32]) -> f32;
}

/// Zero-overhead pass-through denoiser.
#[derive(Debug, Default, Clone, Copy)]
pub struct BypassDenoiser;

impl Denoiser for BypassDenoiser {
    fn name(&self) -> &'static str {
        "Bypass"
    }

    fn latency_samples(&self) -> usize {
        0
    }

    fn reset(&mut self) {}

    #[inline]
    fn process_frame(&mut self, frame: &mut [f32]) -> f32 {
        for s in frame.iter_mut() {
            *s = sanitize_sample(*s);
        }
        1.0
    }
}

/// Pure-Rust real-time `RNNoise` denoiser (`nnnoiseless`) with pre-allocated scratch buffers
/// and eager off-RT planner warmup.
pub struct RnnoiseDenoiser {
    state: Box<DenoiseState<'static>>,
    input_scratch: [f32; AI_FRAME_SIZE],
    output_scratch: [f32; AI_FRAME_SIZE],
}

impl fmt::Debug for RnnoiseDenoiser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RnnoiseDenoiser")
            .field("frame_size", &AI_FRAME_SIZE)
            .field("sample_rate", &AI_SAMPLE_RATE)
            .finish_non_exhaustive()
    }
}

impl Default for RnnoiseDenoiser {
    fn default() -> Self {
        Self::new()
    }
}

impl RnnoiseDenoiser {
    /// Allocates `RNNoise` state and scratch buffers once (off the real-time thread) and warms up
    /// lazy internal FFT/DCT tables so the very first [`Denoiser::process_frame`] call allocates zero bytes.
    #[must_use]
    pub fn new() -> Self {
        // Warm up nnnoiseless global DCT/window tables & FFT planners off the real-time thread
        // using a non-silent probe frame (exact silence skips RNN/DCT paths inside nnnoiseless),
        // then start from a pristine DenoiseState.
        let mut warmup = DenoiseState::new();
        let probe_in = [1.0_f32; AI_FRAME_SIZE];
        let mut probe_out = [0.0_f32; AI_FRAME_SIZE];
        let _ = warmup.process_frame(&mut probe_out, &probe_in);

        Self {
            state: DenoiseState::new(),
            input_scratch: [0.0; AI_FRAME_SIZE],
            output_scratch: [0.0; AI_FRAME_SIZE],
        }
    }
}

impl Denoiser for RnnoiseDenoiser {
    fn name(&self) -> &'static str {
        "RNNoise (nnnoiseless)"
    }

    fn latency_samples(&self) -> usize {
        AI_FRAME_SIZE
    }

    fn reset(&mut self) {
        self.state = DenoiseState::new();
        self.input_scratch.fill(0.0);
        self.output_scratch.fill(0.0);
    }

    #[inline]
    fn process_frame(&mut self, frame: &mut [f32]) -> f32 {
        if frame.len() != AI_FRAME_SIZE {
            for s in frame.iter_mut() {
                *s = sanitize_sample(*s);
            }
            return 1.0;
        }

        for (dst, &src) in self.input_scratch.iter_mut().zip(frame.iter()) {
            let clean = sanitize_sample(src);
            *dst = if clean.abs() < RNNOISE_SILENCE_FLOOR {
                0.0
            } else {
                (clean * RNNOISE_SCALE).clamp(-32_768.0, 32_767.0)
            };
        }

        let vad = self
            .state
            .process_frame(&mut self.output_scratch, &self.input_scratch);

        for (dst, &src) in frame.iter_mut().zip(self.output_scratch.iter()) {
            *dst = sanitize_sample(src * RNNOISE_INV_SCALE).clamp(-1.0, 1.0);
        }

        if vad.is_finite() {
            vad.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

/// Real-time denoiser engine that adapts arbitrary host block sizes to fixed 480-sample AI frames
/// without allocating on the audio thread.
#[derive(Debug)]
pub struct DenoiserEngine {
    requested_mode: DenoiserMode,
    rnnoise: RnnoiseDenoiser,
    last_vad: f32,
    in_buf: [f32; AI_FRAME_SIZE],
    out_buf: [f32; AI_FRAME_SIZE],
    in_len: usize,
    out_pos: usize,
    /// Smooth 10 ms fade-in counter (`0..AI_FRAME_SIZE`) triggered on `Bypass -> Active` switches
    /// to avoid clicks without reallocating recurrent state on the real-time thread.
    fade_in_pos: usize,
}

impl Default for DenoiserEngine {
    fn default() -> Self {
        Self::new(DenoiserMode::Rnnoise)
    }
}

impl DenoiserEngine {
    /// Creates a pre-allocated denoiser engine configured for `mode`.
    #[must_use]
    pub fn new(mode: DenoiserMode) -> Self {
        Self {
            requested_mode: mode,
            rnnoise: RnnoiseDenoiser::new(),
            last_vad: 0.0,
            in_buf: [0.0; AI_FRAME_SIZE],
            out_buf: [0.0; AI_FRAME_SIZE],
            in_len: 0,
            out_pos: AI_FRAME_SIZE,
            fade_in_pos: AI_FRAME_SIZE,
        }
    }

    /// Switches the active denoiser mode on the real-time thread without allocating.
    ///
    /// Note: `DenoiserMode::DeepFilter3` falls back to [`DenoiserMode::Rnnoise`] until Phase 4
    /// weights are loaded (inspect [`Self::effective_mode`] or [`Self::is_fallback_active`]).
    pub fn set_mode(&mut self, mode: DenoiserMode) {
        if self.requested_mode != mode {
            let was_bypass = matches!(self.requested_mode, DenoiserMode::Bypass);
            self.requested_mode = mode;
            self.flush_buffers();
            if was_bypass && !matches!(mode, DenoiserMode::Bypass) {
                self.fade_in_pos = 0;
            }
        }
    }

    /// Clears internal frame staging buffers without allocating (real-time safe).
    pub fn flush_buffers(&mut self) {
        self.in_buf.fill(0.0);
        self.out_buf.fill(0.0);
        self.in_len = 0;
        self.out_pos = AI_FRAME_SIZE;
    }

    /// Returns the user-requested denoiser mode.
    #[inline]
    #[must_use]
    pub const fn mode(&self) -> DenoiserMode {
        self.requested_mode
    }

    /// Returns the mode actually running right now (reports [`DenoiserMode::Rnnoise`] when
    /// [`DenoiserMode::DeepFilter3`] is requested before Phase 4 weights are installed).
    #[inline]
    #[must_use]
    pub const fn effective_mode(&self) -> DenoiserMode {
        match self.requested_mode {
            DenoiserMode::Bypass => DenoiserMode::Bypass,
            DenoiserMode::Rnnoise | DenoiserMode::DeepFilter3 => DenoiserMode::Rnnoise,
        }
    }

    /// Returns `true` if the requested backend is currently falling back to `RNNoise`.
    #[inline]
    #[must_use]
    pub const fn is_fallback_active(&self) -> bool {
        matches!(self.requested_mode, DenoiserMode::DeepFilter3)
    }

    /// Returns the most recent Voice Activity Detection probability (`[0.0, 1.0]`).
    #[inline]
    #[must_use]
    pub const fn last_vad(&self) -> f32 {
        self.last_vad
    }

    /// Processes an arbitrary-length 48 kHz mono slice in place (zero allocations).
    ///
    /// Fast path: when `samples.len()` is a multiple of `480` and staging buffers are aligned
    /// (the standard 10 ms Windows WASAPI/APO case), frames are processed directly in place.
    #[inline]
    pub fn process_block(&mut self, samples: &mut [f32]) -> f32 {
        if matches!(self.effective_mode(), DenoiserMode::Bypass) {
            for s in samples.iter_mut() {
                *s = sanitize_sample(*s);
            }
            self.last_vad = 1.0;
            return 1.0;
        }

        // Zero-copy fast path for 480-sample aligned blocks (10 ms @ 48 kHz)
        if self.in_len == 0 && self.out_pos == AI_FRAME_SIZE && samples.len() % AI_FRAME_SIZE == 0 {
            for chunk in samples.chunks_exact_mut(AI_FRAME_SIZE) {
                self.last_vad = self.rnnoise.process_frame(chunk);
                self.apply_fade_in(chunk);
            }
            return self.last_vad;
        }

        // General path for non-480-aligned host buffers (e.g. 256 or 512 samples)
        for sample in samples.iter_mut() {
            let input_sample = sanitize_sample(*sample);

            let out_sample = if let Some(&s) = self.out_buf.get(self.out_pos) {
                self.out_pos += 1;
                s
            } else {
                0.0
            };

            if let Some(slot) = self.in_buf.get_mut(self.in_len) {
                *slot = input_sample;
                self.in_len += 1;
            }

            if self.in_len == AI_FRAME_SIZE {
                self.out_buf.copy_from_slice(&self.in_buf);
                self.last_vad = self.rnnoise.process_frame(&mut self.out_buf);
                self.in_len = 0;
                self.out_pos = 0;
            }

            let final_sample = if self.fade_in_pos < AI_FRAME_SIZE {
                let gain = self.fade_in_pos as f32 / AI_FRAME_SIZE as f32;
                self.fade_in_pos += 1;
                sanitize_sample(out_sample * gain)
            } else {
                out_sample
            };

            *sample = final_sample;
        }

        self.last_vad
    }

    /// Processes a final short tail slice (`< 480` samples) for offline WAV processing by
    /// zero-padding to one full 480-sample frame so trailing speech is never discarded.
    pub fn process_final_tail(&mut self, tail: &mut [f32]) -> f32 {
        if tail.is_empty() || matches!(self.effective_mode(), DenoiserMode::Bypass) {
            for s in tail.iter_mut() {
                *s = sanitize_sample(*s);
            }
            return 1.0;
        }
        if tail.len() >= AI_FRAME_SIZE {
            return self.process_block(tail);
        }

        let mut padded = [0.0_f32; AI_FRAME_SIZE];
        for (dst, &src) in padded.iter_mut().zip(tail.iter()) {
            *dst = sanitize_sample(src);
        }
        let vad = self.rnnoise.process_frame(&mut padded);
        self.last_vad = vad;
        for (dst, &src) in tail.iter_mut().zip(padded.iter()) {
            *dst = src;
        }
        vad
    }

    #[inline]
    fn apply_fade_in(&mut self, chunk: &mut [f32]) {
        if self.fade_in_pos >= AI_FRAME_SIZE {
            return;
        }
        for sample in chunk.iter_mut() {
            if self.fade_in_pos >= AI_FRAME_SIZE {
                break;
            }
            let gain = self.fade_in_pos as f32 / AI_FRAME_SIZE as f32;
            self.fade_in_pos += 1;
            *sample = sanitize_sample(*sample * gain);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use klear_dsp::PeakMeter;

    #[test]
    fn rnnoise_attenuates_stationary_noise_and_produces_finite_output() {
        let mut engine = DenoiserEngine::new(DenoiserMode::Rnnoise);
        let mut lcg: u32 = 0x1234_5678;

        // Feed 1.5 seconds of low-level stationary white noise (48 kHz)
        let mut total_in_rms = 0.0_f32;
        let mut total_out_rms = 0.0_f32;
        let mut frame = [0.0_f32; AI_FRAME_SIZE];

        for i in 0..150 {
            for s in &mut frame {
                lcg = lcg.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let norm = ((lcg >> 8) as f32 / 16_777_216.0) * 2.0 - 1.0;
                *s = norm * 0.03;
            }
            let in_m = PeakMeter::measure(&frame);
            let vad = engine.process_block(&mut frame);
            let out_m = PeakMeter::measure(&frame);

            assert!((0.0..=1.0).contains(&vad));
            for &s in &frame {
                assert!(s.is_finite());
            }

            // Measure after warm-up frames
            if i >= 50 {
                total_in_rms += in_m.rms_db;
                total_out_rms += out_m.rms_db;
            }
        }

        let avg_in = total_in_rms / 100.0;
        let avg_out = total_out_rms / 100.0;
        assert!(
            avg_out < avg_in - 6.0,
            "expected RNNoise to reduce stationary noise by > 6 dB (in={avg_in:.1} dB, out={avg_out:.1} dB)"
        );
    }

    #[test]
    fn arbitrary_block_sizes_and_fallback_reporting_work_cleanly() {
        let mut engine = DenoiserEngine::new(DenoiserMode::DeepFilter3);
        assert!(engine.is_fallback_active());
        assert_eq!(engine.effective_mode(), DenoiserMode::Rnnoise);

        let mut buf = [0.05_f32; 256];
        for _ in 0..20 {
            let vad = engine.process_block(&mut buf);
            assert!((0.0..=1.0).contains(&vad));
            assert!(buf.iter().all(|s| s.is_finite()));
        }

        let mut tail = [0.1_f32; 123];
        let vad = engine.process_final_tail(&mut tail);
        assert!((0.0..=1.0).contains(&vad));
        assert!(tail.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn sub_silence_floor_anti_denormal_offsets_flush_to_zero() {
        let mut rnnoise = RnnoiseDenoiser::new();
        let mut frame = [1.0e-18_f32; AI_FRAME_SIZE];
        let vad = rnnoise.process_frame(&mut frame);
        assert!((0.0..=1.0).contains(&vad));
        assert!(frame.iter().all(|&s| s == 0.0));
    }
}
