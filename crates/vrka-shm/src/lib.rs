//! Shared-memory IPC transport layer for `vrka-vla`.
//!
//! By default this crate compiles as `#![no_std]`. Enable the `std` Cargo feature only in
//! cold-path initialization binaries that map POSIX shared-memory segments via `mmap`.

#![cfg_attr(not(feature = "std"), no_std)]

use core::cell::Cell;
use core::marker::PhantomData;
use core::mem::{align_of, size_of};
use core::sync::atomic::{fence, AtomicU16, AtomicU32, AtomicU64, Ordering};
pub use vrka_abi::{ActionChunkSlot, ShmSlotHeader, VrkaError, CACHE_LINE_BYTES};

const _: () = {
    assert!(size_of::<u64>() == size_of::<AtomicU64>());
    assert!(align_of::<u64>() == align_of::<AtomicU64>());
    assert!(size_of::<u32>() == size_of::<AtomicU32>());
    assert!(align_of::<u32>() == align_of::<AtomicU32>());
    assert!(size_of::<f32>() == size_of::<AtomicU32>());
    assert!(align_of::<f32>() == align_of::<AtomicU32>());
    assert!(size_of::<u16>() == size_of::<AtomicU16>());
    assert!(align_of::<u16>() == align_of::<AtomicU16>());
};

/// Stores payload fields using `Ordering::Relaxed` atomic writes.
///
/// # Safety
/// Caller must hold exclusive writer ownership over `slot` and bracket this call with
/// Seqlock odd/even sequence updates and `Ordering::Release` fences.
unsafe fn store_payload_relaxed(slot: *mut ActionChunkSlot, chunk: &ActionChunkSlot) {
    // SAFETY: Each field pointer is derived from a valid, 64-byte-aligned `ActionChunkSlot`
    // (`#[repr(C, align(64))]`) and cast to an atomic of identical size and alignment (asserted above).
    unsafe {
        (*core::ptr::addr_of_mut!((*slot).header.epoch).cast::<AtomicU64>())
            .store(chunk.header.epoch, Ordering::Relaxed);
        (*core::ptr::addr_of_mut!((*slot).header.timestamp_ns).cast::<AtomicU64>())
            .store(chunk.header.timestamp_ns, Ordering::Relaxed);
        (*core::ptr::addr_of_mut!((*slot).header.flags).cast::<AtomicU32>())
            .store(chunk.header.flags, Ordering::Relaxed);
        (*core::ptr::addr_of_mut!((*slot).chunk_ttl).cast::<AtomicU16>())
            .store(chunk.chunk_ttl, Ordering::Relaxed);
        (*core::ptr::addr_of_mut!((*slot).cmd_vel).cast::<AtomicU32>())
            .store(chunk.cmd_vel.to_bits(), Ordering::Relaxed);
    }
}

/// Loads payload fields using `Ordering::Relaxed` atomic reads.
///
/// # Safety
/// Caller must bracket this call with `Ordering::Acquire` sequence load and fence checks and
/// discard `out` if the sequence number changed.
unsafe fn load_payload_relaxed(slot: *const ActionChunkSlot, out: &mut ActionChunkSlot) {
    // SAFETY: Each field pointer is derived from a valid, 64-byte-aligned `ActionChunkSlot`
    // (`#[repr(C, align(64))]`) and cast to an atomic of identical size and alignment (asserted above).
    unsafe {
        out.header.epoch = (*core::ptr::addr_of!((*slot).header.epoch).cast::<AtomicU64>())
            .load(Ordering::Relaxed);
        out.header.timestamp_ns = (*core::ptr::addr_of!((*slot).header.timestamp_ns)
            .cast::<AtomicU64>())
        .load(Ordering::Relaxed);
        out.header.flags = (*core::ptr::addr_of!((*slot).header.flags).cast::<AtomicU32>())
            .load(Ordering::Relaxed);
        out.chunk_ttl =
            (*core::ptr::addr_of!((*slot).chunk_ttl).cast::<AtomicU16>()).load(Ordering::Relaxed);
        out.cmd_vel = f32::from_bits(
            (*core::ptr::addr_of!((*slot).cmd_vel).cast::<AtomicU32>()).load(Ordering::Relaxed),
        );
    }
}

/// Configuration descriptor for a shared-memory region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShmRegionDescriptor {
    /// Total byte capacity of the shared memory region (must be a multiple of [`CACHE_LINE_BYTES`]).
    pub capacity_bytes: usize,
}

