//! Robert Bristow-Johnson (RBJ) biquad IIR filters with click-free coefficient ramping
//! and frequency response evaluation.

use core::f32::consts::PI;
use serde::{Deserialize, Serialize};

use crate::math::{
    ANTI_DENORMAL_OFFSET, MAX_AUDIO_AMPLITUDE, db_to_linear, linear_to_db, safe_clamp,
    sanitize_sample,
};

/// Default smoothing duration (in milliseconds) for real-time biquad coefficient transitions.
const COEFF_RAMP_MS: f32 = 6.0;

/// Supported biquad filter topologies (matching Equalizer APO / `AutoEQ`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterType {
    /// Peaking bell EQ filter (`PK`).
    Peak,
    /// Low-shelf filter (`LSC` / `LS`).
    LowShelf,
    /// High-shelf filter (`HSC` / `HS`).
    HighShelf,
    /// Second-order low-pass filter (`LP` / `LPQ`).
    LowPass,
    /// Second-order high-pass filter (`HP` / `HPQ`).
    HighPass,
}

/// Configuration parameters for a single biquad EQ band.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BiquadParams {
    /// Whether this band is active.
    pub enabled: bool,
    /// Filter topology.
    pub filter_type: FilterType,
    /// Center / corner frequency in Hertz (`20.0..=20_000.0`).
    pub freq_hz: f32,
    /// Gain in decibels (used for `Peak`, `LowShelf`, `HighShelf`).
    pub gain_db: f32,
    /// Quality factor (`Q`, typically `0.1..=18.0`).
    pub q: f32,
}

impl BiquadParams {
    /// Creates a flat, disabled peaking band at `freq_hz`.
    #[must_use]
    pub const fn flat_peak(freq_hz: f32) -> Self {
        Self {
            enabled: false,
            filter_type: FilterType::Peak,
            freq_hz,
            gain_db: 0.0,
            q: 1.0,
        }
    }

    /// Creates an enabled peaking band.
    #[must_use]
    pub const fn peak(freq_hz: f32, gain_db: f32, q: f32) -> Self {
        Self {
            enabled: true,
            filter_type: FilterType::Peak,
            freq_hz,
            gain_db,
            q,
        }
    }

    /// Creates an enabled high-pass filter.
    #[must_use]
    pub const fn high_pass(freq_hz: f32, q: f32) -> Self {
        Self {
            enabled: true,
            filter_type: FilterType::HighPass,
            freq_hz,
            gain_db: 0.0,
            q,
        }
    }

    /// Creates an enabled low-shelf filter.
    #[must_use]
    pub const fn low_shelf(freq_hz: f32, gain_db: f32, q: f32) -> Self {
        Self {
            enabled: true,
            filter_type: FilterType::LowShelf,
            freq_hz,
            gain_db,
            q,
        }
    }

    /// Creates an enabled high-shelf filter.
    #[must_use]
    pub const fn high_shelf(freq_hz: f32, gain_db: f32, q: f32) -> Self {
        Self {
            enabled: true,
            filter_type: FilterType::HighShelf,
            freq_hz,
            gain_db,
            q,
        }
    }
}

/// Normalized biquad transfer function coefficients (`a0 = 1.0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoeffs {
    pub b0: f32,
    pub b1: f32,
    pub b2: f32,
    pub a1: f32,
    pub a2: f32,
}

