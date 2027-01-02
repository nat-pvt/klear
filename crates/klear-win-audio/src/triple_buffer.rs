//! Wait-free, zero-allocation triple buffer for passing live configuration snapshots
//! from control threads to real-time audio threads without locks.

use std::cell::UnsafeCell;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

/// Flag bit indicating that the writer published a newer snapshot in the shared slot.
const DIRTY_BIT: u8 = 0b100;
const INDEX_MASK: u8 = 0b011;

struct TripleBufferShared<T> {
    slots: [UnsafeCell<T>; 3],
    /// Encodes `(dirty_bit | shared_slot_index)` where `shared_slot_index` is in `0..=2`.
    shared_state: AtomicU8,
}

// SAFETY: The writer exclusively mutates `slots[write_idx]`, the reader exclusively reads
// `slots[read_idx]`, and `shared_state` stores the third index with `AcqRel` publication
// ordering. Because `{write_idx, read_idx, shared_state & INDEX_MASK}` is always a
// permutation of `{0, 1, 2}`, concurrent reads and writes never alias the same slot.
unsafe impl<T: Send> Sync for TripleBufferShared<T> {}
// SAFETY: `T: Send` allows transferring ownership of the three pre-allocated slots across threads.
unsafe impl<T: Send> Send for TripleBufferShared<T> {}

/// Writer half of a wait-free triple buffer (`!Clone` enforces single writer).
pub struct TripleWriter<T> {
    shared: Arc<TripleBufferShared<T>>,
    write_idx: u8,
}

/// Reader half of a wait-free triple buffer (`!Clone` enforces single reader).
pub struct TripleReader<T> {
    shared: Arc<TripleBufferShared<T>>,
    read_idx: u8,
}

impl<T: fmt::Debug> fmt::Debug for TripleWriter<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TripleWriter")
            .field("write_idx", &self.write_idx)
            .finish_non_exhaustive()
    }
}

impl<T: fmt::Debug> fmt::Debug for TripleReader<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TripleReader")
            .field("read_idx", &self.read_idx)
            .finish_non_exhaustive()
    }
}

/// Allocates a wait-free triple buffer initialized with `initial` in all three slots.
#[must_use]
pub fn triple_buffer<T: Clone + Send>(initial: T) -> (TripleWriter<T>, TripleReader<T>) {
    let shared = Arc::new(TripleBufferShared {
        slots: [
            UnsafeCell::new(initial.clone()),
            UnsafeCell::new(initial.clone()),
            UnsafeCell::new(initial),
        ],
        // Initial permutation: read_idx = 0, shared = 1 (clean), write_idx = 2.
        shared_state: AtomicU8::new(1),
    });

    (
        TripleWriter {
            shared: Arc::clone(&shared),
            write_idx: 2,
        },
        TripleReader {
            shared,
            read_idx: 0,
        },
    )
}

impl<T: Send> TripleWriter<T> {
    /// Publishes `value` wait-free without locking or allocating.
    #[inline]
    pub fn publish(&mut self, value: T) {
        let idx = usize::from(self.write_idx);
        // SAFETY: `self.write_idx` is exclusively owned by `TripleWriter` (never equal to
        // `reader.read_idx` or `shared_state & INDEX_MASK`), and `TripleWriter` is `!Clone`.
        unsafe {
            *self.shared.slots[idx].get() = value;
        }
        let prev = self
            .shared
            .shared_state
            .swap(self.write_idx | DIRTY_BIT, Ordering::AcqRel);
        self.write_idx = prev & INDEX_MASK;
    }
}

impl<T: Send> TripleReader<T> {
    /// Polls for a newly published snapshot without locking or allocating.
    ///
    /// Returns `true` if a fresh snapshot was swapped into the reader's active slot.
    #[inline]
    pub fn poll_update(&mut self) -> bool {
        if (self.shared.shared_state.load(Ordering::Relaxed) & DIRTY_BIT) == 0 {
            return false;
        }
        let prev = self
            .shared
            .shared_state
            .swap(self.read_idx, Ordering::AcqRel);
        self.read_idx = prev & INDEX_MASK;
        true
    }

    /// Borrows the current snapshot owned by the reader.
    #[inline]
    #[must_use]
    pub fn current(&self) -> &T {
        let idx = usize::from(self.read_idx);
        // SAFETY: `self.read_idx` is exclusively owned by `TripleReader` (never equal to
        // `writer.write_idx` or `shared_state & INDEX_MASK`), and `TripleReader` is `!Clone`.
        unsafe { &*self.shared.slots[idx].get() }
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn triple_buffer_transfers_latest_values_wait_free_across_threads() {
        let (mut tx, mut rx) = triple_buffer(0_u64);
        assert_eq!(*rx.current(), 0);
        assert!(!rx.poll_update());

        let producer = thread::spawn(move || {
            for v in 1..=50_000_u64 {
                tx.publish(v);
            }
        });

        let mut last = 0_u64;
        while last < 50_000 {
            if rx.poll_update() {
                let current = *rx.current();
                assert!(
                    current >= last,
                    "triple buffer observed non-monotonic value: {current} < {last}"
                );
                last = current;
            } else {
                thread::yield_now();
            }
        }

        producer.join().expect("producer thread panicked");
        assert_eq!(last, 50_000);
    }
}
