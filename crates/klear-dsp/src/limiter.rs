//! Zero-latency brickwall limiter preventing digital clipping on mic and output chains.

use serde::{Deserialize, Serialize};

use crate::math::{db_to_linear, linear_to_db, safe_clamp, sanitize_sample, time_constant_coeff};

/// Parameters for [`BrickwallLimiter`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LimiterParams {
    /// Whether the limiter is active.
    pub enabled: bool,
    /// Hard output ceiling in dBFS (e.g., `-1.0` for mic, `-0.3` for headphones).
    pub ceiling_db: f32,
    /// Release time in milliseconds (e.g., `60.0`).
    pub release_ms: f32,
}

impl LimiterParams {
    /// Default microphone brickwall ceiling (`-1.0 dBFS`).
    #[must_use]
    pub const fn mic_default() -> Self {
        Self {
            enabled: true,
            ceiling_db: -1.0,
            release_ms: 60.0,
        }
    }

    /// Default headphone/output limiter ceiling (`-0.3 dBFS`).
    #[must_use]
    pub const fn output_default() -> Self {
        Self {
            enabled: true,
            ceiling_db: -0.3,
            release_ms: 80.0,
        }
    }
}

/// Real-time peak brickwall limiter (mono or linked stereo).
#[derive(Debug, Clone)]
pub struct BrickwallLimiter {
    params: LimiterParams,
    sample_rate: f32,
    ceiling_lin: f32,
    gain: f32,
    release_coeff: f32,
}

impl BrickwallLimiter {
    /// Creates a new limiter at `sample_rate`.
    #[must_use]
    pub fn new(sample_rate: f32, params: LimiterParams) -> Self {
        let mut lim = Self {
            params,
            sample_rate: safe_clamp(sample_rate, 8_000.0, 384_000.0, 48_000.0),
            ceiling_lin: 1.0,
            gain: 1.0,
            release_coeff: 0.0,
        };
        lim.recompute();
        lim
    }

    /// Updates limiter parameters.
    pub fn set_params(&mut self, params: LimiterParams) {
        self.params = params;
        self.recompute();
    }

    /// Updates sample rate.
    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sample_rate = safe_clamp(sample_rate, 8_000.0, 384_000.0, 48_000.0);
        self.recompute();
    }

    /// Resets gain state to unity.
    pub fn reset(&mut self) {
        self.gain = 1.0;
    }

    /// Current gain reduction in dB (`<= 0.0`).
    #[inline]
    #[must_use]
    pub fn gain_reduction_db(&self) -> f32 {
        if !self.params.enabled && (self.gain - 1.0).abs() < 1.0e-5 {
            return 0.0;
        }
        linear_to_db(self.gain).min(0.0)
    }

    /// Returns the linear output ceiling.
    #[inline]
    #[must_use]
    pub const fn ceiling_linear(&self) -> f32 {
        self.ceiling_lin
    }

    /// Processes a single mono sample, strictly honoring the ceiling when enabled.
    #[inline]
    pub fn process_sample(&mut self, sample: f32) -> f32 {
        let x = sanitize_sample(sample);
        if !self.params.enabled {
            let gain = self.release_toward_unity();
            return sanitize_sample(x * gain);
        }

        let gain = self.step_gain(x.abs());
        (x * gain).clamp(-self.ceiling_lin, self.ceiling_lin)
    }

    /// Processes a stereo sample pair with linked gain reduction to preserve stereo imaging.
    #[inline]
    pub fn process_stereo_sample(&mut self, left: f32, right: f32) -> (f32, f32) {
        let l = sanitize_sample(left);
        let r = sanitize_sample(right);
        if !self.params.enabled {
            let gain = self.release_toward_unity();
            return (sanitize_sample(l * gain), sanitize_sample(r * gain));
        }

        let peak = l.abs().max(r.abs());
        let gain = self.step_gain(peak);
        (
            (l * gain).clamp(-self.ceiling_lin, self.ceiling_lin),
            (r * gain).clamp(-self.ceiling_lin, self.ceiling_lin),
        )
    }

    /// Processes a mono slice in place.
    #[inline]
    pub fn process_block(&mut self, samples: &mut [f32]) {
        if !self.params.enabled && (self.gain - 1.0).abs() < 1.0e-6 {
            self.gain = 1.0;
            for sample in samples.iter_mut() {
                *sample = sanitize_sample(*sample);
            }
            return;
        }
        for sample in samples.iter_mut() {
            *sample = self.process_sample(*sample);
        }
    }

    #[inline]
    fn release_toward_unity(&mut self) -> f32 {
        if (self.gain - 1.0).abs() < 1.0e-6 {
            self.gain = 1.0;
        } else {
            self.gain = 1.0 + self.release_coeff * (self.gain - 1.0);
        }
        self.gain
    }

    #[inline]
    fn step_gain(&mut self, peak: f32) -> f32 {
        let required_gain = if peak > self.ceiling_lin && peak > 0.0 {
            self.ceiling_lin / peak
        } else {
            1.0
        };

        if required_gain < self.gain {
            // Instant attack for true brickwall protection
            self.gain = required_gain;
        } else {
            self.gain = 1.0 + self.release_coeff * (self.gain - 1.0);
            if self.gain > required_gain {
                self.gain = required_gain;
            }
        }
        self.gain
    }

    fn recompute(&mut self) {
        let sr = safe_clamp(self.sample_rate, 8_000.0, 384_000.0, 48_000.0);
        let ceiling_db = safe_clamp(self.params.ceiling_db, -24.0, 0.0, -1.0);
        let release_ms = safe_clamp(self.params.release_ms, 5.0, 1_000.0, 60.0);
        self.ceiling_lin = db_to_linear(ceiling_db);
        self.release_coeff = time_constant_coeff(release_ms, sr);
    }
}
