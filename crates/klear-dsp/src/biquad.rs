//! Robert Bristow-Johnson (RBJ) biquad IIR filters with frequency response evaluation.

use core::f32::consts::PI;
use serde::{Deserialize, Serialize};

use crate::math::{db_to_linear, linear_to_db, sanitize_sample};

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

    /// Calculates normalized RBJ Audio EQ Cookbook coefficients for `params` at `sample_rate`.
    #[must_use]
    pub fn from_params(sample_rate: f32, params: BiquadParams) -> Self {
        if !params.enabled || !sample_rate.is_finite() || sample_rate < 8_000.0 {
            return Self::IDENTITY;
        }

        let nyquist = sample_rate * 0.49;
        let freq = params.freq_hz.clamp(10.0, nyquist);
        let q = params.q.clamp(0.1, 24.0);
        let gain_db = params.gain_db.clamp(-30.0, 30.0);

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
        Self {
            b0: b0 * inv_a0,
            b1: b1 * inv_a0,
            b2: b2 * inv_a0,
            a1: a1 * inv_a0,
            a2: a2 * inv_a0,
        }
    }

    /// Evaluates the exact magnitude response in decibels at `freq_hz`.
    #[must_use]
    pub fn magnitude_db(&self, freq_hz: f32, sample_rate: f32) -> f32 {
        if !sample_rate.is_finite() || sample_rate <= 0.0 || freq_hz <= 0.0 {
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

/// Stateful Direct Form II Transposed biquad filter.
#[derive(Debug, Clone, Copy, Default)]
pub struct Biquad {
    coeffs: BiquadCoeffs,
    z1: f32,
    z2: f32,
}

impl Biquad {
    /// Creates a new biquad configured with `params` at `sample_rate`.
    #[must_use]
    pub fn new(sample_rate: f32, params: BiquadParams) -> Self {
        Self {
            coeffs: BiquadCoeffs::from_params(sample_rate, params),
            z1: 0.0,
            z2: 0.0,
        }
    }

    /// Updates filter coefficients without resetting internal delay state.
    pub fn set_params(&mut self, sample_rate: f32, params: BiquadParams) {
        self.coeffs = BiquadCoeffs::from_params(sample_rate, params);
    }

    /// Clears internal filter state.
    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    /// Returns the active normalized coefficients.
    #[inline]
    #[must_use]
    pub const fn coeffs(&self) -> BiquadCoeffs {
        self.coeffs
    }

    /// Processes a single audio sample (allocation-free, denormal-safe, `NaN`-safe).
    #[inline]
    pub fn process_sample(&mut self, input: f32) -> f32 {
        let x = sanitize_sample(input);
        let y = self.coeffs.b0 * x + self.z1;
        let next_z1 = self.coeffs.b1 * x - self.coeffs.a1 * y + self.z2;
        let next_z2 = self.coeffs.b2 * x - self.coeffs.a2 * y;

        self.z1 = sanitize_sample(next_z1);
        self.z2 = sanitize_sample(next_z2);
        sanitize_sample(y)
    }

    /// Processes a slice of samples in place.
    #[inline]
    pub fn process_block(&mut self, samples: &mut [f32]) {
        for sample in samples.iter_mut() {
            *sample = self.process_sample(*sample);
        }
    }
}
