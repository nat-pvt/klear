//! Complete real-time Microphone and Headphone/Output DSP chains.

use serde::{Deserialize, Serialize};

use crate::biquad::{Biquad, BiquadParams};
use crate::compressor::{Compressor, CompressorParams};
use crate::eq::ParametricEq;
use crate::gate::{NoiseGate, NoiseGateParams};
use crate::limiter::{BrickwallLimiter, LimiterParams};
use crate::math::{SmoothedParam, db_to_linear, safe_clamp, sanitize_sample};
use crate::meter::{MeterReading, PeakMeter};

/// Stack chunk size for zero-allocation de-interleaved stereo EQ processing.
const STEREO_CHUNK_FRAMES: usize = 64;

/// Stack buffer size for click-free microphone bypass crossfading (matches 10 ms @ 48 kHz AI frame).
const MIC_CROSSFADE_CHUNK: usize = 480;

/// Configuration for the 48 kHz Microphone DSP Chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MicChainConfig {
    /// Master bypass for A/B testing (smoothly crossfades over ~8 ms).
    pub bypass: bool,
    /// Global microphone mute (smoothly ramps to silence).
    pub muted: bool,
    /// High-pass filter enabled (removes desk rumble & plosives).
    pub hpf_enabled: bool,
    /// High-pass corner frequency in Hz (default `80.0`).
    pub hpf_freq_hz: f32,
    /// Noise gate configuration.
    pub gate: NoiseGateParams,
    /// 5-band vocal parametric EQ.
    pub eq_bands: [BiquadParams; 5],
    /// Vocal dynamics compressor.
    pub compressor: CompressorParams,
    /// Brickwall output limiter (`-1.0 dBFS` default).
    pub limiter: LimiterParams,
    /// Pre-limiter output gain trim in dB (`-24.0..=24.0`).
    pub output_gain_db: f32,
}

impl Default for MicChainConfig {
    fn default() -> Self {
        Self {
            bypass: false,
            muted: false,
            hpf_enabled: true,
            hpf_freq_hz: 80.0,
            gate: NoiseGateParams::default(),
            eq_bands: [
                BiquadParams::flat_peak(120.0),
                BiquadParams::flat_peak(350.0),
                BiquadParams::flat_peak(1_200.0),
                BiquadParams::flat_peak(3_500.0),
                BiquadParams::flat_peak(9_000.0),
            ],
            compressor: CompressorParams::default(),
            limiter: LimiterParams::mic_default(),
            output_gain_db: 0.0,
        }
    }
}

/// Real-time metering snapshot emitted after each microphone block.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct MicTelemetry {
    /// Raw input level before processing.
    pub input: MeterReading,
    /// Final output level after processing.
    pub output: MeterReading,
    /// Current noise gate attenuation in dB (`<= 0.0`).
    pub gate_reduction_db: f32,
    /// Current compressor gain reduction in dB (`<= 0.0`).
    pub comp_reduction_db: f32,
    /// Current brickwall limiter reduction in dB (`<= 0.0`).
    pub limiter_reduction_db: f32,
}

/// Real-time Microphone DSP chain
/// (`HPF -> [AI Denoiser] -> Gate -> 5-Band EQ -> Compressor -> Output Gain & Mute -> Brickwall Limiter`).
#[derive(Debug, Clone)]
pub struct MicChain {
    config: MicChainConfig,
    sample_rate: f32,
    hpf: Biquad,
    gate: NoiseGate,
    eq: ParametricEq<5>,
    compressor: Compressor,
    limiter: BrickwallLimiter,
    gain_smoother: SmoothedParam,
    bypass_mix: SmoothedParam,
}

