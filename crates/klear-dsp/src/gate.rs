//! Hysteresis noise gate with attack, hold, release, smooth bypass, and floor attenuation.

use serde::{Deserialize, Serialize};

use crate::math::{db_to_linear, linear_to_db, safe_clamp, sanitize_sample, time_constant_coeff};

/// Parameters for [`NoiseGate`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NoiseGateParams {
    /// Whether the gate is active.
    pub enabled: bool,
    /// Level (dBFS) above which the gate opens (e.g., `-40.0`).
    pub open_threshold_db: f32,
    /// Level (dBFS) below which the gate begins closing (hysteresis, e.g., `-46.0`).
    pub close_threshold_db: f32,
    /// Attack time in milliseconds (e.g., `4.0`).
    pub attack_ms: f32,
    /// Hold time in milliseconds before closing after signal drops (e.g., `80.0`).
    pub hold_ms: f32,
    /// Release time in milliseconds (e.g., `150.0`).
    pub release_ms: f32,
    /// Attenuation floor in dB when closed (e.g., `-60.0` or `-96.0`).
    pub range_db: f32,
}

impl Default for NoiseGateParams {
    fn default() -> Self {
        Self {
            enabled: true,
            open_threshold_db: -42.0,
            close_threshold_db: -48.0,
            attack_ms: 4.0,
            hold_ms: 80.0,
            release_ms: 150.0,
            range_db: -60.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GateState {
    Closed,
    Open,
    Hold,
}

/// Real-time noise gate with hysteresis to prevent rapid chattering around the threshold.
#[derive(Debug, Clone)]
pub struct NoiseGate {
    params: NoiseGateParams,
    sample_rate: f32,
    state: GateState,
    env: f32,
    gain: f32,
    hold_counter: u32,
    hold_samples: u32,
    open_thresh_lin: f32,
    close_thresh_lin: f32,
    floor_gain: f32,
    env_attack_coeff: f32,
    env_release_coeff: f32,
    gain_attack_coeff: f32,
    gain_release_coeff: f32,
}

impl NoiseGate {
    /// Creates a new noise gate at `sample_rate`.
    #[must_use]
    pub fn new(sample_rate: f32, params: NoiseGateParams) -> Self {
        let mut gate = Self {
            params,
            sample_rate: safe_clamp(sample_rate, 8_000.0, 384_000.0, 48_000.0),
            state: GateState::Closed,
            env: 0.0,
            gain: 1.0,
            hold_counter: 0,
            hold_samples: 0,
            open_thresh_lin: 0.0,
            close_thresh_lin: 0.0,
            floor_gain: 0.0,
            env_attack_coeff: 0.0,
            env_release_coeff: 0.0,
            gain_attack_coeff: 0.0,
            gain_release_coeff: 0.0,
        };
        gate.recompute();
        gate.gain = if params.enabled { gate.floor_gain } else { 1.0 };
        gate
    }

    /// Updates gate parameters without allocating.
    pub fn set_params(&mut self, params: NoiseGateParams) {
        self.params = params;
        self.recompute();
    }

    /// Updates sample rate and recalculates time constants.
    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sample_rate = safe_clamp(sample_rate, 8_000.0, 384_000.0, 48_000.0);
        self.recompute();
    }

    /// Resets envelope and state.
    pub fn reset(&mut self) {
        self.state = GateState::Closed;
        self.env = 0.0;
        self.hold_counter = 0;
        self.gain = if self.params.enabled {
            self.floor_gain
        } else {
            1.0
        };
    }

    /// Current attenuation applied by the gate in dB (`<= 0.0`).
    #[inline]
    #[must_use]
    pub fn gain_reduction_db(&self) -> f32 {
        if !self.params.enabled && (self.gain - 1.0).abs() < 1.0e-5 {
            return 0.0;
        }
        linear_to_db(self.gain).min(0.0)
    }

    /// Processes a single sample in place with smooth enable/disable transitions.
    #[inline]
    pub fn process_sample(&mut self, sample: f32) -> f32 {
        let x = sanitize_sample(sample);
        if !self.params.enabled {
            if (self.gain - 1.0).abs() < 1.0e-6 {
                self.gain = 1.0;
                return x;
            }
            self.gain = sanitize_sample(1.0 + self.gain_attack_coeff * (self.gain - 1.0));
            return sanitize_sample(x * self.gain);
        }

        let level = x.abs();
        let env_coeff = if level > self.env {
            self.env_attack_coeff
        } else {
            self.env_release_coeff
        };
        self.env = sanitize_sample(level + env_coeff * (self.env - level));

        match self.state {
            GateState::Closed => {
                if self.env >= self.open_thresh_lin {
                    self.state = GateState::Open;
                    self.hold_counter = self.hold_samples;
                }
            }
            GateState::Open => {
                if self.env < self.close_thresh_lin {
                    self.state = GateState::Hold;
                    self.hold_counter = self.hold_samples;
                }
            }
            GateState::Hold => {
                if self.env >= self.close_thresh_lin {
                    self.state = GateState::Open;
                } else if self.hold_counter > 0 {
                    self.hold_counter -= 1;
                } else {
                    self.state = GateState::Closed;
                }
            }
        }

        let target_gain = match self.state {
            GateState::Open | GateState::Hold => 1.0,
            GateState::Closed => self.floor_gain,
        };
        let coeff = if target_gain > self.gain {
            self.gain_attack_coeff
        } else {
            self.gain_release_coeff
        };
        self.gain = sanitize_sample(target_gain + coeff * (self.gain - target_gain));
        sanitize_sample(x * self.gain)
    }

    /// Processes a buffer of samples in place.
    #[inline]
    pub fn process_block(&mut self, samples: &mut [f32]) {
        if !self.params.enabled && (self.gain - 1.0).abs() < 1.0e-6 {
            self.gain = 1.0;
            for sample in samples.iter_mut() {
                *sample = sanitize_sample(*sample);
            }
            return;
        }
        for sample in samples.iter_mut() {
            *sample = self.process_sample(*sample);
        }
    }

    fn recompute(&mut self) {
        let sr = safe_clamp(self.sample_rate, 8_000.0, 384_000.0, 48_000.0);
        let open_db = safe_clamp(self.params.open_threshold_db, -96.0, 0.0, -42.0);
        let close_db = safe_clamp(self.params.close_threshold_db, -96.0, open_db, open_db);
        let range_db = safe_clamp(self.params.range_db, -120.0, 0.0, -60.0);
        let hold_ms = safe_clamp(self.params.hold_ms, 0.0, 2_000.0, 80.0);
        let attack_ms = safe_clamp(self.params.attack_ms, 0.2, 200.0, 4.0);
        let release_ms = safe_clamp(self.params.release_ms, 5.0, 2_000.0, 150.0);

        self.open_thresh_lin = db_to_linear(open_db);
        self.close_thresh_lin = db_to_linear(close_db);
        self.floor_gain = db_to_linear(range_db);
        self.hold_samples = ((hold_ms * 0.001) * sr) as u32;

        self.env_attack_coeff = time_constant_coeff(1.0, sr);
        self.env_release_coeff = time_constant_coeff(25.0, sr);
        self.gain_attack_coeff = time_constant_coeff(attack_ms, sr);
        self.gain_release_coeff = time_constant_coeff(release_ms, sr);
    }
}
