//! Real-time audio invariants for `klear-dsp`:
//! - Strict zero heap allocation during audio processing (including live parameter & bypass updates)
//! - Zero `NaN` / `Inf` propagation or panics under adversarial inputs and `NaN` parameters
//! - Strict brickwall ceiling enforcement
//! - Click-free smooth transitions on EQ and bypass updates
//! - Biquad frequency response and high-Q auto-preamp accuracy

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use klear_dsp::{
    Biquad, BiquadParams, BrickwallLimiter, Compressor, CompressorParams, LimiterParams, MicChain,
    MicChainConfig, NoiseGate, NoiseGateParams, OutputChain, OutputChainConfig, ParametricEq,
    db_to_linear,
};

struct CountingAllocator;

thread_local! {
    static COUNTING_THIS_THREAD: Cell<bool> = const { Cell::new(false) };
    static ALLOC_COUNT_THIS_THREAD: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: Delegates directly to `System` allocator while counting allocations only on the armed thread.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let is_counting = COUNTING_THIS_THREAD.try_with(Cell::get).unwrap_or(false);
        if is_counting {
            let _ = ALLOC_COUNT_THIS_THREAD.try_with(|c| c.set(c.get() + 1));
        }
        // SAFETY: Caller upholds `GlobalAlloc::alloc` contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Caller upholds `GlobalAlloc::dealloc` contract.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[test]
fn dsp_chains_perform_zero_heap_allocations_in_realtime_loop() {
    let mut mic_cfg = MicChainConfig::default();
    let mut out_cfg = OutputChainConfig::default();
    out_cfg.eq_bands[0] = BiquadParams::low_shelf(105.0, 4.5, 0.71);
    out_cfg.eq_bands[4] = BiquadParams::peak(3_200.0, 3.0, 1.5);

    let mut mic = MicChain::new(48_000.0, mic_cfg.clone());
    let mut out = OutputChain::new(48_000.0, out_cfg.clone());
    let mut mono = [0.0_f32; 480];
    let mut stereo = [0.0_f32; 960];

    // Warm up once before arming per-thread allocator guard
    let _ = mic.process_block(&mut mono);
    let _ = out.process_interleaved(&mut stereo);

    ALLOC_COUNT_THIS_THREAD.with(|c| c.set(0));
    COUNTING_THIS_THREAD.with(|c| c.set(true));

    for block in 0..100_u32 {
        // Exercise live parameter updates & bypass toggles inside the RT loop
        if block == 20 {
            mic_cfg.bypass = true;
            out_cfg.bypass = true;
            mic.set_config(mic_cfg.clone());
            out.set_config(out_cfg.clone());
        } else if block == 40 {
            mic_cfg.bypass = false;
            out_cfg.bypass = false;
            out_cfg.eq_bands[4] = BiquadParams::peak(4_000.0, -3.0, 2.0);
            mic.set_config(mic_cfg.clone());
            out.set_config(out_cfg.clone());
        }

        for (i, sample) in mono.iter_mut().enumerate() {
            let phase = (block as f32 * 480.0 + i as f32) * 0.05;
            *sample = phase.sin() * 0.25;
        }
        let _ = mic.process_block(&mut mono);

        for (i, sample) in stereo.iter_mut().enumerate() {
            *sample = ((i as f32) * 0.03).sin() * 0.3;
        }
        let _ = out.process_interleaved(&mut stereo);
    }

    COUNTING_THIS_THREAD.with(|c| c.set(false));
    let allocs = ALLOC_COUNT_THIS_THREAD.with(Cell::get);
    assert_eq!(allocs, 0, "real-time DSP loop allocated {allocs} times");
}

#[test]
fn mic_chain_sanitizes_nan_inf_and_enforces_brickwall_ceiling() {
    let cfg = MicChainConfig {
        output_gain_db: 18.0, // Deliberately overdrive into limiter
        limiter: LimiterParams {
            ceiling_db: -1.0,
            ..LimiterParams::mic_default()
        },
        ..MicChainConfig::default()
    };

    let mut mic = MicChain::new(48_000.0, cfg);
    let ceiling = db_to_linear(-1.0) + 1.0e-5;

    let mut buf = [0.0_f32; 480];
    buf[0] = f32::NAN;
    buf[1] = f32::INFINITY;
    buf[2] = f32::NEG_INFINITY;
    buf[3] = 1.0e38; // Extreme finite overflow probe
    for sample in &mut buf[4..] {
        *sample = 16.0; // +24 dBFS extreme impulse
    }

    let telemetry = mic.process_block(&mut buf);
    assert!(telemetry.output.peak_db.is_finite());

    for (idx, &sample) in buf.iter().enumerate() {
        assert!(sample.is_finite(), "non-finite sample at index {idx}");
        assert!(
            sample.abs() <= ceiling,
            "sample {sample} at index {idx} exceeded brickwall ceiling {ceiling}"
        );
    }
}

#[test]
fn adversarial_nan_parameters_never_panic_or_emit_non_finite_audio() {
    let bad_gate = NoiseGateParams {
        enabled: true,
        open_threshold_db: f32::NAN,
        close_threshold_db: f32::NAN,
        attack_ms: f32::INFINITY,
        hold_ms: f32::NEG_INFINITY,
        release_ms: f32::NAN,
        range_db: f32::NAN,
    };
    let bad_comp = CompressorParams {
        enabled: true,
        threshold_db: f32::NAN,
        ratio: f32::NAN,
        knee_db: f32::INFINITY,
        attack_ms: f32::NAN,
        release_ms: f32::NAN,
        makeup_gain_db: f32::NAN,
    };
    let bad_lim = LimiterParams {
        enabled: true,
        ceiling_db: f32::NAN,
        release_ms: f32::NAN,
    };
    let bad_eq = BiquadParams {
        enabled: true,
        filter_type: klear_dsp::FilterType::Peak,
        freq_hz: f32::NAN,
        gain_db: f32::INFINITY,
        q: f32::NAN,
    };

    let cfg = MicChainConfig {
        hpf_freq_hz: f32::NAN,
        gate: bad_gate,
        eq_bands: [bad_eq; 5],
        compressor: bad_comp,
        limiter: bad_lim,
        output_gain_db: f32::NAN,
        ..MicChainConfig::default()
    };

    let mut mic = MicChain::new(f32::NAN, cfg);
    let mut buf = [0.25_f32; 480];
    let _ = mic.process_block(&mut buf);
    assert!(buf.iter().all(|s| s.is_finite()));
}

#[test]
fn disabled_dynamics_blocks_still_sanitize_nan_and_inf() {
    let mut gate = NoiseGate::new(
        48_000.0,
        NoiseGateParams {
            enabled: false,
            ..NoiseGateParams::default()
        },
    );
    let mut comp = Compressor::new(
        48_000.0,
        CompressorParams {
            enabled: false,
            ..CompressorParams::default()
        },
    );
    let mut lim = BrickwallLimiter::new(
        48_000.0,
        LimiterParams {
            enabled: false,
            ..LimiterParams::mic_default()
        },
    );

    let mut b1 = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.25];
    gate.process_block(&mut b1);
    assert!(b1.iter().all(|s| s.is_finite()));

    let mut b2 = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.25];
    comp.process_block(&mut b2);
    assert!(b2.iter().all(|s| s.is_finite()));

    let mut b3 = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.25];
    lim.process_block(&mut b3);
    assert!(b3.iter().all(|s| s.is_finite()));
}

