
# Concurrency and Liveness

The synchronization helpers have these usage considerations:

- `broadcast::Sender::send` snapshots subscriptions before invoking delivery callbacks, so broadcast callbacks are not called while the subscriptions lock is held. Callbacks may still recurse indefinitely or deadlock through unrelated user-owned locks.

# Block pool

Can you suggest a method for deallocating a chunk? I would like to avoid a constantly growing memory.

# Small bufer optimized Vec

Write a benchmark for SboVec, compare it with Vec

# Doc review

Review the documentation:

Avoid things like the following:

Statements that may easily become incorrect. Examples from nalfecs:
- //! The only `unsafe` code of nalfecs is here: the inline slots are `MaybeUninit`, so that unused ones need no value.
- views use it for their parts and their lock guards
- //! `Container::component_iter` for the slices it walks, and views for the write batches they commit, so that the common cases allocate nothing.

The documentation of each function shouldn't reference where it used, it should state what it does.
