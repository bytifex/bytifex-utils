# Proposal: `DynVec`

Status: proposal of 2026-12-19, not implemented. nalfecs uses a placeholder with the same
interface until it is (see the last section).

## What it is

`DynVec<D: ?Sized>` is a `Vec<Box<D>>` without the boxes. It holds values of different types and
sizes that share one unsized view `D`, usually a trait object, and stores them one after another
in one buffer.

```rust
let mut operations = DynVec::<dyn FnMut(&mut u64)>::new();
operations.push(move |total: &mut u64| *total += amount, |operation| operation);
operations.push(|total: &mut u64| *total *= 2, |operation| operation);

for operation in operations.iter_mut() {
    operation(&mut total);
}
operations.clear();     // drops the closures, keeps the memory
```

Why: a `Vec<Box<dyn Trait>>` allocates and frees once per value, and the values end up scattered
in memory. A `DynVec` copies each value to the end of its buffer, keeps them in the order they
are visited in, and allocates nothing once the buffer has grown. Whether this is faster is not
measured yet; the benchmark below is part of the work.

## Interface

```rust
pub struct DynVec<D: ?Sized> { /* private */ }

impl<D: ?Sized> DynVec<D> {
    pub const fn new() -> Self;
    pub fn push<T>(&mut self, value: T, as_dyn: fn(&mut T) -> &mut D);
    pub fn len(&self) -> usize;
    pub fn is_empty(&self) -> bool;
    pub fn iter(&self) -> Iter<'_, D>;          // yields &D, in push order
    pub fn iter_mut(&mut self) -> IterMut<'_, D>;   // yields &mut D, in push order
    pub fn clear(&mut self);                    // drops the values, keeps the memory
}

impl<D: ?Sized> Default for DynVec<D>;
impl<D: ?Sized> Drop for DynVec<D>;
unsafe impl<D: ?Sized + Send> Send for DynVec<D>;
unsafe impl<D: ?Sized + Sync> Sync for DynVec<D>;
```

- **`push` takes the conversion.** Stable Rust can't convert a generic `T` to `D` inside the
  container: the trait for that (`Unsize`) is unstable, and so is building a trait-object pointer
  from its parts (`ptr::metadata`, checked on Rust 1.100). So the caller passes the conversion,
  which is always `|value| value`.
- **Values can't be taken out by value**, because they are unsized. A closure that must run once
  is run through `iter_mut()` and dropped by `clear()`. A caller that needs `FnOnce` stores an
  `Option<F>` behind its own trait and takes the closure out when it runs.
- **`Send` and `Sync` follow `D`**, as for `Box<D>`: a `T` converts to `dyn Trait + Send` only if
  it is `Send`.

Not included, because nothing needs them yet: removing single values, `append`, `drain`, `get`
by position. `get` would be cheap with the layout below.

## Layout

Two allocations, both kept by `clear()`:

- **A byte buffer for the values.** Its alignment is that of the most-aligned value in it. A
  value with a larger alignment makes the buffer move to a new allocation with that alignment.
  Each value sits at the next offset that suits its alignment. Zero-sized values take no bytes.
- **A `Vec` of entries,** one per value: the value's offset in the buffer, and its conversion
  function with the value's type erased.

To visit a value, take the buffer's address plus the offset, and call the stored conversion on
it. That gives the `*mut D` with the right vtable; its size and its destructor come from there
(`size_of_val`, `drop_in_place`).

One allocation would be possible, with a header in front of each value. Two keep the `unsafe`
code small, and make `len()` and a later `get()` trivial.

## `unsafe` code and why it is sound

- **Allocating, growing and freeing the buffer** with `std::alloc`. The buffer's layout (size
  and alignment) is stored, and every `realloc` and `dealloc` uses it.
- **Writing a value** with `ptr::write` at an offset that is aligned for it and inside the
  buffer. The buffer grows first if it has to.
- **Erasing the type of the conversion.** `push` gets a `fn(&mut T) -> &mut D` and stores it as
  an `unsafe fn(*mut ()) -> *mut D`, by `transmute`. Calling it that way is allowed because
  `&mut T` and `*mut ()`, and `&mut D` and `*mut D`, are ABI-compatible (documented for function
  pointers in the standard library). Each stored function is only ever called with the address
  of the value it was pushed with, which is a valid `T`. Tried under Miri on 2026-12-19 in a
  small program outside this repository: accepted.
- **Dropping in place.** `clear()` and `Drop` call `drop_in_place` on each `*mut D`. The length
  is set to zero first, so a panic in one value's `Drop` leaks the remaining values instead of
  dropping any of them twice.
- **A conversion that returns something else than the whole value** (e.g. a field of it) can't
  be ruled out by the signature. The container must stay sound then: it reads, writes and drops
  only through the pointer the conversion returned, so such a value's other parts are leaked,
  not corrupted.