#[test]
fn biquad_peak_and_hpf_match_expected_frequency_response() {
    let sr = 48_000.0;
    let peak = Biquad::new(sr, BiquadParams::peak(1_000.0, 6.0, 1.41));
    let at_center = peak.coeffs().magnitude_db(1_000.0, sr);
    let far_away = peak.coeffs().magnitude_db(50.0, sr);
    assert!(
        (at_center - 6.0).abs() < 0.05,
        "expected ~+6 dB at 1 kHz, got {at_center}"
    );
    assert!(
        far_away.abs() < 0.2,
        "expected ~0 dB far from center, got {far_away}"
    );

    let hpf = Biquad::new(sr, BiquadParams::high_pass(80.0, 0.707));
    let sub_bass = hpf.coeffs().magnitude_db(20.0, sr);
    let vocal_mid = hpf.coeffs().magnitude_db(1_000.0, sr);
    assert!(
        sub_bass < -20.0,
        "80 Hz HPF should strongly attenuate 20 Hz, got {sub_bass}"
    );
    assert!(
        vocal_mid.abs() < 0.1,
        "80 Hz HPF should leave 1 kHz flat, got {vocal_mid}"
    );
}

#[test]
fn biquad_coefficient_ramp_remains_smooth_and_stable() {
    let sr = 48_000.0;
    let mut bq = Biquad::new(sr, BiquadParams::peak(1_000.0, 0.0, 1.0));
    let mut prev = 0.0_f32;

    // Warm up on a smooth 440 Hz tone
    for i in 0..480_u32 {
        let x = (i as f32 * 440.0 * core::f32::consts::TAU / sr).sin() * 0.25;
        prev = bq.process_sample(x);
    }

    // Dramatically jump EQ parameters mid-waveform
    bq.set_params(sr, BiquadParams::peak(440.0, 12.0, 8.0));

    let mut max_step = 0.0_f32;
    for i in 480..1_440_u32 {
        let x = (i as f32 * 440.0 * core::f32::consts::TAU / sr).sin() * 0.25;
        let y = bq.process_sample(x);
        assert!(y.is_finite());
        let step = (y - prev).abs();
        if step > max_step {
            max_step = step;
        }
        prev = y;
    }

    // Even with a +12 dB Q=8 resonance jump at signal frequency, ramped step stays bounded
    assert!(
        max_step < 0.25,
        "unexpected click/spike during biquad parameter ramp: max_step={max_step}"
    );
}

