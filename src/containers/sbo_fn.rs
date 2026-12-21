//! A type-erased closure that can be called through a shared reference and is stored inline
//! (small buffer optimization, SBO): it lives in `N` bytes inside the value and moves out of
//! it only if it does not fit.

use std::{
    alloc::{Allocator, Global},
    marker::PhantomData,
};

use crate::containers::inline_buffer::InlineBuffer;

enum Operation<'a, Context: ?Sized> {
    Call(&'a mut Context),
    Drop,
}

/// Calls or drops the `F` that `closure` points to.
///
/// # Safety
///
/// `closure` must point to a valid `F`. During [`Operation::Call`] nothing may have exclusive
/// access to the `F`. For [`Operation::Drop`] the pointer must allow writing and nothing else
/// may access the `F`, which is no longer valid afterwards.
unsafe fn operate<Context: ?Sized, F: Fn(&mut Context)>(
    closure: *const u8,
    operation: Operation<'_, Context>,
) {
    let closure = closure.cast::<F>();
    match operation {
        Operation::Call(context) => {
            // SAFETY: the caller guarantees a valid `F` that nothing accesses exclusively.
            let closure = unsafe { &*closure };
            closure(context);
        }
        // SAFETY: the caller guarantees a valid `F` and exclusive, writable access to it, and
        // does not use it afterwards.
        Operation::Drop => unsafe { closure.cast_mut().drop_in_place() },
    }
}

/// A closure with the signature `Fn(&mut Context)` and its type erased, like a
/// `Box<dyn Fn(&mut Context) + Send + Sync>`, but stored inside the value itself if it fits
/// (small buffer optimization).
///
/// The closure is stored inline if its captured values take at most `N` bytes and need an
/// alignment of at most 8 bytes. Otherwise it is moved out of the value ("spills"), and the
/// inline bytes hold the pointer to it.
///
/// A spilled closure is allocated on the heap by [`new`](Self::new), and by the allocator
/// that is passed to [`new_in`](Self::new_in). The allocator is not part of the type.
///
/// ```
/// # use bytifex_utils::containers::sbo_fn::SboFn;
/// let step = 3;
/// let add_step = SboFn::<u64, 16>::new(move |total| *total += step);
///
/// let mut total = 0;
/// add_step.call(&mut total);
/// add_step.call(&mut total);
/// assert_eq!(total, 6);
/// ```
///
/// `N` must be at least the size of a pointer, also for closures that are stored inline. A
/// smaller `N` does not compile:
///
/// ```compile_fail
/// # use bytifex_utils::containers::sbo_fn::SboFn;
/// let closure = SboFn::<u64, 1>::new(|total| *total += 1);
/// ```
pub struct SboFn<Context: ?Sized, const N: usize> {
    /// Holds the closure, or the `Box` of a closure that spilled.
    buffer: InlineBuffer<N>,
    /// [`operate`] for the type of the value in `buffer`.
    operate: unsafe fn(*const u8, Operation<'_, Context>),
    /// The buffer and the function pointer are `Send` whatever the closure is. This marks the
    /// value as holding a closure.
    _closure: PhantomData<dyn Fn(&mut Context) + Send + Sync>,
}

// SAFETY: the stored closure, and the allocator of a spilled one, are `Sync`, as `new_in`
// requires, and a shared `SboFn` gives only shared access to them.
unsafe impl<Context: ?Sized, const N: usize> Sync for SboFn<Context, N> {}

impl<Context: ?Sized, const N: usize> SboFn<Context, N> {
    /// Stores `closure` inline if it fits, and on the heap otherwise.
    pub fn new<F>(closure: F) -> Self
    where
        F: Fn(&mut Context) + Send + Sync + 'static,
    {
        Self::new_in(closure, Global)
    }

