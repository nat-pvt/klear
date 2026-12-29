//! Real-time audio invariants for `klear-ai`:
//! - Strict zero heap allocation inside `RnnoiseDenoiser::process_frame` (from the very first frame)
//! - Strict zero heap allocation inside `DenoiserEngine::process_block` (aligned & unaligned blocks)
//! - Strict zero heap allocation during live `set_mode` transitions and full `MicChain` integration

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use klear_ai::{AI_FRAME_SIZE, Denoiser, DenoiserEngine, DenoiserMode, RnnoiseDenoiser};
use klear_dsp::{MicChain, MicChainConfig};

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
fn rnnoise_and_engine_perform_zero_heap_allocations_from_first_frame() {
    let mut direct = RnnoiseDenoiser::new();
    let mut engine = DenoiserEngine::new(DenoiserMode::Rnnoise);
    let mut mic = MicChain::new(48_000.0, MicChainConfig::default());

    let mut frame = [0.0_f32; AI_FRAME_SIZE];
    let mut unaligned = [0.0_f32; 256];

    ALLOC_COUNT_THIS_THREAD.with(|c| c.set(0));
    COUNTING_THIS_THREAD.with(|c| c.set(true));

    // Verify very first frame allocates zero bytes thanks to eager off-RT warmup
    for i in 0..30_u32 {
        for (idx, s) in frame.iter_mut().enumerate() {
            *s = ((i as f32 * 480.0 + idx as f32) * 0.04).sin() * 0.2;
        }
        let vad_direct = direct.process_frame(&mut frame);
        assert!((0.0..=1.0).contains(&vad_direct));

        let _ = mic.process_block_with_denoiser(&mut frame, |buf| {
            let _ = engine.process_block(buf);
        });
    }

    // Exercise live RT mode transitions + non-480 host buffers without allocating
    engine.set_mode(DenoiserMode::Bypass);
    let _ = engine.process_block(&mut unaligned);
    engine.set_mode(DenoiserMode::DeepFilter3);
    for _ in 0..10 {
        for (idx, s) in unaligned.iter_mut().enumerate() {
            *s = (idx as f32 * 0.07).sin() * 0.15;
        }
        let _ = engine.process_block(&mut unaligned);
    }
    engine.set_mode(DenoiserMode::Rnnoise);
    let _ = engine.process_block(&mut frame);

    COUNTING_THIS_THREAD.with(|c| c.set(false));
    let allocs = ALLOC_COUNT_THIS_THREAD.with(Cell::get);
    assert_eq!(
        allocs, 0,
        "real-time AI denoiser loop allocated {allocs} times"
    );
}
