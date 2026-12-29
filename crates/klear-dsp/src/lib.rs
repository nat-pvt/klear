//! Pure-Rust, zero-allocation real-time audio DSP primitives for Klear.
//!
//! All processing functions (`process_sample`, `process_block`, `process_interleaved`)
//! are strictly allocation-free, lock-free, panic-free, and guard against `NaN`/`Inf`
//! and floating-point denormals.

#![forbid(unsafe_code)]

pub mod biquad;
pub mod chain;
pub mod compressor;
pub mod eq;
pub mod gate;
pub mod limiter;
pub mod math;
pub mod meter;

pub use biquad::{Biquad, BiquadCoeffs, BiquadParams, FilterType};
pub use chain::{
    MicChain, MicChainConfig, MicTelemetry, OutputChain, OutputChainConfig, OutputTelemetry,
};
pub use compressor::{Compressor, CompressorParams};
pub use eq::ParametricEq;
pub use gate::{NoiseGate, NoiseGateParams};
pub use limiter::{BrickwallLimiter, LimiterParams};
pub use math::{SmoothedParam, db_to_linear, linear_to_db, safe_clamp, sanitize_sample};
pub use meter::{MeterReading, PeakMeter};
