
# Concurrency and Liveness

The synchronization helpers have these usage considerations:

- `broadcast::Sender::send` snapshots subscriptions before invoking delivery callbacks, so broadcast callbacks are not called while the subscriptions lock is held. Callbacks may still recurse indefinitely or deadlock through unrelated user-owned locks.

# Block pool

Can you suggest a method for deallocating a chunk? I would like to avoid a constantly growing memory.

# DynVec storage

It can contain
- 0 sized closures
- Sbo closures

# Small buffer optimized Box

Consider implementing a small buffer optimized Box type

# Small bufer optimized Vec

Write a benchmark for SboVec, compare it with Vec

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
