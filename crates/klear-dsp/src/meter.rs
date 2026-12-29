//! Allocation-free peak and RMS level metering for UI telemetry.

use serde::{Deserialize, Serialize};

use crate::math::{MIN_DB, linear_to_db, sanitize_sample};

/// Instantaneous peak and RMS measurements for an audio block.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MeterReading {
    /// Peak sample level in dBFS.
    pub peak_db: f32,
    /// Root-mean-square level in dBFS.
    pub rms_db: f32,
}

impl Default for MeterReading {
    fn default() -> Self {
        Self {
            peak_db: MIN_DB,
            rms_db: MIN_DB,
        }
    }
}

/// Stateless block peak/RMS analyzer.
#[derive(Debug, Default, Clone, Copy)]
pub struct PeakMeter;

impl PeakMeter {
    /// Measures peak and RMS levels across `samples` without allocating.
    #[inline]
    #[must_use]
    pub fn measure(samples: &[f32]) -> MeterReading {
        if samples.is_empty() {
            return MeterReading::default();
        }
        let mut peak = 0.0_f32;
        let mut sum_sq = 0.0_f64;
        for &raw in samples {
            let s = sanitize_sample(raw);
            let abs = s.abs();
            if abs > peak {
                peak = abs;
            }
            let sf = f64::from(s);
            sum_sq += sf * sf;
        }
        let rms = (sum_sq / samples.len() as f64).sqrt() as f32;
        MeterReading {
            peak_db: linear_to_db(peak),
            rms_db: linear_to_db(rms),
        }
    }
}
