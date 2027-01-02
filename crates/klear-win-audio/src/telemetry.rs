//! Lock-free atomic telemetry published from real-time audio threads to control / UI callers.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use klear_dsp::{MeterReading, MicTelemetry, OutputTelemetry};
use klear_ipc::TelemetryFrame;

/// Diagnostic counters alongside real-time VU-meter telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EngineTelemetrySnapshot {
    /// Standard IPC telemetry frame (mic meters, VAD, DSP CPU load).
    pub frame: TelemetryFrame,
    /// Total 10 ms microphone frames processed since engine start.
    pub frames_processed: u64,
    /// Number of render buffer underruns across active output sinks.
    pub render_underruns: u64,
    /// Number of render drift recentering drops across active output sinks.
    pub render_drift_drops: u64,
    /// Number of capture samples dropped because a render ring filled completely.
    pub capture_overruns: u64,
}

/// Zero-allocation, lock-free atomic telemetry storage shared between audio and UI threads.
#[derive(Debug)]
pub struct AtomicTelemetry {
    in_peak_db: AtomicU32,
    in_rms_db: AtomicU32,
    out_peak_db: AtomicU32,
    out_rms_db: AtomicU32,
    gate_gr_db: AtomicU32,
    comp_gr_db: AtomicU32,
    lim_gr_db: AtomicU32,
    vad_probability: AtomicU32,
    dsp_cpu_pct: AtomicU32,
    frames_processed: AtomicU64,
    render_underruns: AtomicU64,
    render_drift_drops: AtomicU64,
    capture_overruns: AtomicU64,
}

impl Default for AtomicTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomicTelemetry {
    /// Initializes atomic telemetry to digital silence (`-120 dBFS`).
    #[must_use]
    pub fn new() -> Self {
        let floor = (-120.0_f32).to_bits();
        let zero = 0.0_f32.to_bits();
        Self {
            in_peak_db: AtomicU32::new(floor),
            in_rms_db: AtomicU32::new(floor),
            out_peak_db: AtomicU32::new(floor),
            out_rms_db: AtomicU32::new(floor),
            gate_gr_db: AtomicU32::new(zero),
            comp_gr_db: AtomicU32::new(zero),
            lim_gr_db: AtomicU32::new(zero),
            vad_probability: AtomicU32::new(zero),
            dsp_cpu_pct: AtomicU32::new(zero),
            frames_processed: AtomicU64::new(0),
            render_underruns: AtomicU64::new(0),
            render_drift_drops: AtomicU64::new(0),
            capture_overruns: AtomicU64::new(0),
        }
    }

    /// Publishes fresh microphone DSP telemetry from the real-time capture thread (lock-free).
    #[inline]
    pub fn publish_mic(&self, mic: MicTelemetry, vad_probability: f32, dsp_cpu_pct: f32) {
        self.in_peak_db
            .store(mic.input.peak_db.to_bits(), Ordering::Relaxed);
        self.in_rms_db
            .store(mic.input.rms_db.to_bits(), Ordering::Relaxed);
        self.out_peak_db
            .store(mic.output.peak_db.to_bits(), Ordering::Relaxed);
        self.out_rms_db
            .store(mic.output.rms_db.to_bits(), Ordering::Relaxed);
        self.gate_gr_db
            .store(mic.gate_reduction_db.to_bits(), Ordering::Relaxed);
        self.comp_gr_db
            .store(mic.comp_reduction_db.to_bits(), Ordering::Relaxed);
        self.lim_gr_db
            .store(mic.limiter_reduction_db.to_bits(), Ordering::Relaxed);
        self.vad_probability
            .store(vad_probability.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        self.dsp_cpu_pct
            .store(dsp_cpu_pct.max(0.0).to_bits(), Ordering::Relaxed);
        self.frames_processed.fetch_add(1, Ordering::Relaxed);
    }

    /// Increments the render underrun counter (lock-free).
    #[inline]
    pub fn record_render_underrun(&self) {
        self.render_underruns.fetch_add(1, Ordering::Relaxed);
    }

    /// Increments the render drift-recenter counter (lock-free).
    #[inline]
    pub fn record_render_drift_drop(&self, dropped_samples: usize) {
        if dropped_samples > 0 {
            self.render_drift_drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Increments the capture overrun counter when a render ring is full (lock-free).
    #[inline]
    pub fn record_capture_overrun(&self) {
        self.capture_overruns.fetch_add(1, Ordering::Relaxed);
    }

    /// Reads the latest telemetry snapshot without blocking the audio threads.
    #[must_use]
    pub fn snapshot(&self) -> EngineTelemetrySnapshot {
        let mic = MicTelemetry {
            input: MeterReading {
                peak_db: f32::from_bits(self.in_peak_db.load(Ordering::Relaxed)),
                rms_db: f32::from_bits(self.in_rms_db.load(Ordering::Relaxed)),
            },
            output: MeterReading {
                peak_db: f32::from_bits(self.out_peak_db.load(Ordering::Relaxed)),
                rms_db: f32::from_bits(self.out_rms_db.load(Ordering::Relaxed)),
            },
            gate_reduction_db: f32::from_bits(self.gate_gr_db.load(Ordering::Relaxed)),
            comp_reduction_db: f32::from_bits(self.comp_gr_db.load(Ordering::Relaxed)),
            limiter_reduction_db: f32::from_bits(self.lim_gr_db.load(Ordering::Relaxed)),
        };

        EngineTelemetrySnapshot {
            frame: TelemetryFrame {
                mic,
                vad_probability: f32::from_bits(self.vad_probability.load(Ordering::Relaxed)),
                output: OutputTelemetry::default(),
                dsp_cpu_pct: f32::from_bits(self.dsp_cpu_pct.load(Ordering::Relaxed)),
            },
            frames_processed: self.frames_processed.load(Ordering::Relaxed),
            render_underruns: self.render_underruns.load(Ordering::Relaxed),
            render_drift_drops: self.render_drift_drops.load(Ordering::Relaxed),
            capture_overruns: self.capture_overruns.load(Ordering::Relaxed),
        }
    }
}
