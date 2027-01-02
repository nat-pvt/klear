//! Real-time audio invariants and Windows COM smoke tests for `klear-win-audio`:
//! - Strict zero heap allocation across `TripleBuffer`, `SpscRingBuffer`, drift control,
//!   channel extraction/expansion, `MicChain` + `DenoiserEngine`, and `AtomicTelemetry`
//! - Non-destructive Windows Core Audio enumeration & error-handling verification

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use klear_ai::{AI_FRAME_SIZE, DenoiserEngine, DenoiserMode};
use klear_dsp::{MicChain, MicChainConfig};
use klear_win_audio::channel::{expand_mono_to_interleaved, extract_mono};
use klear_win_audio::ringbuf::{
    DEFAULT_HIGH_WATERMARK_SAMPLES, DEFAULT_RING_CAPACITY, DEFAULT_TARGET_FILL_SAMPLES, spsc_ring,
};
use klear_win_audio::telemetry::AtomicTelemetry;
use klear_win_audio::triple_buffer::triple_buffer;
use klear_win_audio::{InputChannelMode, LiveMicParams, SidetoneSource};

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
fn realtime_audio_bridge_performs_zero_heap_allocations() {
    let mut params = LiveMicParams::default();
    let (mut writer, mut reader) = triple_buffer(params.clone());
    let (mut vc_tx, mut vc_rx) = spsc_ring(DEFAULT_RING_CAPACITY);
    let (mut st_tx, mut st_rx) = spsc_ring(DEFAULT_RING_CAPACITY);
    let telemetry = AtomicTelemetry::new();

    let mut mic = MicChain::new(48_000.0, MicChainConfig::default());
    let mut denoiser = DenoiserEngine::new(DenoiserMode::Rnnoise);

    let mut interleaved_in = [0.0_f32; AI_FRAME_SIZE * 2];
    let mut mono_raw = [0.0_f32; AI_FRAME_SIZE];
    let mut mono_proc = [0.0_f32; AI_FRAME_SIZE];
    let mut render_mono = [0.0_f32; AI_FRAME_SIZE];
    let mut stereo_out = [0.0_f32; AI_FRAME_SIZE * 2];
    let mut surround_out = [0.0_f32; AI_FRAME_SIZE * 6];

    ALLOC_COUNT_THIS_THREAD.with(|c| c.set(0));
    COUNTING_THIS_THREAD.with(|c| c.set(true));

    for block in 0..80_u32 {
        // Exercise live parameter hot-reload (bypass, denoiser, XLR channel, sidetone A/B)
        if block == 15 {
            params.input_channel_mode = InputChannelMode::LeftOnly;
            params.sidetone_source = SidetoneSource::Raw;
            params.mic.bypass = true;
            writer.publish(params.clone());
        } else if block == 30 {
            params.input_channel_mode = InputChannelMode::RightOnly;
            params.sidetone_source = SidetoneSource::Processed;
            params.mic.bypass = false;
            params.denoiser_mode = DenoiserMode::Bypass;
            writer.publish(params.clone());
        } else if block == 45 {
            params.input_channel_mode = InputChannelMode::MonoMix;
            params.denoiser_mode = DenoiserMode::Rnnoise;
            writer.publish(params.clone());
        }

        if reader.poll_update() {
            let p = reader.current();
            mic.set_config(p.mic.clone());
            denoiser.set_mode(p.denoiser_mode);
        }

        let current_mode = reader.current().input_channel_mode;
        for (i, pair) in interleaved_in.chunks_exact_mut(2).enumerate() {
            let x = ((block as f32 * 480.0 + i as f32) * 0.04).sin() * 0.25;
            pair[0] = x;
            pair[1] = x * 0.5;
        }

        let extracted = extract_mono(&interleaved_in, 2, current_mode, &mut mono_raw);
        assert_eq!(extracted, AI_FRAME_SIZE);
        mono_proc.copy_from_slice(&mono_raw);

        let mut vad = 1.0_f32;
        let mic_tel = mic.process_block_with_denoiser(&mut mono_proc, |buf| {
            vad = denoiser.process_block(buf);
        });
        telemetry.publish_mic(mic_tel, vad, 1.2);

        let _ = vc_tx.push_slice(&mono_proc);
        let st_src = match reader.current().sidetone_source {
            SidetoneSource::Processed => &mono_proc,
            SidetoneSource::Raw => &mono_raw,
        };
        let _ = st_tx.push_slice(st_src);

        // Deliberately skip reads for a few blocks to trigger drift recentering on block 60
        if !(50..58).contains(&block) {
            let vc_stats = vc_rx.read_with_drift_control(
                &mut render_mono,
                DEFAULT_TARGET_FILL_SAMPLES,
                DEFAULT_HIGH_WATERMARK_SAMPLES,
            );
            if vc_stats.underrun {
                telemetry.record_render_underrun();
            }
            telemetry.record_render_drift_drop(vc_stats.drift_dropped);
            let _ = expand_mono_to_interleaved(&render_mono, 1.0, 2, &mut stereo_out);

            let st_stats = st_rx.read_with_drift_control(
                &mut render_mono,
                DEFAULT_TARGET_FILL_SAMPLES,
                DEFAULT_HIGH_WATERMARK_SAMPLES,
            );
            if st_stats.underrun {
                telemetry.record_render_underrun();
            }
            let _ = expand_mono_to_interleaved(&render_mono, 0.8, 6, &mut surround_out);
        }
    }

    COUNTING_THIS_THREAD.with(|c| c.set(false));
    let allocs = ALLOC_COUNT_THIS_THREAD.with(Cell::get);
    assert_eq!(
        allocs, 0,
        "real-time WASAPI audio bridge allocated {allocs} times"
    );
    assert_eq!(telemetry.snapshot().frames_processed, 80);
}