    /// Stores `closure` inline if it fits, and in memory from `allocator` otherwise.
    ///
    /// ```
    /// # use bytifex_utils::containers::sbo_fn::SboFn;
    /// use std::alloc::System;
    ///
    /// let steps = [1u64; 8];
    /// let add_steps = SboFn::<u64, 16>::new_in(
    ///     move |total| *total += steps.iter().sum::<u64>(),
    ///     System,
    /// );
    ///
    /// let mut total = 0;
    /// add_steps.call(&mut total);
    /// assert_eq!(total, 8);
    /// ```
    ///
    /// A spilled closure keeps `allocator` next to its pointer in the inline bytes, so `N`
    /// must have room for both, or the call does not compile. An allocator without fields
    /// takes no room.
    pub fn new_in<F, A>(closure: F, allocator: A) -> Self
    where
        F: Fn(&mut Context) + Send + Sync + 'static,
        A: Allocator + Send + Sync + 'static,
    {
        const {
            assert!(
                InlineBuffer::<N>::fits::<Box<F, A>>(),
                "N is too small for the pointer to a spilled closure and its allocator"
            )
        };

        match InlineBuffer::try_new(closure) {
            Ok(buffer) => Self {
                buffer,
                operate: operate::<Context, F>,
                _closure: PhantomData,
            },
            Err(closure) => {
                let Ok(buffer) = InlineBuffer::try_new(Box::new_in(closure, allocator)) else {
                    unreachable!("the box fits, as asserted above")
                };
                Self {
                    buffer,
                    operate: operate::<Context, Box<F, A>>,
                    _closure: PhantomData,
                }
            }
        }
    }

    /// Calls the closure.
    pub fn call(&self, context: &mut Context) {
        // SAFETY: the buffer holds a valid value of the type `operate` was stored for, and
        // nothing has exclusive access to it while `&self` is alive.
        unsafe { (self.operate)(self.buffer.as_ptr(), Operation::Call(context)) }
    }
}

impl<Context: ?Sized, const N: usize> Drop for SboFn<Context, N> {
    fn drop(&mut self) {
        // SAFETY: the buffer holds a valid value of the type `operate` was stored for,
        // `&mut self` gives exclusive access to it, and the buffer is not used after this.
        unsafe { (self.operate)(self.buffer.as_mut_ptr(), Operation::Drop) }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        panic::{AssertUnwindSafe, catch_unwind},
        sync::{
            Arc,
            atomic::{AtomicU64, AtomicUsize, Ordering},
        },
    };

    use crate::containers::sbo_test_support::{CountingAllocator, CountsDrops, OverAligned};

    use super::*;

    type Closure = SboFn<u64, 16>;

    /// A closure that adds `payload[0]` to its context, with a size of `SIZE` bytes.
    fn adds_first_byte<const SIZE: usize>(payload: [u8; SIZE]) -> Closure {
        let closure = move |total: &mut u64| *total += u64::from(payload[0]);
        assert_eq!(size_of_val(&closure), SIZE);

        Closure::new(closure)
    }

    /// A closure that adds the number of its calls so far to its context, with `PADDING`
    /// more bytes than the counter.
    fn counts_its_calls<const PADDING: usize>() -> Closure {
        let calls = AtomicU64::new(0);
        let padding = [1u8; PADDING];
        Closure::new(move |total| {
            *total += calls.fetch_add(1, Ordering::Relaxed) + padding.len() as u64;
        })
    }

    #[test]
    fn calls_a_closure_without_captured_values() {
        let closure = Closure::new(|total| *total += 1);

        let mut total = 0;
        closure.call(&mut total);
        closure.call(&mut total);
        assert_eq!(total, 2);
    }

    #[test]
    fn calls_inline_and_spilled_closures() {
        for closure in [
            adds_first_byte([5; 1]),
            adds_first_byte([5; 16]),
            adds_first_byte([5; 17]),
            adds_first_byte([5; 200]),
        ] {
            let mut total = 0;
            closure.call(&mut total);
            closure.call(&mut total);
            assert_eq!(total, 10);
        }
    }

    #[test]
    fn calls_a_closure_that_needs_a_larger_alignment() {
        let step = OverAligned(7);
        let closure = move |total: &mut u64| {
            // using `step.0` alone would capture only that field
            let step = step;
            *total += step.0;
        };
        assert_eq!(align_of_val(&closure), 16);
        let closure = Closure::new(closure);

        let mut total = 0;
        closure.call(&mut total);
        assert_eq!(total, 7);
    }

