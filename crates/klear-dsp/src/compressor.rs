//! Soft-knee feed-forward vocal dynamics compressor with linear peak envelope detection
//! and smoothed makeup / bypass transitions.

use serde::{Deserialize, Serialize};

use crate::math::{
    SmoothedParam, db_to_linear, linear_to_db, safe_clamp, sanitize_sample, time_constant_coeff,
};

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
///
/// Tracks the signal envelope in the linear domain (eliminating zero-crossing dips and avoiding
/// per-sample `log10`/`powf` calls whenever the signal is below the soft-knee threshold).
#[derive(Debug, Clone)]
pub struct Compressor {
    params: CompressorParams,
    sample_rate: f32,
    env_lin: f32,
    gain_reduction_db: f32,
    threshold_db: f32,
    ratio: f32,
    knee_db: f32,
    knee_start_lin: f32,
    attack_coeff: f32,
    release_coeff: f32,
    makeup_smoother: SmoothedParam,
}

impl Compressor {
    /// Creates a new compressor at `sample_rate`.
    #[must_use]
    pub fn new(sample_rate: f32, params: CompressorParams) -> Self {
        let safe_sr = safe_clamp(sample_rate, 8_000.0, 384_000.0, 48_000.0);
        let initial_makeup = if params.enabled {
            db_to_linear(safe_clamp(params.makeup_gain_db, -12.0, 24.0, 0.0))
        } else {
            1.0
        };
        let mut comp = Self {
            params,
            sample_rate: safe_sr,
            env_lin: 0.0,
            gain_reduction_db: 0.0,
            threshold_db: -18.0,
            ratio: 3.0,
            knee_db: 6.0,
            knee_start_lin: 0.0,
            attack_coeff: 0.0,
            release_coeff: 0.0,
            makeup_smoother: SmoothedParam::new(initial_makeup, 8.0, safe_sr),
        };
        comp.recompute();
        comp
    }

    /// Updates compressor parameters smoothly without allocating.
    pub fn set_params(&mut self, params: CompressorParams) {
        self.params = params;
        self.recompute();
    }

    /// Updates sample rate and time constants.
    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sample_rate = safe_clamp(sample_rate, 8_000.0, 384_000.0, 48_000.0);
        self.makeup_smoother.set_sample_rate(8.0, self.sample_rate);
        self.recompute();
    }

    /// Resets envelope state.
    pub fn reset(&mut self) {
        self.env_lin = 0.0;
        self.gain_reduction_db = 0.0;
        let target = if self.params.enabled {
            db_to_linear(safe_clamp(self.params.makeup_gain_db, -12.0, 24.0, 0.0))
        } else {
            1.0
        };
        self.makeup_smoother.reset(target);
    }

    /// Current gain reduction in dB (`<= 0.0`).
    #[inline]
    #[must_use]
    pub const fn gain_reduction_db(&self) -> f32 {
        self.gain_reduction_db
    }

    /// Processes a single sample with smoothed makeup and click-free bypass transitions.
    #[inline]
    pub fn process_sample(&mut self, sample: f32) -> f32 {
        let x = sanitize_sample(sample);
        let makeup = self.makeup_smoother.advance();

        if !self.params.enabled {
            self.env_lin = sanitize_sample(self.release_coeff * self.env_lin);
            self.gain_reduction_db = 0.0;
            return sanitize_sample(x * makeup);
        }

        let level = x.abs();
        let coeff = if level > self.env_lin {
            self.attack_coeff
        } else {
            self.release_coeff
        };
        self.env_lin = sanitize_sample(level + coeff * (self.env_lin - level));

        if self.env_lin <= self.knee_start_lin {
            self.gain_reduction_db = 0.0;
            return sanitize_sample(x * makeup);
        }

        let env_db = linear_to_db(self.env_lin);
        let gr_db = self.compute_gain_reduction_db(env_db);
        self.gain_reduction_db = gr_db;

        let gain = db_to_linear(gr_db) * makeup;
        sanitize_sample(x * gain)
    }

    /// Processes a slice of samples in place.
    #[inline]
    pub fn process_block(&mut self, samples: &mut [f32]) {
        if !self.params.enabled && self.makeup_smoother.is_settled() && self.env_lin == 0.0 {
            self.gain_reduction_db = 0.0;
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
    fn compute_gain_reduction_db(&self, level_db: f32) -> f32 {
        let half_knee = self.knee_db * 0.5;
        let overshoot = level_db - self.threshold_db;

        let output_db = if self.knee_db > 0.0 && overshoot > -half_knee && overshoot < half_knee {
            let delta = overshoot + half_knee;
            level_db + ((1.0 / self.ratio) - 1.0) * (delta * delta) / (2.0 * self.knee_db)
        } else if overshoot >= half_knee {
            self.threshold_db + overshoot / self.ratio
        } else {
            level_db
        };

        (output_db - level_db).min(0.0)
    }

    fn recompute(&mut self) {
        let sr = safe_clamp(self.sample_rate, 8_000.0, 384_000.0, 48_000.0);
        self.threshold_db = safe_clamp(self.params.threshold_db, -60.0, 0.0, -18.0);
        self.ratio = safe_clamp(self.params.ratio, 1.0, 20.0, 3.0);
        self.knee_db = safe_clamp(self.params.knee_db, 0.0, 24.0, 6.0);
        self.knee_start_lin = db_to_linear(self.threshold_db - self.knee_db * 0.5);

        let attack_ms = safe_clamp(self.params.attack_ms, 0.2, 200.0, 8.0);
        let release_ms = safe_clamp(self.params.release_ms, 5.0, 2_000.0, 100.0);
        self.attack_coeff = time_constant_coeff(attack_ms, sr);
        self.release_coeff = time_constant_coeff(release_ms, sr);

        let target_makeup = if self.params.enabled {
            db_to_linear(safe_clamp(self.params.makeup_gain_db, -12.0, 24.0, 0.0))
        } else {
            1.0
        };
        self.makeup_smoother.set_target(target_makeup);
    }
}
