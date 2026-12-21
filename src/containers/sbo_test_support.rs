//! Values with observable behaviour for the tests of the small-buffer closure types.

use std::{
    alloc::{AllocError, Allocator, Global, Layout},
    ptr::NonNull,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

/// Needs a larger alignment than the inline bytes of the small-buffer types have.
#[repr(align(16))]
#[derive(Clone, Copy)]
pub(crate) struct OverAligned(pub(crate) u64);

/// Adds to a counter when it is dropped.
pub(crate) struct CountsDrops(pub(crate) Arc<AtomicUsize>);

impl Drop for CountsDrops {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// Counts its allocations and its deallocations.
pub(crate) struct CountingAllocator(pub(crate) Arc<[AtomicUsize; 2]>);

// SAFETY: the memory comes from `Global` and goes back to it with the same layout.
unsafe impl Allocator for CountingAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.0[0].fetch_add(1, Ordering::Relaxed);
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, pointer: NonNull<u8>, layout: Layout) {
        self.0[1].fetch_add(1, Ordering::Relaxed);
        // SAFETY: `allocate` took the memory from `Global` with this layout.
        unsafe { Global.deallocate(pointer, layout) }
    }
}