    #[test]
    fn closure_changes_its_state_through_a_shared_reference() {
        // stored inline and spilled
        for closure in [counts_its_calls::<0>(), counts_its_calls::<64>()] {
            let shared = &closure;

            let mut total = 0;
            for _ in 0..4 {
                shared.call(&mut total);
            }
            closure.call(&mut total);
            assert_eq!(total % 64, 1 + 2 + 3 + 4);
        }
    }

    #[test]
    fn threads_call_the_same_closure() {
        // stored inline and spilled
        for closure in [counts_its_calls::<0>(), counts_its_calls::<64>()] {
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| {
                        let mut total = 0;
                        for _ in 0..50 {
                            closure.call(&mut total);
                        }
                    });
                }
            });

            // the next call is number 200
            let mut total = 0;
            closure.call(&mut total);
            assert_eq!(total % 64, 200 % 64);
            assert!(total >= 200);
        }
    }

    #[test]
    fn context_can_be_unsized() {
        let closure = SboFn::<[u64], 16>::new(|values| values.reverse());

        let mut values = [1, 2, 3];
        closure.call(&mut values);
        assert_eq!(values, [3, 2, 1]);
    }

    #[test]
    fn closure_survives_being_moved() {
        let mut closures = Vec::new();
        for step in 0..100u8 {
            // every second one spills
            if step.is_multiple_of(2) {
                closures.push(adds_first_byte([step; 16]));
            } else {
                closures.push(adds_first_byte([step; 40]));
            }
        }
        closures.reverse();

        let mut total = 0;
        for closure in &closures {
            closure.call(&mut total);
        }
        assert_eq!(total, (0..100).sum::<u64>());
    }

    /// A closure that owns `counter` and `PADDING` more bytes.
    fn owns_counter<const PADDING: usize>(counter: CountsDrops) -> Closure {
        let padding = [1u8; PADDING];
        Closure::new(move |total| {
            *total += padding.len() as u64 + counter.0.load(Ordering::Relaxed) as u64
        })
    }

    #[test]
    fn drops_the_closure_exactly_once() {
        // stored inline and spilled
        let closures: [fn(CountsDrops) -> Closure; 2] = [owns_counter::<0>, owns_counter::<64>];
        for owns_counter in closures {
            let drops = Arc::new(AtomicUsize::new(0));
            let closure = owns_counter(CountsDrops(drops.clone()));

            closure.call(&mut 0);
            let moved = closure;
            assert_eq!(drops.load(Ordering::Relaxed), 0);

            drop(moved);
            assert_eq!(drops.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn only_a_spilled_closure_uses_and_keeps_the_allocator() {
        let counts = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
        let allocations_and_deallocations = || {
            (
                counts[0].load(Ordering::Relaxed),
                counts[1].load(Ordering::Relaxed),
            )
        };

        let inline = Closure::new_in(|total| *total += 1, CountingAllocator(counts.clone()));
        assert_eq!(allocations_and_deallocations(), (0, 0));
        assert_eq!(Arc::strong_count(&counts), 1);
        drop(inline);

        let payload = [2u64; 4];
        let spilled = Closure::new_in(
            move |total| *total += payload[3],
            CountingAllocator(counts.clone()),
        );
        assert_eq!(allocations_and_deallocations(), (1, 0));
        assert_eq!(Arc::strong_count(&counts), 2);

        let mut total = 0;
        spilled.call(&mut total);
        assert_eq!(total, 2);

        drop(spilled);
        assert_eq!(allocations_and_deallocations(), (1, 1));
        assert_eq!(Arc::strong_count(&counts), 1);
    }

    #[test]
    fn closure_that_panicked_is_dropped_once() {
        let drops = Arc::new(AtomicUsize::new(0));
        let counter = CountsDrops(drops.clone());
        let closure = Closure::new(move |total| {
            let _counter = &counter;
            *total += 1;
            panic!("closure panicked");
        });

        let mut total = 0;
        let result = catch_unwind(AssertUnwindSafe(|| closure.call(&mut total)));
        assert!(result.is_err());
        assert_eq!(total, 1);
        assert_eq!(drops.load(Ordering::Relaxed), 0);

        drop(closure);
        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn is_send_and_sync() {
        fn assert_send_and_sync<T: Send + Sync>() {}

        assert_send_and_sync::<Closure>();
    }
}