#[test]
fn output_chain_auto_preamp_compensates_narrow_high_q_peaks_and_sample_rate_change() {
    // Narrow Q=18 peak at an off-grid frequency (e.g., 3713 Hz)
    let mut eq_bands = OutputChainConfig::default().eq_bands;
    eq_bands[0] = BiquadParams::peak(3_713.0, 9.0, 18.0);
    let cfg = OutputChainConfig {
        auto_preamp: true,
        eq_bands,
        ..OutputChainConfig::default()
    };

    let mut out = OutputChain::new(48_000.0, cfg);
    assert!(
        out.effective_preamp_db() <= -9.0,
        "auto preamp should catch narrow Q=18 +9 dB peak, got {}",
        out.effective_preamp_db()
    );
    assert!(out.response_db(3_713.0) <= 0.0);

    // High-frequency boost near 18 kHz changes magnitude between 44.1 kHz and 96 kHz
    let mut hf_bands = OutputChainConfig::default().eq_bands;
    hf_bands[0] = BiquadParams::high_shelf(16_000.0, 8.0, 0.71);
    let eq_44 = ParametricEq::new(44_100.0, hf_bands);
    let eq_96 = ParametricEq::new(96_000.0, hf_bands);
    out.set_config(OutputChainConfig {
        auto_preamp: true,
        eq_bands: hf_bands,
        ..OutputChainConfig::default()
    });
    out.set_sample_rate(44_100.0);
    assert!((out.effective_preamp_db() - eq_44.recommended_preamp_db()).abs() < 1.0e-4);
    out.set_sample_rate(96_000.0);
    assert!((out.effective_preamp_db() - eq_96.recommended_preamp_db()).abs() < 1.0e-4);
}
