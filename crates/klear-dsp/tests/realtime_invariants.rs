//! Real-time audio invariants for `klear-dsp`:
//! - Strict zero heap allocation during audio processing
//! - Zero `NaN` / `Inf` propagation under adversarial inputs
//! - Strict brickwall ceiling enforcement
//! - Biquad frequency response accuracy

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use klear_dsp::{
    Biquad, BiquadParams, MicChain, MicChainConfig, OutputChain, OutputChainConfig, db_to_linear,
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
    let mut mic = MicChain::new(48_000.0, MicChainConfig::default());
    let mut out = OutputChain::new(48_000.0, OutputChainConfig::default());
    let mut mono = [0.0_f32; 480];
    let mut stereo = [0.0_f32; 960];

    // Warm up once before arming per-thread allocator guard
    let _ = mic.process_block(&mut mono);
    let _ = out.process_interleaved(&mut stereo);

    ALLOC_COUNT_THIS_THREAD.with(|c| c.set(0));
    COUNTING_THIS_THREAD.with(|c| c.set(true));

    for block in 0..100_u32 {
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
        limiter: klear_dsp::LimiterParams {
            ceiling_db: -1.0,
            ..klear_dsp::LimiterParams::mic_default()
        },
        ..MicChainConfig::default()
    };

    let mut mic = MicChain::new(48_000.0, cfg);
    let ceiling = db_to_linear(-1.0) + 1.0e-5;

    let mut buf = [0.0_f32; 480];
    buf[0] = f32::NAN;
    buf[1] = f32::INFINITY;
    buf[2] = f32::NEG_INFINITY;
    for sample in &mut buf[3..] {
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
fn output_chain_auto_preamp_compensates_eq_boost() {
    let mut eq_bands = OutputChainConfig::default().eq_bands;
    eq_bands[0] = BiquadParams::peak(100.0, 8.0, 1.0);
    let cfg = OutputChainConfig {
        auto_preamp: true,
        eq_bands,
        ..OutputChainConfig::default()
    };

    let out = OutputChain::new(48_000.0, cfg);
    assert!(
        out.effective_preamp_db() <= -8.0,
        "auto preamp should compensate +8 dB boost, got {}",
        out.effective_preamp_db()
    );
    let total_at_100 = out.response_db(100.0);
    assert!(
        total_at_100 <= 0.0,
        "combined response at peak should stay <= 0 dB, got {total_at_100}"
    );
}
