
# Concurrency and Liveness

The synchronization helpers have these usage considerations:

- `broadcast::Sender::send` snapshots subscriptions before invoking delivery callbacks, so broadcast callbacks are not called while the subscriptions lock is held. Callbacks may still recurse indefinitely or deadlock through unrelated user-owned locks.

# Block pool

Can you suggest a method for deallocating a chunk? I would like to avoid a constantly growing memory.

# DynVec storage

It can contain
- 0 sized closures
- Sbo closures

# SboBox

Can it use the same pool as SboFnMut?

# SboFnMut

Is this name correct? Is't BucketFnMut or something similar. Would it worth implementing both SboFnMut and BucketFnMut?

Is it possible to create a rust allocator for SboFnMut? My idea is have some static buckets that are choosed based on the size of the closure.

Allocator, storing in a static SparseSlotMap.

## Iteration

Why doesn't monomorphization help in eliminating the two indirection?

# Small buffer optimized Box

Consider implementing a small buffer optimized Box type

# Small bufer optimized Vec

Write a benchmark for SboVec, compare it with Vec

## Iteration

In the bytifex-utils repo, `SboVec` (src/containers/sbo_vec.rs) is about 2 times slower than `Vec` when a spilled vector is cloned or collected. Measured with `cargo bench --bench sbo_vec` (benches/sbo_vec.rs), rows "clone" and "collect the elements, drop" for vectors of 16 elements with 8 inline: clone 73 to 161 ns against 35 to 82 ns for Vec, collect 75 to 194 ns against 32 to 88 ns.

Cause, as far as I read the code: `impl Clone for SboVec` pushes the elements one at a time (a comment says this keeps the clone valid if a `T::clone` panics), and `impl Extend<T>` reserves and then pushes one at a time; `FromIterator` goes through `Extend`. `Vec` copies a slice or uses its specialized collect.

Task: make clone, extend and collect of a spilled `SboVec` use the inner `Vec`'s own `clone` / `extend` (the `Storage::Heap(vec)` variant), and check whether the inline paths can avoid the per-element push as well without losing the panic safety the comment describes. Keep behaviour identical otherwise.

Follow CLAUDE.md and the rust-verify skill: run the existing sbo_vec tests, Miri for 64-bit and i686-unknown-linux-gnu since the file has unsafe code, and the platform clippy targets. Measure before and after with the benchmark pinned to one logical CPU (fast core 0, slow core 4) at high priority, alternating the two binaries, and report the medians. Done when the spilled clone and collect rows are close to Vec's and no inline row got slower.

# DenseSlotMap and SparseSlotMap follow ups

Once downstream has migrated, the three aliases can be removed

(DONE) Can SlotMap trait contain the position_of and the rest of the "non-cheap" methods? Are they cheap now?
    No

(DONE) Can't drain implemented in a way that does not collect the items in a temporary Vec? There is already a Vec for storing the items. The unoccupied ones could be simply skipped.

(DONE) Fix this: insert_with_index is slightly slower on SparseSlotMap (48 against 44 ns), because a fresh slot is marked free and then taken again.

(DONE) Rename queue to cache in free_slots and in all related types, variable names, etc.

(DONE) Use a fast path for bitmap words with no free slot in SparseSlotMap

(DONE) Use a bitmap similar to SparseSlotMap in DenseSlotMap!

(DONE) Both DenseSlotMap's and SparseSlotMap's iterators should provide a size hint!

# Doc review

Review the documentation:

Avoid things like the following:

Statements that may easily become incorrect. Examples from nalfecs:
- //! The only `unsafe` code of nalfecs is here: the inline slots are `MaybeUninit`, so that unused ones need no value.
- views use it for their parts and their lock guards
- //! `Container::component_iter` for the slices it walks, and views for the write batches they commit, so that the common cases allocate nothing.

The documentation of each function shouldn't reference where it used, it should state what it does.