- **Moving the buffer** copies the bytes. That is a move of every value, which Rust allows for
  any value that isn't borrowed, and no borrow outlives a `&mut self` call.

## Tests

In the module, as in `sbo_vec.rs`. All of them also run under Miri, for a 64-bit target and for
a 32-bit one (`i686-unknown-linux-gnu`).

- Values come back in push order, with mixed sizes and alignments (1, 8 and 16 bytes) and
  zero-sized values.
- Values survive the buffer growing and moving, including a move caused by a larger alignment.
- Every value is dropped exactly once, by `clear()` and by dropping the `DynVec`.
- `clear()` keeps the capacity: filling it again to the same size does not allocate.
- A panic in one value's `Drop` during `clear()` drops no value twice.
- `iter_mut()` changes are seen by a later `iter()`.
- `Send` and `Sync` follow `D` (compile-time assertions).

## Benchmark

`benches/dyn_vec.rs`, in the style of `benches/dense_slot_map.rs`: push N closures, run them,
clear; against `Vec<Box<dyn FnMut(&mut u64)>>`.

- Closures with no captured data, with 8 bytes and with 64 bytes.
- First use (the buffer grows) and reuse (it doesn't).

## Files

- new `src/containers/dyn_vec.rs`
- `src/containers/mod.rs`: `pub mod dyn_vec;`
- new `benches/dyn_vec.rs`
- `Cargo.toml`: the `[[bench]]` entry

Four files, probably over 300 lines with the tests, but one unit.

## Consider: the allocator API

`std::alloc::Allocator`, `Box::new_in` and `Vec::new_in` compile on stable Rust 1.100, which is
this crate's `rust-version`. Checked on 2026-12-19 with two small programs outside this
repository, one of them with an allocator of its own. This opens two options.

**1. Give `DynVec` an allocator parameter: `DynVec<D, A: Allocator = Global>`.**
- Its buffer and its entry list are allocated from `A`, as in `Vec<T, A>`, with a `new_in(allocator)`
  next to `new()`.
- A caller can then put a `DynVec` into an arena or a pool, or count its allocations in a test.
- The `unsafe` code hardly changes: it calls the allocator's methods instead of the functions
  of `std::alloc`.
- It costs one type parameter with a default. Deciding it before the first version avoids a
  later change of the type.

**2. Build an arena that implements `Allocator`, instead of `DynVec`.** The values are then
ordinary boxes in that arena, e.g. a `Vec<Box<dyn FnOnce(&mut Context), &Arena>>`.
- For it: a `Box<dyn FnOnce>` can be called by value, so no `Option<F>` wrapper is needed. `push`
  needs no conversion argument, because `Box::new_in(value, &arena)` converts at the call site.
  The function-pointer `transmute` goes away, and the only `unsafe` code left is the arena's.
  A `Vec<Box<dyn FnOnce() -> usize, &A>, &A>` compiled and ran in the check above.
- Against it: every box borrows the arena. A struct can't own an arena together with boxes
  that borrow it, so a queue that lives long needs a shared handle per box instead
  (`Rc<Arena>` or `Arc<Arena>`), which costs a pointer and a reference count per value. The
  arena's memory can be reused only after every box is dropped; with `&Arena` the compiler
  checks that, with a shared handle it has to be checked at runtime.

**bumpalo.** The arena of option 2 doesn't have to be written here: the `bumpalo` crate is a
widely used bump arena (`Bump`), with a `reset()` that keeps its memory. The points below are
from memory, not checked against its current version, so check them before relying on it:
- It has a feature that implements the standard `Allocator` trait for `&Bump`, which was meant
  for nightly Rust. Whether it builds against the stable trait of Rust 1.100 has to be tried.
- It also has its own `Box` and `Vec` types that work without the allocator API.
- A `Bump` can be sent to another thread but not shared between threads, so a queue that
  several threads fill needs one per thread or a lock around it.
- Memory handed out by a `Bump` runs no destructors by itself; its `Box` type does.
- It is a new dependency, so it must build for all platforms this crate supports, wasm32
  included.

**Suggestion:** take option 1 into the first version. Prototype option 2 next to it, with
bumpalo as the arena, and let the benchmark compare all three: boxes from the global allocator,
`DynVec`, and boxes in an arena. If the arena is close to `DynVec` in speed, its smaller
`unsafe` surface may be worth more than the difference.

## Open points

- The name. `DynVec` follows `SboVec`.
- Which of the two allocator options above to take, if any.
- nalfecs' dependency on this crate names no branch, so it follows the default branch, `main`.
  nalfecs can use `DynVec` once it is there.

## The placeholder in nalfecs

`nalfecs/src/dyn_vec.rs` has a `DynVec` with this interface that boxes every value. Its `push`
takes `fn(Box<T>) -> Box<D>` instead of `fn(&mut T) -> &mut D`. Call sites write
`|value| value` for both, so replacing the placeholder changes no call site.
