//! Numeric audio utilities with denormal and `NaN`/`Inf` protection.

/// Minimum amplitude below which samples are treated as silence to prevent x86 denormals.
pub const DENORMAL_FLOOR: f32 = 1.0e-20;

/// Maximum finite sample magnitude (`+120 dBFS`) accepted on audio inputs so cascaded IIR filters
/// can never overflow `f32` to `Inf`/`NaN` under adversarial inputs.
pub const MAX_AUDIO_AMPLITUDE: f32 = 1.0e6;

/// Tiny alternating anti-denormal offset (`-360 dBFS`) injected in IIR delay loops.
pub(crate) const ANTI_DENORMAL_OFFSET: f32 = 1.0e-18;

/// Minimum representable decibel floor for metering and conversions.
pub const MIN_DB: f32 = -120.0;

/// Converts decibels to linear amplitude.
#[inline]
#[must_use]
pub fn db_to_linear(db: f32) -> f32 {
    if !db.is_finite() || db <= MIN_DB {
        0.0
    } else {
        10.0_f32.powf(db * 0.05)
    }
}

/// Converts a positive linear amplitude to decibels, clamped to [`MIN_DB`].
#[inline]
#[must_use]
pub fn linear_to_db(linear: f32) -> f32 {
    let abs = linear.abs();
    if !abs.is_finite() || abs <= 1.0e-6 {
        MIN_DB
    } else {
        (20.0 * abs.log10()).max(MIN_DB)
    }
}

/// Clamps `value` into `[min, max]`, substituting `default` if `value` is `NaN` or infinite.
///
/// Unlike `f32::clamp`, this function never panics on `NaN` inputs or inverted bounds.
#[inline]
#[must_use]
pub fn safe_clamp(value: f32, min: f32, max: f32, default: f32) -> f32 {
    let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
    if value.is_finite() {
        value.clamp(lo, hi)
    } else {
        default.clamp(lo, hi)
    }
}

/// Sanitizes an audio sample by zeroing out `NaN`, `Inf`, and subnormal values, and bounding
/// extreme finite magnitudes to prevent downstream IIR overflow.
#[inline]
#[must_use]
pub fn sanitize_sample(sample: f32) -> f32 {
    if !sample.is_finite() || sample.abs() < DENORMAL_FLOOR {
        0.0
    } else {
        sample.clamp(-MAX_AUDIO_AMPLITUDE, MAX_AUDIO_AMPLITUDE)
    }
}

/// Computes a single-pole exponential smoothing coefficient for a given time constant in milliseconds.
#[inline]
#[must_use]
pub fn time_constant_coeff(time_ms: f32, sample_rate: f32) -> f32 {
    if !time_ms.is_finite() || time_ms <= 0.0 || !sample_rate.is_finite() || sample_rate <= 0.0 {
        return 0.0;
    }
    let samples = (time_ms * 0.001) * sample_rate;
    (-1.0 / samples).exp().clamp(0.0, 0.999_999)
}

/// Smooths parameter changes over time to prevent zipper noise on real-time audio threads.
#[derive(Debug, Clone, Copy)]
pub struct SmoothedParam {
    current: f32,
    target: f32,
    coeff: f32,
}

impl SmoothedParam {
    /// Creates a new smoothed parameter initialized to `initial` with the given smoothing time.
    #[must_use]
    pub fn new(initial: f32, smoothing_ms: f32, sample_rate: f32) -> Self {
        let safe_initial = sanitize_sample(initial);
        Self {
            current: safe_initial,
            target: safe_initial,
            coeff: time_constant_coeff(smoothing_ms, sample_rate),
        }
    }

    /// Recomputes the smoothing coefficient after a sample rate change.
    pub fn set_sample_rate(&mut self, smoothing_ms: f32, sample_rate: f32) {
        self.coeff = time_constant_coeff(smoothing_ms, sample_rate);
    }

    /// Sets the target value to glide toward.
    #[inline]
    pub fn set_target(&mut self, target: f32) {
        if target.is_finite() {
            self.target = target.clamp(-MAX_AUDIO_AMPLITUDE, MAX_AUDIO_AMPLITUDE);
        }
    }

    /// Immediately jumps to `value` without smoothing.
    #[inline]
    pub fn reset(&mut self, value: f32) {
        let safe = sanitize_sample(value);
        self.current = safe;
        self.target = safe;
    }

    /// Advances the smoother by one sample and returns the current value.
    #[inline]
    pub fn advance(&mut self) -> f32 {
        self.current = self.target + self.coeff * (self.current - self.target);
        if (self.current - self.target).abs() < 1.0e-6 {
            self.current = self.target;
        }
        self.current
    }

    /// Returns `true` when the smoother has reached its target value.
    #[inline]
    #[must_use]
    pub fn is_settled(&self) -> bool {
        (self.current - self.target).abs() < 1.0e-6
    }

    /// Returns the current value without advancing.
    #[inline]
    #[must_use]
    pub const fn current(&self) -> f32 {
        self.current
    }

    /// Returns the configured target value.
    #[inline]
    #[must_use]
    pub const fn target(&self) -> f32 {
        self.target
    }
}
