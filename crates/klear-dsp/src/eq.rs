//! Fixed-capacity, allocation-free N-band parametric equalizer.

use crate::biquad::{Biquad, BiquadParams};

/// Allocation-free `N`-band parametric equalizer backed by fixed-size arrays.
#[derive(Debug, Clone)]
pub struct ParametricEq<const N: usize> {
    bands: [Biquad; N],
    params: [BiquadParams; N],
    sample_rate: f32,
}

impl<const N: usize> ParametricEq<N> {
    /// Creates a flat parametric EQ initialized with `params` at `sample_rate`.
    #[must_use]
    pub fn new(sample_rate: f32, params: [BiquadParams; N]) -> Self {
        let mut bands = [Biquad::default(); N];
        for (band, p) in bands.iter_mut().zip(params.iter().copied()) {
            band.set_params(sample_rate, p);
        }
        Self {
            bands,
            params,
            sample_rate,
        }
    }

    /// Updates the sample rate and recalculates all band coefficients.
    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sample_rate = sample_rate;
        for (band, p) in self.bands.iter_mut().zip(self.params.iter().copied()) {
            band.set_params(sample_rate, p);
        }
    }

    /// Replaces all band parameters.
    pub fn set_all_params(&mut self, params: [BiquadParams; N]) {
        self.params = params;
        for (band, p) in self.bands.iter_mut().zip(self.params.iter().copied()) {
            band.set_params(self.sample_rate, p);
        }
    }

    /// Updates a single band by index (no-op if `index >= N`).
    pub fn set_band(&mut self, index: usize, params: BiquadParams) {
        if let (Some(slot), Some(band)) = (self.params.get_mut(index), self.bands.get_mut(index)) {
            *slot = params;
            band.set_params(self.sample_rate, params);
        }
    }

    /// Clears all biquad delay lines.
    pub fn reset(&mut self) {
        for band in &mut self.bands {
            band.reset();
        }
    }

    /// Processes a single sample through all enabled bands in series.
    #[inline]
    pub fn process_sample(&mut self, mut sample: f32) -> f32 {
        for (band, param) in self.bands.iter_mut().zip(self.params.iter()) {
            if param.enabled {
                sample = band.process_sample(sample);
            }
        }
        sample
    }

    /// Processes a buffer of samples in place.
    #[inline]
    pub fn process_block(&mut self, samples: &mut [f32]) {
        for (band, param) in self.bands.iter_mut().zip(self.params.iter()) {
            if param.enabled {
                band.process_block(samples);
            }
        }
    }

    /// Evaluates the combined EQ magnitude response in dB at `freq_hz`.
    #[must_use]
    pub fn response_db(&self, freq_hz: f32) -> f32 {
        let mut total_db = 0.0_f32;
        for (band, param) in self.bands.iter().zip(self.params.iter()) {
            if param.enabled {
                total_db += band.coeffs().magnitude_db(freq_hz, self.sample_rate);
            }
        }
        total_db
    }

    /// Calculates the negative preamp gain (dB) required to prevent digital clipping across 20 Hz..20 kHz.
    #[must_use]
    pub fn recommended_preamp_db(&self) -> f32 {
        const STEPS: usize = 128;
        let log_min = 20.0_f32.ln();
        let log_max = (self.sample_rate * 0.48).clamp(20.0, 20_000.0).ln();
        let mut max_boost_db = 0.0_f32;

        for i in 0..=STEPS {
            let t = i as f32 / STEPS as f32;
            let freq = (log_min + t * (log_max - log_min)).exp();
            let gain = self.response_db(freq);
            if gain > max_boost_db {
                max_boost_db = gain;
            }
        }

        if max_boost_db > 0.05 {
            -(max_boost_db + 0.2)
        } else {
            0.0
        }
    }
}
