//! Lock-free, zero-allocation Single-Producer Single-Consumer (SPSC) ring buffer
//! with gentle clock-drift recentering for decoupling independent WASAPI clocks.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use klear_dsp::sanitize_sample;

/// Default ring buffer capacity (`8192` samples ≈ 170.7 ms at 48 kHz; must be power of two).
pub const DEFAULT_RING_CAPACITY: usize = 8_192;

/// Default target buffer cushion for render threads (`960` samples = 20 ms at 48 kHz).
pub const DEFAULT_TARGET_FILL_SAMPLES: usize = 960;

/// Default upper drift threshold before smoothly recentering (`2400` samples = 50 ms at 48 kHz).
pub const DEFAULT_HIGH_WATERMARK_SAMPLES: usize = 2_400;

/// Short linear ramp length used to prevent clicks on underrun or drift recentering.
const RECOVERY_RAMP_SAMPLES: usize = 48;

/// Outcome of a drift-managed consumer read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReadStats {
    /// Number of real samples popped from the ring buffer.
    pub samples_read: usize,
    /// `true` if the buffer ran dry during this read (padded smoothly to silence).
    pub underrun: bool,
    /// Number of excess samples dropped to counteract producer-faster clock drift.
    pub drift_dropped: usize,
}

#[derive(Debug)]
struct RingInner {
    /// Atomic `f32` bit slots allow wait-free SPSC access with zero `unsafe` code.
    buf: Box<[AtomicU32]>,
    mask: usize,
    /// Monotonically increasing write cursor (producer owns writes).
    write_pos: AtomicUsize,
    /// Monotonically increasing read cursor (consumer owns writes).
    read_pos: AtomicUsize,
}

