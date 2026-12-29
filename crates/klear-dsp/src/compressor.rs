//! Soft-knee feed-forward vocal dynamics compressor.

use serde::{Deserialize, Serialize};

use crate::math::{db_to_linear, linear_to_db, sanitize_sample, time_constant_coeff};

/// Parameters for [`Compressor`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CompressorParams {
    /// Whether compression is active.
    pub enabled: bool,
    /// Compression threshold in dBFS (e.g., `-18.0`).
    pub threshold_db: f32,
    /// Compression ratio `>= 1.0` (e.g., `3.0` for 3:1).
    pub ratio: f32,
    /// Soft-knee width in dB (`0.0` = hard knee, e.g., `6.0`).
    pub knee_db: f32,
    /// Attack time in milliseconds (e.g., `8.0`).
    pub attack_ms: f32,
    /// Release time in milliseconds (e.g., `100.0`).
    pub release_ms: f32,
    /// Post-compression makeup gain in dB (e.g., `3.0`).
    pub makeup_gain_db: f32,
}

impl Default for CompressorParams {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold_db: -18.0,
            ratio: 3.0,
            knee_db: 6.0,
            attack_ms: 8.0,
            release_ms: 100.0,
            makeup_gain_db: 2.0,
        }
    }
}

/// Real-time soft-knee dynamics compressor.
#[derive(Debug, Clone)]
pub struct Compressor {
    params: CompressorParams,
    sample_rate: f32,
    env_db: f32,
    gain_reduction_db: f32,
    attack_coeff: f32,
    release_coeff: f32,
    makeup_lin: f32,
}

impl Compressor {
    /// Creates a new compressor at `sample_rate`.
    #[must_use]
    pub fn new(sample_rate: f32, params: CompressorParams) -> Self {
        let mut comp = Self {
            params,
            sample_rate,
            env_db: -120.0,
            gain_reduction_db: 0.0,
            attack_coeff: 0.0,
            release_coeff: 0.0,
            makeup_lin: 1.0,
        };
        comp.recompute();
        comp
    }

    /// Updates compressor parameters.
    pub fn set_params(&mut self, params: CompressorParams) {
        self.params = params;
        self.recompute();
    }

    /// Updates sample rate and time constants.
    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sample_rate = sample_rate;
        self.recompute();
    }

    /// Resets envelope state.
    pub fn reset(&mut self) {
        self.env_db = -120.0;
        self.gain_reduction_db = 0.0;
    }

    /// Current gain reduction in dB (`<= 0.0`).
    #[inline]
    #[must_use]
    pub const fn gain_reduction_db(&self) -> f32 {
        self.gain_reduction_db
    }

    /// Processes a single sample.
    #[inline]
    pub fn process_sample(&mut self, sample: f32) -> f32 {
        let x = sanitize_sample(sample);
        if !self.params.enabled {
            self.gain_reduction_db = 0.0;
            return x;
        }

        let input_db = linear_to_db(x);
        let coeff = if input_db > self.env_db {
            self.attack_coeff
        } else {
            self.release_coeff
        };
        self.env_db = input_db + coeff * (self.env_db - input_db);

        let gr_db = self.compute_gain_reduction_db(self.env_db);
        self.gain_reduction_db = gr_db;

        let gain = db_to_linear(gr_db) * self.makeup_lin;
        sanitize_sample(x * gain)
    }

    /// Processes a slice of samples in place.
    #[inline]
    pub fn process_block(&mut self, samples: &mut [f32]) {
        if !self.params.enabled {
            self.gain_reduction_db = 0.0;
            return;
        }
        for sample in samples.iter_mut() {
            *sample = self.process_sample(*sample);
        }
    }

    #[inline]
    fn compute_gain_reduction_db(&self, level_db: f32) -> f32 {
        let threshold = self.params.threshold_db.clamp(-60.0, 0.0);
        let ratio = self.params.ratio.clamp(1.0, 20.0);
        let knee = self.params.knee_db.clamp(0.0, 24.0);
        let half_knee = knee * 0.5;
        let overshoot = level_db - threshold;

        let output_db = if knee > 0.0 && overshoot > -half_knee && overshoot < half_knee {
            let delta = overshoot + half_knee;
            level_db + ((1.0 / ratio) - 1.0) * (delta * delta) / (2.0 * knee)
        } else if overshoot >= half_knee {
            threshold + overshoot / ratio
        } else {
            level_db
        };

        (output_db - level_db).min(0.0)
    }

    fn recompute(&mut self) {
        let sr = self.sample_rate.max(8_000.0);
        self.attack_coeff = time_constant_coeff(self.params.attack_ms.clamp(0.2, 200.0), sr);
        self.release_coeff = time_constant_coeff(self.params.release_ms.clamp(5.0, 2000.0), sr);
        self.makeup_lin = db_to_linear(self.params.makeup_gain_db.clamp(-12.0, 24.0));
    }
}