impl ShmRegionDescriptor {
    /// Returns `true` if `capacity_bytes` is non-zero and cache-line aligned.
    #[must_use]
    pub const fn is_aligned(&self) -> bool {
        self.capacity_bytes > 0 && self.capacity_bytes.is_multiple_of(CACHE_LINE_BYTES)
    }
}

/// Single-writer Seqlock IPC channel.
///
/// # Single-Writer Contract
/// The Seqlock protocol strictly requires a single exclusive writer for a given
/// [`ActionChunkSlot`]. Within a single process, this is enforced by exclusive `&'a mut`
/// borrowing and `!Sync` ownership (`PhantomData<Cell<()>>`). Across OS processes sharing an
/// `mmap`-backed region, the caller must guarantee that at most one process constructs a
/// [`SeqlockWriter`] over the underlying slot at any time.
pub struct SeqlockWriter<'a> {
    slot: &'a mut ActionChunkSlot,
    _not_sync: PhantomData<Cell<()>>,
}

impl<'a> SeqlockWriter<'a> {
    /// Creates a writer wrapping an exclusively borrowed action chunk slot.
    ///
    /// Callers mapping shared memory across processes must ensure no other process holds a
    /// concurrent writer to the same slot.
    #[must_use]
    pub fn new(slot: &'a mut ActionChunkSlot) -> Self {
        Self {
            slot,
            _not_sync: PhantomData,
        }
    }

    /// Writes an action chunk into the shared memory slot.
    ///
    /// Requires exclusive `&mut self` access; concurrent writers to the same underlying shared
    /// memory slot are undefined behavior for the Seqlock protocol.
    ///
    /// # Errors
    /// Returns [`VrkaError::InvalidVelocity`] if chunk is invalid.
    pub fn write_chunk(&mut self, chunk: &ActionChunkSlot) -> Result<(), VrkaError> {
        if !chunk.is_valid() {
            return Err(VrkaError::InvalidVelocity);
        }

        let slot_ptr = core::ptr::from_mut(self.slot);
        // SAFETY: `slot_ptr` points to a valid, 64-byte-aligned `ActionChunkSlot`; `u64` and
        // `AtomicU64` have identical size and alignment (statically asserted above).
        let seq_atomic =
            unsafe { &*(core::ptr::addr_of_mut!((*slot_ptr).header.sequence).cast::<AtomicU64>()) };

        // WriteBegin: publish odd sequence number before payload stores.
        let seq = seq_atomic.load(Ordering::Relaxed);
        seq_atomic.store(seq.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);

        // SAFETY: Exclusive writer ownership holds and sequence is odd behind a Release fence.
        unsafe { store_payload_relaxed(slot_ptr, chunk) };

        // WriteCommit: flush payload stores before publishing even sequence number.
        fence(Ordering::Release);
        seq_atomic.store(seq.wrapping_add(2), Ordering::Relaxed);

        Ok(())
    }
}

/// Wait-free non-spinning Seqlock IPC reader.
pub struct SeqlockReader<'a> {
    slot: &'a ActionChunkSlot,
}

impl<'a> SeqlockReader<'a> {
    /// Creates a reader wrapping a shared action chunk slot.
    #[must_use]
    pub const fn new(slot: &'a ActionChunkSlot) -> Self {
        Self { slot }
    }

    /// Reads an action chunk from shared memory without spinning.
    ///
    /// # Errors
    /// Returns [`VrkaError::TornRead`] on sequence mismatch or odd sequence, or [`VrkaError::InvalidTtl`].
    pub fn read_chunk(&self, out: &mut ActionChunkSlot) -> Result<(), VrkaError> {
        let slot_ptr = core::ptr::from_ref(self.slot);
        // SAFETY: `slot_ptr` points to a valid, 64-byte-aligned `ActionChunkSlot`; `u64` and
        // `AtomicU64` have identical size and alignment (statically asserted above).
        let seq_atomic =
            unsafe { &*(core::ptr::addr_of!((*slot_ptr).header.sequence).cast::<AtomicU64>()) };

        let seq_before = seq_atomic.load(Ordering::Acquire);
        if seq_before % 2 != 0 {
            return Err(VrkaError::TornRead);
        }

        out.header.sequence = seq_before;
        // SAFETY: `seq_before` was loaded with Acquire; payload reads are Relaxed atomics and
        // will be validated by the trailing Acquire fence + `seq_after` equality check.
        unsafe { load_payload_relaxed(slot_ptr, out) };

        fence(Ordering::Acquire);
        let seq_after = seq_atomic.load(Ordering::Relaxed);
        if seq_before != seq_after {
            return Err(VrkaError::TornRead);
        }

        if out.chunk_ttl == 0 {
            return Err(VrkaError::InvalidTtl);
        }

        Ok(())
    }
}
