//! A type-erased closure that is stored inline (small buffer optimization, SBO): it lives in
//! `N` bytes inside the value and moves out of it only if it does not fit.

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
/// `closure` must point to a valid `F` that nothing else accesses during the call. After
/// [`Operation::Drop`] the `F` is no longer valid.
unsafe fn operate<Context: ?Sized, F: FnMut(&mut Context)>(
    closure: *mut u8,
    operation: Operation<'_, Context>,
) {
    let closure = closure.cast::<F>();
    match operation {
        Operation::Call(context) => {
            // SAFETY: the caller guarantees a valid `F` and exclusive access to it.
            let closure = unsafe { &mut *closure };
            closure(context);
        }
        // SAFETY: the caller guarantees a valid `F`, and does not use it afterwards.
        Operation::Drop => unsafe { closure.drop_in_place() },
    }
}

/// A closure with the signature `FnMut(&mut Context)` and its type erased, like a
/// `Box<dyn FnMut(&mut Context) + Send>`, but stored inside the value itself if it fits (small
/// buffer optimization).
///
/// The closure is stored inline if its captured values take at most `N` bytes and need an
/// alignment of at most 8 bytes. Otherwise it is moved out of the value ("spills"), and the
/// inline bytes hold the pointer to it.
///
/// A spilled closure is allocated on the heap by [`new`](Self::new), and by the allocator
/// that is passed to [`new_in`](Self::new_in). The allocator is not part of the type.
///
/// ```
/// # use bytifex_utils::containers::sbo_fn_mut::SboFnMut;
/// let step = 3;
/// let mut add_step = SboFnMut::<u64, 16>::new(move |total| *total += step);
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
/// # use bytifex_utils::containers::sbo_fn_mut::SboFnMut;
/// let closure = SboFnMut::<u64, 1>::new(|total| *total += 1);
/// ```
pub struct SboFnMut<Context: ?Sized, const N: usize> {
    /// Holds the closure, or the `Box` of a closure that spilled.
    buffer: InlineBuffer<N>,
    /// [`operate`] for the type of the value in `buffer`.
    operate: unsafe fn(*mut u8, Operation<'_, Context>),
    /// The buffer and the function pointer are `Send` whatever the closure is. This gives the
    /// value the auto traits of the closure it may hold: `Send`, but not `Sync`.
    _closure: PhantomData<dyn FnMut(&mut Context) + Send>,
}

impl<Context: ?Sized, const N: usize> SboFnMut<Context, N> {
    /// Stores `closure` inline if it fits, and on the heap otherwise.
    pub fn new<F>(closure: F) -> Self
    where
        F: FnMut(&mut Context) + Send + 'static,
    {
        Self::new_in(closure, Global)
    }

    /// Stores `closure` inline if it fits, and in memory from `allocator` otherwise.
    ///
    /// ```
    /// # use bytifex_utils::containers::sbo_fn_mut::SboFnMut;
    /// use std::alloc::System;
    ///
    /// let steps = [1u64; 8];
    /// let mut add_steps = SboFnMut::<u64, 16>::new_in(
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
        F: FnMut(&mut Context) + Send + 'static,
        A: Allocator + Send + 'static,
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
    pub fn call(&mut self, context: &mut Context) {
        // SAFETY: the buffer holds a valid value of the type `operate` was stored for, and
        // `&mut self` gives exclusive access to it.
        unsafe { (self.operate)(self.buffer.as_mut_ptr(), Operation::Call(context)) }
    }
}

impl<Context: ?Sized, const N: usize> Drop for SboFnMut<Context, N> {
    fn drop(&mut self) {
        // SAFETY: as in `call`, and the buffer is not used after this.
        unsafe { (self.operate)(self.buffer.as_mut_ptr(), Operation::Drop) }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        panic::{AssertUnwindSafe, catch_unwind},
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use crate::containers::{
        sbo_test_support::{CountingAllocator, CountsDrops, OverAligned},
        slot_map::DefaultSlotMapIndex,
        sparse_slot_map::SparseSlotMap,
    };

    use super::*;

    type Closure = SboFnMut<u64, 16>;

    /// A closure that adds `payload[0]` to its context, with a size of `SIZE` bytes.
    fn adds_first_byte<const SIZE: usize>(payload: [u8; SIZE]) -> Closure {
        let closure = move |total: &mut u64| *total += u64::from(payload[0]);
        assert_eq!(size_of_val(&closure), SIZE);

        Closure::new(closure)
    }

    #[test]
    fn calls_a_closure_without_captured_values() {
        let mut closure = Closure::new(|total| *total += 1);

        let mut total = 0;
        closure.call(&mut total);
        closure.call(&mut total);
        assert_eq!(total, 2);
    }

    #[test]
    fn calls_inline_and_spilled_closures() {
        for mut closure in [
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
        let mut closure = Closure::new(closure);

        let mut total = 0;
        closure.call(&mut total);
        assert_eq!(total, 7);
    }

    #[test]
    fn closure_keeps_its_state_between_calls() {
        let mut calls = 0;
        let mut closure = Closure::new(move |total| {
            calls += 1;
            *total += calls;
        });

        let mut total = 0;
        for _ in 0..4 {
            closure.call(&mut total);
        }
        assert_eq!(total, 1 + 2 + 3 + 4);
    }

    #[test]
    fn context_can_be_unsized() {
        let mut closure = SboFnMut::<[u64], 16>::new(|values| values.reverse());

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
        for closure in &mut closures {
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
            let mut closure = owns_counter(CountsDrops(drops.clone()));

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
        let mut spilled = Closure::new_in(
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
        let mut closure = Closure::new(move |total| {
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
    fn closures_of_different_types_share_a_slot_map() {
        let drops = Arc::new(AtomicUsize::new(0));
        let counter = CountsDrops(drops.clone());
        let mut map = SparseSlotMap::<Closure, DefaultSlotMapIndex>::new();

        let add = map.insert(Closure::new(|total| *total += 1));
        let double = map.insert(Closure::new(move |total| {
            let _counter = &counter;
            *total *= 2;
        }));
        let spilled = map.insert(adds_first_byte([10; 64]));

        let mut total = 0;
        for index in [add, double, spilled, double] {
            map.get_mut(index).unwrap().call(&mut total);
        }
        assert_eq!(total, 24);

        assert!(map.remove(double).is_some());
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert!(map.get_mut(double).is_none());
        map.get_mut(spilled).unwrap().call(&mut total);
        assert_eq!(total, 34);
    }

    #[test]
    fn is_send() {
        fn assert_send<T: Send>() {}

        assert_send::<Closure>();
    }
}