impl RingInner {
    fn new(capacity: usize) -> Self {
        let cap = capacity.max(64).next_power_of_two();
        let mut vec = Vec::with_capacity(cap);
        for _ in 0..cap {
            vec.push(AtomicU32::new(0));
        }
        Self {
            buf: vec.into_boxed_slice(),
            mask: cap - 1,
            write_pos: AtomicUsize::new(0),
            read_pos: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn capacity(&self) -> usize {
        self.buf.len()
    }
}

/// Producer half of a lock-free SPSC `f32` audio ring buffer (`!Clone` enforces single producer).
#[derive(Debug)]
pub struct RingProducer {
    inner: Arc<RingInner>,
}

/// Consumer half of a lock-free SPSC `f32` audio ring buffer (`!Clone` enforces single consumer).
#[derive(Debug)]
pub struct RingConsumer {
    inner: Arc<RingInner>,
    last_sample: f32,
    needs_fade_in: bool,
}

/// Creates a pre-allocated lock-free SPSC audio ring buffer with power-of-two capacity.
#[must_use]
pub fn spsc_ring(capacity: usize) -> (RingProducer, RingConsumer) {
    let inner = Arc::new(RingInner::new(capacity));
    (
        RingProducer {
            inner: Arc::clone(&inner),
        },
        RingConsumer {
            inner,
            last_sample: 0.0,
            needs_fade_in: true,
        },
    )
}

impl RingProducer {
    /// Maximum number of samples the ring can hold simultaneously.
    #[inline]
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    /// Number of samples currently queued in the ring buffer.
    #[inline]
    #[must_use]
    pub fn available_read(&self) -> usize {
        let w = self.inner.write_pos.load(Ordering::Relaxed);
        let r = self.inner.read_pos.load(Ordering::Acquire);
        w.wrapping_sub(r)
    }

    /// Number of free slots available for writing.
    #[inline]
    #[must_use]
    pub fn available_write(&self) -> usize {
        self.capacity().saturating_sub(self.available_read())
    }

    /// Pushes as many samples from `src` as fit without blocking or allocating.
    ///
    /// Returns the number of samples written (if `< src.len()`, the ring was full).
    #[inline]
    pub fn push_slice(&mut self, src: &[f32]) -> usize {
        let w = self.inner.write_pos.load(Ordering::Relaxed);
        let r = self.inner.read_pos.load(Ordering::Acquire);
        let free = self.capacity().saturating_sub(w.wrapping_sub(r));
        let count = src.len().min(free);
        let mask = self.inner.mask;

        for (offset, &sample) in src[..count].iter().enumerate() {
            let slot_idx = w.wrapping_add(offset) & mask;
            if let Some(slot) = self.inner.buf.get(slot_idx) {
                slot.store(sanitize_sample(sample).to_bits(), Ordering::Relaxed);
            }
        }

        if count > 0 {
            self.inner
                .write_pos
                .store(w.wrapping_add(count), Ordering::Release);
        }
        count
    }
}

impl RingConsumer {
    /// Maximum number of samples the ring can hold simultaneously.
    #[inline]
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    /// Number of samples currently available to read.
    #[inline]
    #[must_use]
    pub fn available_read(&self) -> usize {
        let w = self.inner.write_pos.load(Ordering::Acquire);
        let r = self.inner.read_pos.load(Ordering::Relaxed);
        w.wrapping_sub(r)
    }

    /// Drops all currently buffered samples cleanly (real-time safe, zero allocations).
    #[inline]
    pub fn clear(&mut self) {
        let w = self.inner.write_pos.load(Ordering::Acquire);
        self.inner.read_pos.store(w, Ordering::Release);
        self.last_sample = 0.0;
        self.needs_fade_in = true;
    }

    /// Pops up to `dst.len()` samples directly into `dst` without padding.
    #[inline]
    pub fn pop_slice(&mut self, dst: &mut [f32]) -> usize {
        let w = self.inner.write_pos.load(Ordering::Acquire);
        let r = self.inner.read_pos.load(Ordering::Relaxed);
        let avail = w.wrapping_sub(r);
        let count = dst.len().min(avail);
        let mask = self.inner.mask;

        for (offset, out) in dst[..count].iter_mut().enumerate() {
            let slot_idx = r.wrapping_add(offset) & mask;
            let val = self
                .inner
                .buf
                .get(slot_idx)
                .map_or(0.0, |slot| f32::from_bits(slot.load(Ordering::Relaxed)));
            *out = sanitize_sample(val);
        }

        if count > 0 {
            self.last_sample = dst[count - 1];
            self.inner
                .read_pos
                .store(r.wrapping_add(count), Ordering::Release);
        }
        count
    }

    /// Pops exactly `dst.len()` samples for a real-time render callback with automatic
    /// clock-drift recentering and click-free underrun smoothing.
    ///
    /// * If queued depth exceeds `high_watermark`, skips surplus samples down to `target_fill`
    ///   and crossfades from the previous sample to avoid an audible click.
    /// * If queued depth is smaller than `dst.len()`, drains available samples and smoothly
    ///   ramps the remainder to silence, arming a fade-in when audio resumes.
    #[inline]
    pub fn read_with_drift_control(
        &mut self,
        dst: &mut [f32],
        target_fill: usize,
        high_watermark: usize,
    ) -> ReadStats {
        if dst.is_empty() {
            return ReadStats::default();
        }

        let target = target_fill.max(dst.len()).min(self.capacity() / 2);
        let high = high_watermark.max(target + dst.len()).min(self.capacity());

        let w = self.inner.write_pos.load(Ordering::Acquire);
        let mut r = self.inner.read_pos.load(Ordering::Relaxed);
        let mut avail = w.wrapping_sub(r);
        let mut drift_dropped = 0_usize;

        // Producer clock running faster than consumer: trim surplus back to target cushion.
        if avail > high {
            drift_dropped = avail.saturating_sub(target);
            r = r.wrapping_add(drift_dropped);
            avail = w.wrapping_sub(r);
            self.inner.read_pos.store(r, Ordering::Release);
        }

        // Cold start / post-underrun priming: wait until at least one requested block is ready
        // (up to target) before resuming playback so we don't chatter on single-sample jitter.
        if self.needs_fade_in && avail < dst.len() {
            dst.fill(0.0);
            self.last_sample = 0.0;
            return ReadStats {
                samples_read: 0,
                underrun: avail > 0,
                drift_dropped,
            };
        }

        let mask = self.inner.mask;
        let to_read = dst.len().min(avail);
        for (offset, out) in dst[..to_read].iter_mut().enumerate() {
            let slot_idx = r.wrapping_add(offset) & mask;
            let val = self
                .inner
                .buf
                .get(slot_idx)
                .map_or(0.0, |slot| f32::from_bits(slot.load(Ordering::Relaxed)));
            *out = sanitize_sample(val);
        }
        if to_read > 0 {
            self.inner
                .read_pos
                .store(r.wrapping_add(to_read), Ordering::Release);
        }

        // Crossfade from previous emitted sample when recentering or resuming from underrun.
        if (drift_dropped > 0 || self.needs_fade_in) && to_read > 0 {
            let ramp_len = RECOVERY_RAMP_SAMPLES.min(to_read);
            let start_sample = if self.needs_fade_in {
                0.0
            } else {
                self.last_sample
            };
            let inv = 1.0 / ramp_len as f32;
            for (i, sample) in dst[..ramp_len].iter_mut().enumerate() {
                let t = (i + 1) as f32 * inv;
                *sample = sanitize_sample(start_sample * (1.0 - t) + *sample * t);
            }
            self.needs_fade_in = false;
        }

        let underrun = to_read < dst.len();
        if underrun {
            let anchor = if to_read > 0 {
                dst[to_read - 1]
            } else {
                self.last_sample
            };
            let tail = &mut dst[to_read..];
            let ramp_len = RECOVERY_RAMP_SAMPLES.min(tail.len());
            if ramp_len > 0 && anchor.abs() > 1.0e-6 {
                let inv = 1.0 / ramp_len as f32;
                for (i, sample) in tail[..ramp_len].iter_mut().enumerate() {
                    let t = 1.0 - ((i + 1) as f32 * inv);
                    *sample = sanitize_sample(anchor * t);
                }
                tail[ramp_len..].fill(0.0);
            } else {
                tail.fill(0.0);
            }
            self.last_sample = 0.0;
            self.needs_fade_in = true;
        } else {
            self.last_sample = dst[dst.len() - 1];
        }

        ReadStats {
            samples_read: to_read,
            underrun,
            drift_dropped,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spsc_ring_preserves_sample_order_across_wraparound() {
        let (mut tx, mut rx) = spsc_ring(128);
        assert_eq!(tx.capacity(), 128);

        let mut sent = 0_u32;
        let mut received = 0_u32;
        let mut in_chunk = [0.0_f32; 45];
        let mut out_chunk = [0.0_f32; 45];

        for _ in 0..40 {
            for s in &mut in_chunk {
                *s = sent as f32 * 0.0001;
                sent += 1;
            }
            assert_eq!(tx.push_slice(&in_chunk), in_chunk.len());
            assert_eq!(rx.pop_slice(&mut out_chunk), out_chunk.len());
            for &s in &out_chunk {
                let expected = received as f32 * 0.0001;
                assert!((s - expected).abs() < 1.0e-6);
                received += 1;
            }
        }
    }

    #[test]
    fn drift_controller_recenters_excess_depth_and_handles_underrun_smoothly() {
        let (mut tx, mut rx) = spsc_ring(4_096);
        let fill = [0.25_f32; 3_000];
        assert_eq!(tx.push_slice(&fill), 3_000);

        let mut out = [0.0_f32; 480];
        let stats = rx.read_with_drift_control(&mut out, 960, 2_000);
        assert!(stats.drift_dropped > 0);
        assert!(!stats.underrun);
        assert_eq!(stats.samples_read, 480);
        assert!(out.iter().all(|s| s.is_finite()));

        // Drain past end to exercise smooth underrun ramp to 0.0
        let _ = rx.read_with_drift_control(&mut out, 960, 2_000);
        let stats2 = rx.read_with_drift_control(&mut out, 960, 2_000);
        assert!(stats2.underrun);
        assert!((out[out.len() - 1]).abs() < 1.0e-6);
    }
}