impl MicChain {
    /// Creates a new microphone chain prepared for `sample_rate`.
    #[must_use]
    pub fn new(sample_rate: f32, config: MicChainConfig) -> Self {
        let safe_sr = safe_clamp(sample_rate, 8_000.0, 384_000.0, 48_000.0);
        let hpf_params = BiquadParams {
            enabled: config.hpf_enabled,
            ..BiquadParams::high_pass(config.hpf_freq_hz, 0.707)
        };
        let target_gain = if config.muted {
            0.0
        } else {
            db_to_linear(safe_clamp(config.output_gain_db, -24.0, 24.0, 0.0))
        };
        let bypass_val = if config.bypass { 1.0 } else { 0.0 };

        Self {
            hpf: Biquad::new(safe_sr, hpf_params),
            gate: NoiseGate::new(safe_sr, config.gate),
            eq: ParametricEq::new(safe_sr, config.eq_bands),
            compressor: Compressor::new(safe_sr, config.compressor),
            limiter: BrickwallLimiter::new(safe_sr, config.limiter),
            gain_smoother: SmoothedParam::new(target_gain, 8.0, safe_sr),
            bypass_mix: SmoothedParam::new(bypass_val, 8.0, safe_sr),
            config,
            sample_rate: safe_sr,
        }
    }

    /// Updates all microphone chain parameters smoothly in place without allocating.
    pub fn set_config(&mut self, config: MicChainConfig) {
        let hpf_params = BiquadParams {
            enabled: config.hpf_enabled,
            ..BiquadParams::high_pass(config.hpf_freq_hz, 0.707)
        };
        self.hpf.set_params(self.sample_rate, hpf_params);
        self.gate.set_params(config.gate);
        self.eq.set_all_params(config.eq_bands);
        self.compressor.set_params(config.compressor);
        self.limiter.set_params(config.limiter);

        let target_gain = if config.muted {
            0.0
        } else {
            db_to_linear(safe_clamp(config.output_gain_db, -24.0, 24.0, 0.0))
        };
        self.gain_smoother.set_target(target_gain);
        self.bypass_mix
            .set_target(if config.bypass { 1.0 } else { 0.0 });
        self.config = config;
    }

    /// Updates sample rate across every stage.
    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sample_rate = safe_clamp(sample_rate, 8_000.0, 384_000.0, 48_000.0);
        let hpf_params = BiquadParams {
            enabled: self.config.hpf_enabled,
            ..BiquadParams::high_pass(self.config.hpf_freq_hz, 0.707)
        };
        self.hpf.set_params_immediate(self.sample_rate, hpf_params);
        self.gate.set_sample_rate(self.sample_rate);
        self.eq.set_sample_rate(self.sample_rate);
        self.compressor.set_sample_rate(self.sample_rate);
        self.limiter.set_sample_rate(self.sample_rate);
        self.gain_smoother.set_sample_rate(8.0, self.sample_rate);
        self.bypass_mix.set_sample_rate(8.0, self.sample_rate);
    }

    /// Resets all stateful filters and envelopes.
    pub fn reset(&mut self) {
        self.hpf.reset();
        self.gate.reset();
        self.eq.reset();
        self.compressor.reset();
        self.limiter.reset();
        self.bypass_mix
            .reset(if self.config.bypass { 1.0 } else { 0.0 });
    }

    /// Processes a mono microphone buffer without external AI denoising.
    #[inline]
    pub fn process_block(&mut self, samples: &mut [f32]) -> MicTelemetry {
        self.process_block_with_denoiser(samples, |_| {})
    }

    /// Processes a mono microphone buffer, invoking `denoise` right after the high-pass filter.
    #[inline]
    pub fn process_block_with_denoiser<F>(
        &mut self,
        samples: &mut [f32],
        mut denoise: F,
    ) -> MicTelemetry
    where
        F: FnMut(&mut [f32]),
    {
        let input = PeakMeter::measure(samples);

        // Fully settled bypass fast path: zero DSP/AI CPU overhead.
        if self.config.bypass && self.bypass_mix.is_settled() {
            for s in samples.iter_mut() {
                *s = sanitize_sample(*s);
            }
            return MicTelemetry {
                input,
                output: PeakMeter::measure(samples),
                ..MicTelemetry::default()
            };
        }

        // Smooth bypass crossfade transition (480-sample chunks preserve AI frame alignment).
        if self.bypass_mix.is_settled() {
            self.process_active_slice(samples, &mut denoise);
        } else {
            let mut dry = [0.0_f32; MIC_CROSSFADE_CHUNK];
            for chunk in samples.chunks_mut(MIC_CROSSFADE_CHUNK) {
                for (d, &s) in dry.iter_mut().zip(chunk.iter()) {
                    *d = sanitize_sample(s);
                }
                self.process_active_slice(chunk, &mut denoise);
                for (wet, &dry_s) in chunk.iter_mut().zip(dry.iter()) {
                    let mix = self.bypass_mix.advance();
                    *wet = sanitize_sample(dry_s * mix + *wet * (1.0 - mix));
                }
            }
        }

        MicTelemetry {
            input,
            output: PeakMeter::measure(samples),
            gate_reduction_db: self.gate.gain_reduction_db(),
            comp_reduction_db: self.compressor.gain_reduction_db(),
            limiter_reduction_db: self.limiter.gain_reduction_db(),
        }
    }

    #[inline]
    fn process_active_slice<F>(&mut self, samples: &mut [f32], denoise: &mut F)
    where
        F: FnMut(&mut [f32]),
    {
        if self.hpf.is_settled_identity() {
            for s in samples.iter_mut() {
                *s = sanitize_sample(*s);
            }
        } else {
            self.hpf.process_block(samples);
        }

        denoise(samples);

        self.gate.process_block(samples);
        self.eq.process_block(samples);
        self.compressor.process_block(samples);

        if self.gain_smoother.is_settled() {
            let g = self.gain_smoother.current();
            if (g - 1.0).abs() > 1.0e-6 {
                for s in samples.iter_mut() {
                    *s = sanitize_sample(*s * g);
                }
            }
        } else {
            for s in samples.iter_mut() {
                let g = self.gain_smoother.advance();
                *s = sanitize_sample(*s * g);
            }
        }

        self.limiter.process_block(samples);
    }
}