#[cfg(windows)]
#[test]
fn windows_com_enumeration_and_guards_behave_cleanly() {
    use klear_win_audio::{
        AudioRoleScope, MicEngine, MicEngineConfig, WinAudioError, detect_virtual_cable_devices,
        list_app_sessions, list_input_devices, list_output_devices, set_default_device,
    };

    let inputs = list_input_devices().expect("input device enumeration should succeed on Windows");
    let outputs =
        list_output_devices().expect("output device enumeration should succeed on Windows");
    let _virtual_cables = detect_virtual_cable_devices(&outputs);

    // On headless or restricted runners (e.g. AppContainer / stopped Audiosrv),
    // `IAudioSessionManager2` activation may return E_ACCESSDENIED (0x80070005) or
    // AUDCLNT_E_SERVICE_NOT_RUNNING (0x88890010); otherwise verify every returned session.
    if !outputs.is_empty() {
        match list_app_sessions(None) {
            Ok(sessions) => {
                for s in &sessions {
                    assert!((0.0..=1.0).contains(&s.volume));
                    assert!((0.0..=1.0).contains(&s.peak));
                }
            }
            Err(WinAudioError::Os {
                code: 0x8007_0005 | 0x8889_0010,
                ..
            }) => {}
            Err(other) => panic!("unexpected per-app session enumeration error: {other}"),
        }
    }
    let _ = inputs;

    // Switching to a bogus device ID must return DeviceNotFound without altering Windows state.
    let err = set_default_device(
        "{0.0.0.00000000}.{00000000-0000-0000-0000-000000000000}",
        AudioRoleScope::All,
    )
    .unwrap_err();
    assert!(matches!(err, WinAudioError::DeviceNotFound { .. }));

    // MicEngine must reject identical virtual cable and sidetone endpoints.
    let dup_err = MicEngine::start(MicEngineConfig {
        virtual_cable_device_id: Some("same-endpoint".to_owned()),
        sidetone_device_id: Some("SAME-ENDPOINT".to_owned()),
        ..MicEngineConfig::default()
    })
    .unwrap_err();
    assert!(matches!(dup_err, WinAudioError::InvalidConfig { .. }));
}