impl Default for BiquadCoeffs {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl BiquadCoeffs {
    /// Unity pass-through coefficients.
    pub const IDENTITY: Self = Self {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    /// Zero deltas for settled coefficient ramps.
    const ZERO: Self = Self {
        b0: 0.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    /// Calculates normalized RBJ Audio EQ Cookbook coefficients for `params` at `sample_rate`.
    #[must_use]
    pub fn from_params(sample_rate: f32, params: BiquadParams) -> Self {
        if !params.enabled || !sample_rate.is_finite() || sample_rate < 8_000.0 {
            return Self::IDENTITY;
        }

        let nyquist = sample_rate * 0.49;
        let freq = safe_clamp(params.freq_hz, 10.0, nyquist, 1_000.0);
        let q = safe_clamp(params.q, 0.1, 24.0, 0.707);
        let gain_db = safe_clamp(params.gain_db, -30.0, 30.0, 0.0);

        if matches!(
            params.filter_type,
            FilterType::Peak | FilterType::LowShelf | FilterType::HighShelf
        ) && gain_db.abs() < 1.0e-4
        {
            return Self::IDENTITY;
        }

        let w0 = 2.0 * PI * (freq / sample_rate);
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * q);
        let a = db_to_linear(gain_db * 0.5); // 10^(gain_db / 40)

        let (b0, b1, b2, a0, a1, a2) = match params.filter_type {
            FilterType::Peak => (
                1.0 + alpha * a,
                -2.0 * cos_w0,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos_w0,
                1.0 - alpha / a,
            ),
            FilterType::LowPass => (
                (1.0 - cos_w0) * 0.5,
                1.0 - cos_w0,
                (1.0 - cos_w0) * 0.5,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
            FilterType::HighPass => (
                f32::midpoint(1.0, cos_w0),
                -(1.0 + cos_w0),
                f32::midpoint(1.0, cos_w0),
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
            FilterType::LowShelf => {
                let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                    (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
            FilterType::HighShelf => {
                let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                    (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
        };

        if !a0.is_finite() || a0.abs() < 1.0e-12 {
            return Self::IDENTITY;
        }
        let inv_a0 = 1.0 / a0;
        let coeffs = Self {
            b0: b0 * inv_a0,
            b1: b1 * inv_a0,
            b2: b2 * inv_a0,
            a1: a1 * inv_a0,
            a2: a2 * inv_a0,
        };
        if coeffs.is_finite() {
            coeffs
        } else {
            Self::IDENTITY
        }
    }

    /// Returns `true` if all five normalized coefficients are finite.
    #[inline]
    #[must_use]
    pub fn is_finite(&self) -> bool {
        self.b0.is_finite()
            && self.b1.is_finite()
            && self.b2.is_finite()
            && self.a1.is_finite()
            && self.a2.is_finite()
    }

    /// Evaluates the exact magnitude response in decibels at `freq_hz`.
    #[must_use]
    pub fn magnitude_db(&self, freq_hz: f32, sample_rate: f32) -> f32 {
        if !sample_rate.is_finite() || sample_rate <= 0.0 || !freq_hz.is_finite() || freq_hz <= 0.0
        {
            return 0.0;
        }
        let w = 2.0 * PI * (freq_hz / sample_rate);
        let cos_w = w.cos();
        let sin_w = w.sin();
        let cos_double = (2.0 * w).cos();
        let sin_double = (2.0 * w).sin();

        let num_re = self.b0 + self.b1 * cos_w + self.b2 * cos_double;
        let num_im = -(self.b1 * sin_w + self.b2 * sin_double);
        let den_re = 1.0 + self.a1 * cos_w + self.a2 * cos_double;
        let den_im = -(self.a1 * sin_w + self.a2 * sin_double);

        let num_sq = num_re * num_re + num_im * num_im;
        let den_sq = (den_re * den_re + den_im * den_im).max(1.0e-24);
        linear_to_db((num_sq / den_sq).sqrt())
    }
}

/// Stateful Direct Form II Transposed biquad filter with linear coefficient interpolation.
///
/// Because the second-order IIR Jury stability triangle in `(a1, a2)` space is convex, linearly
/// interpolating between any two stable normalized coefficient sets is guaranteed to remain
/// strictly stable at every intermediate sample while eliminating zipper noise.
#[derive(Debug, Clone, Copy)]
pub struct Biquad {
    active_coeffs: BiquadCoeffs,
    target_coeffs: BiquadCoeffs,
    step_coeffs: BiquadCoeffs,
    ramp_remaining: u32,
    z1: f32,
    z2: f32,
}

impl Default for Biquad {
    fn default() -> Self {
        Self {
            active_coeffs: BiquadCoeffs::IDENTITY,
            target_coeffs: BiquadCoeffs::IDENTITY,
            step_coeffs: BiquadCoeffs::ZERO,
            ramp_remaining: 0,
            z1: 0.0,
            z2: 0.0,
        }
    }
}

impl Biquad {
    /// Creates a new biquad initialized immediately to `params` at `sample_rate`.
    #[must_use]
    pub fn new(sample_rate: f32, params: BiquadParams) -> Self {
        let coeffs = BiquadCoeffs::from_params(sample_rate, params);
        Self {
            active_coeffs: coeffs,
            target_coeffs: coeffs,
            step_coeffs: BiquadCoeffs::ZERO,
            ramp_remaining: 0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    /// Smoothly ramps filter coefficients to `params` over ~6 ms to prevent zipper noise.
    pub fn set_params(&mut self, sample_rate: f32, params: BiquadParams) {
        let target = BiquadCoeffs::from_params(sample_rate, params);
        if target == self.target_coeffs && self.ramp_remaining == 0 {
            return;
        }
        let sr = safe_clamp(sample_rate, 8_000.0, 384_000.0, 48_000.0);
        let ramp_samples = ((sr * (COEFF_RAMP_MS * 0.001)) as u32).max(1);
        let inv = 1.0 / ramp_samples as f32;
        self.target_coeffs = target;
        self.step_coeffs = BiquadCoeffs {
            b0: (target.b0 - self.active_coeffs.b0) * inv,
            b1: (target.b1 - self.active_coeffs.b1) * inv,
            b2: (target.b2 - self.active_coeffs.b2) * inv,
            a1: (target.a1 - self.active_coeffs.a1) * inv,
            a2: (target.a2 - self.active_coeffs.a2) * inv,
        };
        self.ramp_remaining = ramp_samples;
    }

    /// Immediately updates filter coefficients without ramping (e.g., on sample-rate change).
    pub fn set_params_immediate(&mut self, sample_rate: f32, params: BiquadParams) {
        let coeffs = BiquadCoeffs::from_params(sample_rate, params);
        self.active_coeffs = coeffs;
        self.target_coeffs = coeffs;
        self.step_coeffs = BiquadCoeffs::ZERO;
        self.ramp_remaining = 0;
    }

    /// Clears internal filter delay state and snaps any in-progress ramp to target.
    pub fn reset(&mut self) {
        self.active_coeffs = self.target_coeffs;
        self.step_coeffs = BiquadCoeffs::ZERO;
        self.ramp_remaining = 0;
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    /// Returns the target normalized coefficients (for frequency-response display and auto-preamp).
    #[inline]
    #[must_use]
    pub const fn coeffs(&self) -> BiquadCoeffs {
        self.target_coeffs
    }

    /// Returns `true` when the filter is settled at unity pass-through and can be bypassed for free.
    #[inline]
    #[must_use]
    pub fn is_settled_identity(&self) -> bool {
        self.ramp_remaining == 0 && self.active_coeffs == BiquadCoeffs::IDENTITY
    }

    #[inline]
    fn advance_ramp(&mut self) {
        if self.ramp_remaining > 1 {
            self.active_coeffs.b0 += self.step_coeffs.b0;
            self.active_coeffs.b1 += self.step_coeffs.b1;
            self.active_coeffs.b2 += self.step_coeffs.b2;
            self.active_coeffs.a1 += self.step_coeffs.a1;
            self.active_coeffs.a2 += self.step_coeffs.a2;
            self.ramp_remaining -= 1;
        } else if self.ramp_remaining == 1 {
            self.active_coeffs = self.target_coeffs;
            self.step_coeffs = BiquadCoeffs::ZERO;
            self.ramp_remaining = 0;
        }
    }

    /// Processes a single audio sample (allocation-free, denormal-safe, `NaN`-safe).
    #[inline]
    pub fn process_sample(&mut self, input: f32) -> f32 {
        self.advance_ramp();
        let x = sanitize_sample(input);
        let y = self.active_coeffs.b0 * x + self.z1;
        let next_z1 = self.active_coeffs.b1 * x - self.active_coeffs.a1 * y + self.z2;
        let next_z2 = self.active_coeffs.b2 * x - self.active_coeffs.a2 * y;

        self.z1 = sanitize_sample(next_z1);
        self.z2 = sanitize_sample(next_z2);
        sanitize_sample(y)
    }

    /// Processes a slice of samples in place using register-friendly inner loops.
    #[inline]
    pub fn process_block(&mut self, samples: &mut [f32]) {
        if self.is_settled_identity() {
            for sample in samples.iter_mut() {
                *sample = sanitize_sample(*sample);
            }
            return;
        }

        if self.ramp_remaining > 0 {
            for sample in samples.iter_mut() {
                *sample = self.process_sample(*sample);
            }
            return;
        }

        // Settled fast path: hoist coefficients and state into locals, inject tiny alternating
        // anti-denormal offset to avoid per-sample subnormal branching.
        let b0 = self.active_coeffs.b0;
        let b1 = self.active_coeffs.b1;
        let b2 = self.active_coeffs.b2;
        let a1 = self.active_coeffs.a1;
        let a2 = self.active_coeffs.a2;
        let mut z1 = self.z1;
        let mut z2 = self.z2;
        let mut anti_denorm = ANTI_DENORMAL_OFFSET;

        for sample in samples.iter_mut() {
            let raw = *sample;
            let x = if raw.is_finite() {
                raw.clamp(-MAX_AUDIO_AMPLITUDE, MAX_AUDIO_AMPLITUDE)
            } else {
                0.0
            };
            let y = b0 * x + z1;
            z1 = b1 * x - a1 * y + z2 + anti_denorm;
            z2 = b2 * x - a2 * y - anti_denorm;
            anti_denorm = -anti_denorm;
            *sample = y;
        }

        self.z1 = sanitize_sample(z1);
        self.z2 = sanitize_sample(z2);
    }
}