/// Configuration for the Stereo Headphone / Output EQ Chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputChainConfig {
    /// Master bypass for A/B comparison (smoothly crossfades over ~8 ms).
    pub bypass: bool,
    /// Automatically compute negative preamp from maximum EQ boost to prevent clipping.
    pub auto_preamp: bool,
    /// Manual preamp gain in dB (used when `auto_preamp == false`, or loaded from `AutoEQ`).
    pub preamp_db: f32,
    /// 10-band parametric EQ (`AutoEQ` / Equalizer APO compatible).
    pub eq_bands: [BiquadParams; 10],
    /// Protective output limiter (`-0.3 dBFS` default).
    pub limiter: LimiterParams,
}

impl Default for OutputChainConfig {
    fn default() -> Self {
        Self {
            bypass: false,
            auto_preamp: true,
            preamp_db: 0.0,
            eq_bands: [
                BiquadParams::flat_peak(31.0),
                BiquadParams::flat_peak(62.0),
                BiquadParams::flat_peak(125.0),
                BiquadParams::flat_peak(250.0),
                BiquadParams::flat_peak(500.0),
                BiquadParams::flat_peak(1_000.0),
                BiquadParams::flat_peak(2_000.0),
                BiquadParams::flat_peak(4_000.0),
                BiquadParams::flat_peak(8_000.0),
                BiquadParams::flat_peak(16_000.0),
            ],
            limiter: LimiterParams::output_default(),
        }
    }
}

/// Real-time telemetry for the stereo output chain.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct OutputTelemetry {
    /// Combined stereo output peak/RMS level.
    pub output: MeterReading,
    /// Effective preamp applied in dB.
    pub effective_preamp_db: f32,
    /// Limiter gain reduction in dB (`<= 0.0`).
    pub limiter_reduction_db: f32,
}

/// Real-time Stereo Headphone / Output DSP chain (`Preamp -> 10-Band EQ (L/R) -> Linked Limiter`).
#[derive(Debug, Clone)]
pub struct OutputChain {
    config: OutputChainConfig,
    sample_rate: f32,
    eq_left: ParametricEq<10>,
    eq_right: ParametricEq<10>,
    limiter: BrickwallLimiter,
    preamp_smoother: SmoothedParam,
    bypass_mix: SmoothedParam,
    effective_preamp_db: f32,
}

impl OutputChain {
    /// Creates a new stereo output chain at `sample_rate`.
    #[must_use]
    pub fn new(sample_rate: f32, config: OutputChainConfig) -> Self {
        let safe_sr = safe_clamp(sample_rate, 8_000.0, 384_000.0, 48_000.0);
        let eq_left = ParametricEq::new(safe_sr, config.eq_bands);
        let eq_right = ParametricEq::new(safe_sr, config.eq_bands);
        let effective_preamp_db = if config.auto_preamp {
            eq_left.recommended_preamp_db()
        } else {
            safe_clamp(config.preamp_db, -24.0, 12.0, 0.0)
        };
        let preamp_lin = db_to_linear(effective_preamp_db);
        let bypass_val = if config.bypass { 1.0 } else { 0.0 };

        Self {
            limiter: BrickwallLimiter::new(safe_sr, config.limiter),
            preamp_smoother: SmoothedParam::new(preamp_lin, 8.0, safe_sr),
            bypass_mix: SmoothedParam::new(bypass_val, 8.0, safe_sr),
            eq_left,
            eq_right,
            effective_preamp_db,
            config,
            sample_rate: safe_sr,
        }
    }

    /// Updates output chain parameters smoothly without allocating.
    pub fn set_config(&mut self, config: OutputChainConfig) {
        self.eq_left.set_all_params(config.eq_bands);
        self.eq_right.set_all_params(config.eq_bands);
        self.limiter.set_params(config.limiter);

        self.effective_preamp_db = if config.auto_preamp {
            self.eq_left.recommended_preamp_db()
        } else {
            safe_clamp(config.preamp_db, -24.0, 12.0, 0.0)
        };
        self.preamp_smoother
            .set_target(db_to_linear(self.effective_preamp_db));
        self.bypass_mix
            .set_target(if config.bypass { 1.0 } else { 0.0 });
        self.config = config;
    }

    /// Updates sample rate across all filters, limiter, and auto-preamp calculation.
    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sample_rate = safe_clamp(sample_rate, 8_000.0, 384_000.0, 48_000.0);
        self.eq_left.set_sample_rate(self.sample_rate);
        self.eq_right.set_sample_rate(self.sample_rate);
        self.limiter.set_sample_rate(self.sample_rate);
        self.preamp_smoother.set_sample_rate(8.0, self.sample_rate);
        self.bypass_mix.set_sample_rate(8.0, self.sample_rate);

        if self.config.auto_preamp {
            self.effective_preamp_db = self.eq_left.recommended_preamp_db();
            self.preamp_smoother
                .set_target(db_to_linear(self.effective_preamp_db));
        }
    }

    /// Evaluates the combined output frequency response in dB at `freq_hz` (including preamp).
    #[must_use]
    pub fn response_db(&self, freq_hz: f32) -> f32 {
        self.effective_preamp_db + self.eq_left.response_db(freq_hz)
    }

    /// Returns the effective preamp currently applied in dB.
    #[inline]
    #[must_use]
    pub const fn effective_preamp_db(&self) -> f32 {
        self.effective_preamp_db
    }

    /// Resets filter and limiter state.
    pub fn reset(&mut self) {
        self.eq_left.reset();
        self.eq_right.reset();
        self.limiter.reset();
        self.bypass_mix
            .reset(if self.config.bypass { 1.0 } else { 0.0 });
    }

    /// Processes an interleaved stereo buffer (`[L0, R0, L1, R1, ...]`) in place using
    /// stack-allocated block de-interleaving for cache/register efficiency and zero allocations.
    #[inline]
    pub fn process_interleaved(&mut self, interleaved: &mut [f32]) -> OutputTelemetry {
        // Fully settled bypass fast path
        if self.config.bypass && self.bypass_mix.is_settled() {
            for s in interleaved.iter_mut() {
                *s = sanitize_sample(*s);
            }
            return OutputTelemetry {
                output: PeakMeter::measure(interleaved),
                effective_preamp_db: 0.0,
                limiter_reduction_db: 0.0,
            };
        }

        let mut left = [0.0_f32; STEREO_CHUNK_FRAMES];
        let mut right = [0.0_f32; STEREO_CHUNK_FRAMES];
        let mut dry_l = [0.0_f32; STEREO_CHUNK_FRAMES];
        let mut dry_r = [0.0_f32; STEREO_CHUNK_FRAMES];

        let mut chunks = interleaved.chunks_exact_mut(STEREO_CHUNK_FRAMES * 2);
        for chunk in &mut chunks {
            self.process_stereo_chunk(chunk, &mut left, &mut right, &mut dry_l, &mut dry_r);
        }

        let remainder = chunks.into_remainder();
        let rem_frames = remainder.len() / 2;
        if rem_frames > 0 {
            let (even_rem, odd_tail) = remainder.split_at_mut(rem_frames * 2);
            self.process_stereo_chunk(
                even_rem,
                &mut left[..rem_frames],
                &mut right[..rem_frames],
                &mut dry_l[..rem_frames],
                &mut dry_r[..rem_frames],
            );
            for s in odd_tail {
                *s = sanitize_sample(*s);
            }
        } else {
            for s in remainder {
                *s = sanitize_sample(*s);
            }
        }

        OutputTelemetry {
            output: PeakMeter::measure(interleaved),
            effective_preamp_db: self.effective_preamp_db,
            limiter_reduction_db: self.limiter.gain_reduction_db(),
        }
    }

    #[inline]
    fn process_stereo_chunk(
        &mut self,
        interleaved: &mut [f32],
        left: &mut [f32],
        right: &mut [f32],
        dry_l: &mut [f32],
        dry_r: &mut [f32],
    ) {
        let transitioning = !self.bypass_mix.is_settled();

        if self.preamp_smoother.is_settled() {
            let preamp = self.preamp_smoother.current();
            for (frame, (((l, r), dl), dr)) in interleaved.chunks_exact(2).zip(
                left.iter_mut()
                    .zip(right.iter_mut())
                    .zip(dry_l.iter_mut())
                    .zip(dry_r.iter_mut()),
            ) {
                let l_raw = sanitize_sample(frame[0]);
                let r_raw = sanitize_sample(frame[1]);
                if transitioning {
                    *dl = l_raw;
                    *dr = r_raw;
                }
                *l = l_raw * preamp;
                *r = r_raw * preamp;
            }
        } else {
            for (frame, (((l, r), dl), dr)) in interleaved.chunks_exact(2).zip(
                left.iter_mut()
                    .zip(right.iter_mut())
                    .zip(dry_l.iter_mut())
                    .zip(dry_r.iter_mut()),
            ) {
                let preamp = self.preamp_smoother.advance();
                let l_raw = sanitize_sample(frame[0]);
                let r_raw = sanitize_sample(frame[1]);
                if transitioning {
                    *dl = l_raw;
                    *dr = r_raw;
                }
                *l = l_raw * preamp;
                *r = r_raw * preamp;
            }
        }

        self.eq_left.process_block(left);
        self.eq_right.process_block(right);

        if transitioning {
            for (frame, (((&l, &r), &dl), &dr)) in interleaved.chunks_exact_mut(2).zip(
                left.iter()
                    .zip(right.iter())
                    .zip(dry_l.iter())
                    .zip(dry_r.iter()),
            ) {
                let (wet_l, wet_r) = self.limiter.process_stereo_sample(l, r);
                let mix = self.bypass_mix.advance();
                let inv = 1.0 - mix;
                frame[0] = sanitize_sample(dl * mix + wet_l * inv);
                frame[1] = sanitize_sample(dr * mix + wet_r * inv);
            }
        } else {
            for (frame, (&l, &r)) in interleaved
                .chunks_exact_mut(2)
                .zip(left.iter().zip(right.iter()))
            {
                let (out_l, out_r) = self.limiter.process_stereo_sample(l, r);
                frame[0] = out_l;
                frame[1] = out_r;
            }
        }
    }
}
