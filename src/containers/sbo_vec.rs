//! A small vector (small buffer optimization, SBO): it stores up to `N` elements inline and
//! moves them to the heap beyond that.

use std::{
    borrow::{Borrow, BorrowMut},
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
    iter::FusedIterator,
    mem::{self, DropGuard, MaybeUninit},
    ops::{Bound, Deref, DerefMut, RangeBounds},
    ptr, slice,
};

/// Creates a [`SboVec`] like [`vec!`] creates a `Vec`: from a list of elements, or from an
/// element and a count (the element is cloned). The inline capacity `N` comes from the type
/// the result is assigned to.
///
/// ```
/// use bytifex_utils::{containers::sbo_vec::SboVec, sbo_vec};
///
/// let empty: SboVec<u32, 4> = sbo_vec![];
/// let listed: SboVec<u32, 4> = sbo_vec![1, 2, 3];
/// let repeated: SboVec<String, 4> = sbo_vec!["x".to_string(); 2];
///
/// assert!(empty.is_empty());
/// assert_eq!(listed, [1, 2, 3]);
/// assert_eq!(repeated, ["x", "x"]);
/// ```
#[macro_export]
macro_rules! sbo_vec {
    () => {
        $crate::containers::sbo_vec::SboVec::new()
    };
    ($element:expr; $count:expr) => {
        <$crate::containers::sbo_vec::SboVec<_, _> as ::core::iter::FromIterator<_>>::from_iter(
            ::core::iter::repeat_n($element, $count),
        )
    };
    ($($element:expr),+ $(,)?) => {
        <$crate::containers::sbo_vec::SboVec<_, _> as ::core::iter::FromIterator<_>>::from_iter(
            [$($element),+],
        )
    };
}

/// A small vector with the interface of [`Vec`]: it keeps up to `N` elements inline, without a
/// heap allocation (small buffer optimization). Pushing beyond `N` elements moves them into a
/// `Vec` ("spills"); after that it behaves like that `Vec`, even if elements are removed again.
///
/// It dereferences to a slice, so slice methods (`len`, `iter`, `get`, `sort`, ...) work
/// directly.
///
/// ```
/// # use bytifex_utils::containers::sbo_vec::SboVec;
/// let mut values = SboVec::<u32, 2>::new();
/// values.push(1);
/// values.push(2);
/// assert!(!values.spilled());
///
/// values.push(3);
/// assert!(values.spilled());
/// assert_eq!(&values[..], &[1, 2, 3]);
/// ```
pub struct SboVec<T, const N: usize> {
    storage: Storage<T, N>,
}

enum Storage<T, const N: usize> {
    /// `buf[..len]` is initialized, `buf[len..]` is not.
    Inline {
        len: usize,
        buf: [MaybeUninit<T>; N],
    },
    Heap(Vec<T>),
}

impl<T, const N: usize> Storage<T, N> {
    const fn empty_inline() -> Self {
        Storage::Inline {
            len: 0,
            buf: [const { MaybeUninit::uninit() }; N],
        }
    }
}

impl<T, const N: usize> SboVec<T, N> {
    /// Creates an empty vector with its elements stored inline.
    pub const fn new() -> Self {
        Self {
            storage: Storage::empty_inline(),
        }
    }

    /// Creates an empty vector that can hold at least `capacity` elements without
    /// reallocating. It is stored inline if `capacity <= N`.
    pub fn with_capacity(capacity: usize) -> Self {
        if capacity <= N {
            Self::new()
        } else {
            Self {
                storage: Storage::Heap(Vec::with_capacity(capacity)),
            }
        }
    }

    /// The number of elements the vector can hold without reallocating.
    pub fn capacity(&self) -> usize {
        match &self.storage {
            Storage::Inline { .. } => N,
            Storage::Heap(vec) => vec.capacity(),
        }
    }

    /// Whether the elements have been moved to the heap.
    pub fn spilled(&self) -> bool {
        matches!(self.storage, Storage::Heap(_))
    }

    pub fn as_slice(&self) -> &[T] {
        match &self.storage {
            // SAFETY: `buf[..len]` is initialized, and `MaybeUninit<T>` has the layout of `T`.
            Storage::Inline { len, buf } => unsafe {
                slice::from_raw_parts(buf.as_ptr().cast::<T>(), *len)
            },
            Storage::Heap(vec) => vec,
        }
    }

    pub fn as_mut_slice(&mut self) -> &mut [T] {
        match &mut self.storage {
            // SAFETY: `buf[..len]` is initialized, and `MaybeUninit<T>` has the layout of `T`.
            Storage::Inline { len, buf } => unsafe {
                slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<T>(), *len)
            },
            Storage::Heap(vec) => vec,
        }
    }

    /// Appends `value` to the end, spilling to the heap if the inline buffer is full.
    pub fn push(&mut self, value: T) {
        if let Storage::Inline { len, buf } = &mut self.storage {
            if *len < N {
                buf[*len].write(value);
                *len += 1;
                return;
            }
            // full: move to the heap with room to grow, like `Vec` doubling its capacity
            let capacity = N.checked_mul(2).expect("capacity overflow").max(1);
            self.spill(capacity);
        }

        match &mut self.storage {
            Storage::Heap(vec) => vec.push(value),
            Storage::Inline { .. } => unreachable!("spill moves the elements to the heap"),
        }
    }

    /// Appends clones of the elements of `values` to the end, spilling to the heap if the
    /// inline buffer is too small.
    ///
    /// If a `clone` panics, the vector keeps the elements appended so far.
    ///
    /// # Panics
    ///
    /// Panics if the new capacity overflows `usize` or exceeds `isize::MAX` bytes.
    pub fn extend_from_slice(&mut self, values: &[T])
    where
        T: Clone,
    {
        self.reserve(values.len());
        match &mut self.storage {
            Storage::Inline { len, buf } => {
                for (slot, value) in buf[*len..*len + values.len()].iter_mut().zip(values) {
                    slot.write(value.clone());
                    *len += 1;
                }
            }
            Storage::Heap(vec) => vec.extend_from_slice(values),
        }
    }

    /// Removes the last element and returns it, or `None` if the vector is empty.
    pub fn pop(&mut self) -> Option<T> {
        match &mut self.storage {
            Storage::Inline { len, buf } => {
                if *len == 0 {
                    return None;
                }
                *len -= 1;
                // SAFETY: `buf[len]` was initialized, and lowering `len` first makes the
                // vector treat it as moved out.
                Some(unsafe { buf[*len].assume_init_read() })
            }
            Storage::Heap(vec) => vec.pop(),
        }
    }

    /// Reserves capacity for at least `additional` more elements, spilling to the heap if the
    /// inline buffer is too small.
    ///
    /// # Panics
    ///
    /// Panics if the new capacity overflows `usize` or exceeds `isize::MAX` bytes.
    // inlined for the reason given at `FromIterator::from_iter`
    #[inline]
    pub fn reserve(&mut self, additional: usize) {
        match &mut self.storage {
            Storage::Inline { len, .. } => {
                let required = len.checked_add(additional).expect("capacity overflow");
                if required > N {
                    self.spill(required);
                }
            }
            Storage::Heap(vec) => vec.reserve(additional),
        }
    }

    /// Shortens the vector to `new_len` elements, dropping the rest. Does nothing if
    /// `new_len >= len`.
    pub fn truncate(&mut self, new_len: usize) {
        match &mut self.storage {
            Storage::Inline { len, buf } => {
                if new_len >= *len {
                    return;
                }
                let old_len = mem::replace(len, new_len);
                // SAFETY: `buf[new_len..old_len]` is initialized and no longer counted by `len`,
                // so it is dropped exactly once, even if one of the drops panics.
                unsafe {
                    let tail = &mut buf[new_len..old_len];
                    ptr::drop_in_place(ptr::slice_from_raw_parts_mut(
                        tail.as_mut_ptr().cast::<T>(),
                        tail.len(),
                    ));
                }
            }
            Storage::Heap(vec) => vec.truncate(new_len),
        }
    }

    /// Removes and drops all elements. The capacity (and spilled state) is kept.
    pub fn clear(&mut self) {
        self.truncate(0);
    }

    /// Inserts `value` at position `index`, shifting all elements after it to the right.
    ///
    /// # Panics
    ///
    /// Panics if `index > len`.
    pub fn insert(&mut self, index: usize, value: T) {
        let len = self.len();
        assert!(
            index <= len,
            "insertion index (is {index}) should be <= len (is {len})"
        );

        if let Storage::Inline { len, buf } = &mut self.storage {
            if *len < N {
                let base = buf.as_mut_ptr().cast::<T>();
                // SAFETY: `index <= len < N`, so `buf[index..=len]` is in bounds; the initialized
                // `buf[index..len]` moves one to the right (overlapping, hence `copy`), and the
                // freed `buf[index]` is written before `len` counts it.
                unsafe {
                    ptr::copy(base.add(index), base.add(index + 1), *len - index);
                    base.add(index).write(value);
                }
                *len += 1;
                return;
            }
            let capacity = N.checked_mul(2).expect("capacity overflow").max(1);
            self.spill(capacity);
        }

        match &mut self.storage {
            Storage::Heap(vec) => vec.insert(index, value),
            Storage::Inline { .. } => unreachable!("spill moves the elements to the heap"),
        }
    }

    /// Removes and returns the element at `index`, shifting all elements after it to the left.
    ///
    /// # Panics
    ///
    /// Panics if `index >= len`.
    pub fn remove(&mut self, index: usize) -> T {
        let len = self.len();
        assert!(
            index < len,
            "removal index (is {index}) should be < len (is {len})"
        );

        match &mut self.storage {
            Storage::Inline { len, buf } => {
                let base = buf.as_mut_ptr().cast::<T>();
                // SAFETY: `index < len`, so `buf[index]` is initialized; it is read out, the
                // initialized `buf[index + 1..len]` moves one to the left over it, and `len`
                // shrinks so the stale last position is no longer counted.
                unsafe {
                    let value = base.add(index).read();
                    ptr::copy(base.add(index + 1), base.add(index), *len - index - 1);
                    *len -= 1;
                    value
                }
            }
            Storage::Heap(vec) => vec.remove(index),
        }
    }

    /// Removes and returns the element at `index`, replacing it with the last element. Does not
    /// preserve the order, but is O(1).
    ///
    /// # Panics
    ///
    /// Panics if `index >= len`.
    pub fn swap_remove(&mut self, index: usize) -> T {
        let len = self.len();
        assert!(
            index < len,
            "swap_remove index (is {index}) should be < len (is {len})"
        );

        match &mut self.storage {
            Storage::Inline { len, buf } => {
                let base = buf.as_mut_ptr().cast::<T>();
                let last = *len - 1;
                // SAFETY: `index <= last < len`, so both are initialized; `buf[index]` is read out,
                // the last element moves into it (a no-op copy if they are the same), and `len`
                // shrinks so the old last position is no longer counted.
                unsafe {
                    let value = base.add(index).read();
                    ptr::copy(base.add(last), base.add(index), 1);
                    *len = last;
                    value
                }
            }
            Storage::Heap(vec) => vec.swap_remove(index),
        }
    }

    /// Keeps only the elements for which `keep` returns `true`, in their original order, like
    /// [`Vec::retain`]. `keep` is called exactly once for each element, from first to last.
    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        match &mut self.storage {
            Storage::Inline { len, buf } => {
                let original_len = *len;
                let base = buf.as_mut_ptr().cast::<T>();

                // `(processed, deleted)`: `buf[..processed - deleted]` are the kept elements,
                // `buf[processed..original_len]` the unvisited ones. On exit, also when `keep` or
                // a drop panics, the unvisited elements are moved after the kept ones.
                let mut state = DropGuard::new((0, 0), |(processed, deleted): (usize, usize)| {
                    // SAFETY: `buf[processed..original_len]` is initialized and moves left over
                    // the gap of `deleted` removed elements (overlapping, hence `copy`).
                    unsafe {
                        ptr::copy(
                            base.add(processed),
                            base.add(processed - deleted),
                            original_len - processed,
                        );
                    }
                    *len = original_len - deleted;
                });

                while state.0 < original_len {
                    let (processed, deleted) = *state;
                    // SAFETY: `processed < original_len`, and the unvisited elements are
                    // initialized.
                    let current = unsafe { base.add(processed) };
                    if keep(unsafe { &*current }) {
                        if deleted > 0 {
                            // SAFETY: the kept element moves left into the gap; the target is a
                            // removed or moved-out position, so nothing is overwritten.
                            unsafe {
                                ptr::copy_nonoverlapping(current, base.add(processed - deleted), 1)
                            };
                        }
                        state.0 += 1;
                    } else {
                        // count the element as removed before dropping it, so a panicking drop
                        // cannot drop it again
                        state.0 += 1;
                        state.1 += 1;
                        // SAFETY: `current` is initialized and no longer counted by the guard.
                        unsafe { ptr::drop_in_place(current) };
                    }
                }
            }
            Storage::Heap(vec) => vec.retain(keep),
        }
    }

    /// Removes consecutive repeated elements, like [`Vec::dedup`].
    pub fn dedup(&mut self)
    where
        T: PartialEq,
    {
        self.dedup_by(|a, b| a == b);
    }

    /// Removes consecutive elements that map to the same key, like [`Vec::dedup_by_key`].
    pub fn dedup_by_key<K: PartialEq>(&mut self, mut key: impl FnMut(&mut T) -> K) {
        self.dedup_by(|a, b| key(a) == key(b));
    }

    /// Removes consecutive elements for which `same_bucket` returns `true`, like
    /// [`Vec::dedup_by`]: `same_bucket(a, b)` gets an element `a` and the last kept element `b`
    /// before it, and `a` is removed if it returns `true`.
    ///
    /// If `same_bucket` panics, no element is lost or dropped, but their order is unspecified.
    pub fn dedup_by(&mut self, mut same_bucket: impl FnMut(&mut T, &mut T) -> bool) {
        if let Storage::Heap(vec) = &mut self.storage {
            vec.dedup_by(same_bucket);
            return;
        }

        // `elements[..kept]` are the kept elements; duplicates are swapped behind them and
        // truncated at the end
        let elements = self.as_mut_slice();
        if elements.is_empty() {
            return;
        }
        let mut kept = 1;
        for index in 1..elements.len() {
            let (before, rest) = elements.split_at_mut(index);
            if !same_bucket(&mut rest[0], &mut before[kept - 1]) {
                elements.swap(index, kept);
                kept += 1;
            }
        }
        self.truncate(kept);
    }

    /// Removes the elements in `range` and returns them as an iterator, like [`Vec::drain`].
    ///
    /// Elements the iterator does not return are dropped when it is dropped, and the elements
    /// after `range` move into the gap. If the iterator is leaked (e.g. with
    /// [`mem::forget`]), the vector keeps only the elements before `range`.
    ///
    /// # Panics
    ///
    /// Panics if the start of `range` is after its end, or its end is after `len`.
    pub fn drain(&mut self, range: impl RangeBounds<usize>) -> Drain<'_, T> {
        let (start, end) = resolve_range(range, self.len());

        let inner = match &mut self.storage {
            Storage::Inline { len, buf } => {
                // until the drain is dropped, only `buf[..start]` counts as part of the vector
                let old_len = mem::replace(len, start);
                DrainInner::Inline {
                    len,
                    buf: &mut buf[..],
                    next: start,
                    end,
                    tail_start: end,
                    tail_len: old_len - end,
                }
            }
            Storage::Heap(vec) => DrainInner::Heap(vec.drain(start..end)),
        };
        Drain { inner }
    }

    /// Splits off the elements from `at` onwards and returns them, like [`Vec::split_off`].
    /// The returned vector is stored inline if it has at most `N` elements.
    ///
    /// # Panics
    ///
    /// Panics if `at > len`.
    pub fn split_off(&mut self, at: usize) -> Self {
        let len = self.len();
        assert!(
            at <= len,
            "`at` split index (is {at}) should be <= len (is {len})"
        );
        self.drain(at..).collect()
    }

    /// Replaces the elements in `range` with the elements of `replace_with` and returns the
    /// removed elements, like [`Vec::splice`].
    ///
    /// Unlike `Vec::splice`, the work is done eagerly, during this call: the removed elements
    /// are already out of the vector, and the replacements already in it, when this returns.
    /// The returned iterator only hands out the removed elements.
    ///
    /// If `replace_with` panics, the vector keeps the elements before `range`, the replacements
    /// produced so far and the elements after `range`.
    ///
    /// # Panics
    ///
    /// Panics if the start of `range` is after its end, or its end is after `len`.
    pub fn splice<I: IntoIterator<Item = T>>(
        &mut self,
        range: impl RangeBounds<usize>,
        replace_with: I,
    ) -> IntoIter<T, N> {
        let (start, end) = resolve_range(range, self.len());
        let removed: Self = self.drain(start..end).collect();
        let tail: Self = self.drain(start..).collect();

        // appends the tail after the replacements, also if `replace_with` panics
        let mut guard = DropGuard::new((self, tail), |(vec, tail)| vec.extend(tail));
        guard.0.extend(replace_with);
        drop(guard);

        removed.into_iter()
    }

    /// Converts into a `Vec`. Inline elements are moved into a new allocation.
    pub fn into_vec(mut self) -> Vec<T> {
        let len = self.len();
        self.spill(len);
        match mem::replace(&mut self.storage, Storage::empty_inline()) {
            Storage::Heap(vec) => vec,
            Storage::Inline { .. } => unreachable!("spill moves the elements to the heap"),
        }
    }

    /// Moves the inline elements into a `Vec` with at least `capacity` (and at least `len`)
    /// capacity. Does nothing if the elements are already on the heap.
    fn spill(&mut self, capacity: usize) {
        if let Storage::Inline { len, buf } = &mut self.storage {
            let mut vec = Vec::with_capacity(capacity.max(*len));
            // SAFETY: `buf[..len]` is initialized and `vec` has room for `len` elements, which
            // do not overlap with `buf`. Setting `len` to 0 right after the copy makes the
            // inline buffer treat them as moved out, so they are dropped only by `vec`.
            unsafe {
                ptr::copy_nonoverlapping(buf.as_ptr().cast::<T>(), vec.as_mut_ptr(), *len);
                vec.set_len(*len);
            }
            *len = 0;
            self.storage = Storage::Heap(vec);
        }
    }
}

impl<T, const N: usize> Drop for SboVec<T, N> {
    fn drop(&mut self) {
        if let Storage::Inline { .. } = self.storage {
            // SAFETY: the inline elements are initialized and dropped only here; a `Heap` vec
            // drops its own elements.
            unsafe { ptr::drop_in_place(self.as_mut_slice()) }
        }
    }
}

impl<T, const N: usize> Deref for SboVec<T, N> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, const N: usize> DerefMut for SboVec<T, N> {
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T, const N: usize> Default for SboVec<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, const N: usize> AsRef<[T]> for SboVec<T, N> {
    fn as_ref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, const N: usize> AsMut<[T]> for SboVec<T, N> {
    fn as_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T, const N: usize> Borrow<[T]> for SboVec<T, N> {
    fn borrow(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, const N: usize> BorrowMut<[T]> for SboVec<T, N> {
    fn borrow_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T: fmt::Debug, const N: usize> fmt::Debug for SboVec<T, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_slice(), f)
    }
}

impl<T: Clone, const N: usize> Clone for SboVec<T, N> {
    fn clone(&self) -> Self {
        let mut clone = Self::with_capacity(self.len());
        clone.extend_from_slice(self);
        clone
    }
}

impl<T, const N: usize> From<Vec<T>> for SboVec<T, N> {
    /// Takes over the `Vec` and its allocation, so the result is spilled even if it is short.
    fn from(vec: Vec<T>) -> Self {
        Self {
            storage: Storage::Heap(vec),
        }
    }
}

impl<T, const N: usize> Extend<T> for SboVec<T, N> {
    // inlined for the reason given at `FromIterator::from_iter`
    #[inline]
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        let mut iter = iter.into_iter();
        self.reserve(iter.size_hint().0);

        if let Storage::Inline { len, buf } = &mut self.storage {
            // the iterator may yield more elements than the lower bound that was reserved
            for slot in &mut buf[*len..] {
                let Some(value) = iter.next() else {
                    return;
                };
                slot.write(value);
                *len += 1;
            }
            // the buffer is full, so the next element spills
            let Some(value) = iter.next() else {
                return;
            };
            self.push(value);
        }

        match &mut self.storage {
            Storage::Heap(vec) => vec.extend(iter),
            Storage::Inline { .. } => unreachable!("pushing onto a full buffer spills"),
        }
    }
}

impl<'a, T: Copy + 'a, const N: usize> Extend<&'a T> for SboVec<T, N> {
    fn extend<I: IntoIterator<Item = &'a T>>(&mut self, iter: I) {
        self.extend(iter.into_iter().copied());
    }
}

impl<T, const N: usize> FromIterator<T> for SboVec<T, N> {
    // A hint to build the vector where the caller needs it. As a separate function this
    // returns the vector through a temporary, and copying that out can take longer than
    // filling a short vector. It only helps if `extend` and `reserve` are inlined as well.
    #[inline]
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut vec = Self::new();
        vec.extend(iter);
        vec
    }
}

impl<T, const N: usize> IntoIterator for SboVec<T, N> {
    type Item = T;
    type IntoIter = IntoIter<T, N>;

    fn into_iter(mut self) -> IntoIter<T, N> {
        // leaves an empty inline buffer behind, whose drop does nothing
        let inner = match mem::replace(&mut self.storage, Storage::empty_inline()) {
            Storage::Inline { len, buf } => IntoIterInner::Inline {
                buf,
                start: 0,
                end: len,
            },
            Storage::Heap(vec) => IntoIterInner::Heap(vec.into_iter()),
        };
        IntoIter { inner }
    }
}

impl<'a, T, const N: usize> IntoIterator for &'a SboVec<T, N> {
    type Item = &'a T;
    type IntoIter = slice::Iter<'a, T>;

    fn into_iter(self) -> slice::Iter<'a, T> {
        self.iter()
    }
}

impl<'a, T, const N: usize> IntoIterator for &'a mut SboVec<T, N> {
    type Item = &'a mut T;
    type IntoIter = slice::IterMut<'a, T>;

    fn into_iter(self) -> slice::IterMut<'a, T> {
        self.iter_mut()
    }
}

/// Resolves `range` to `start..end` within a slice of `len` elements, panicking like slice
/// indexing (and `Vec::drain`) does when it is out of bounds.
pub(crate) fn resolve_range(range: impl RangeBounds<usize>, len: usize) -> (usize, usize) {
    let start = match range.start_bound() {
        Bound::Included(&start) => start,
        Bound::Excluded(&start) => start
            .checked_add(1)
            .expect("attempted to index slice from after maximum usize"),
        Bound::Unbounded => 0,
    };
    let end = match range.end_bound() {
        Bound::Included(&end) => end
            .checked_add(1)
            .expect("attempted to index slice up to maximum usize"),
        Bound::Excluded(&end) => end,
        Bound::Unbounded => len,
    };
    assert!(
        start <= end,
        "slice index starts at {start} but ends at {end}"
    );
    assert!(
        end <= len,
        "range end index {end} out of range for slice of length {len}"
    );
    (start, end)
}

/// The draining iterator of a [`SboVec`], returned by its `drain`.
pub struct Drain<'a, T> {
    inner: DrainInner<'a, T>,
}

enum DrainInner<'a, T> {
    /// `buf[..*len]` are the kept elements before the range, `buf[next..end]` the drained
    /// elements not yet returned, and `buf[tail_start..tail_start + tail_len]` the elements
    /// after the range, which move back to `*len` when the drain is dropped.
    Inline {
        len: &'a mut usize,
        buf: &'a mut [MaybeUninit<T>],
        next: usize,
        end: usize,
        tail_start: usize,
        tail_len: usize,
    },
    Heap(std::vec::Drain<'a, T>),
}

impl<T> Iterator for Drain<'_, T> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        match &mut self.inner {
            DrainInner::Inline { buf, next, end, .. } => {
                if *next == *end {
                    return None;
                }
                let index = *next;
                *next += 1;
                // SAFETY: `buf[index]` is a drained element not yet returned; moving `next` past
                // it first makes the drain treat it as moved out.
                Some(unsafe { buf[index].assume_init_read() })
            }
            DrainInner::Heap(drain) => drain.next(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = match &self.inner {
            DrainInner::Inline { next, end, .. } => end - next,
            DrainInner::Heap(drain) => drain.len(),
        };
        (len, Some(len))
    }
}

impl<T> DoubleEndedIterator for Drain<'_, T> {
    fn next_back(&mut self) -> Option<T> {
        match &mut self.inner {
            DrainInner::Inline { buf, next, end, .. } => {
                if *next == *end {
                    return None;
                }
                *end -= 1;
                // SAFETY: `buf[end]` is a drained element not yet returned; lowering `end` first
                // makes the drain treat it as moved out.
                Some(unsafe { buf[*end].assume_init_read() })
            }
            DrainInner::Heap(drain) => drain.next_back(),
        }
    }
}

impl<T> ExactSizeIterator for Drain<'_, T> {}

impl<T> FusedIterator for Drain<'_, T> {}

impl<T> Drop for Drain<'_, T> {
    fn drop(&mut self) {
        if let DrainInner::Inline {
            len,
            buf,
            next,
            end,
            tail_start,
            tail_len,
        } = &mut self.inner
        {
            let base = buf.as_mut_ptr().cast::<T>();
            let (tail_start, tail_len) = (*tail_start, *tail_len);
            let remaining = mem::replace(next, *end)..*end;

            // moves the tail back on exit, also if dropping a remaining element panics
            let _restore_tail = DropGuard::new(&mut **len, |len: &mut usize| {
                // SAFETY: the tail is initialized and moves left into the drained gap starting
                // at `len` (overlapping, hence `copy`); then `len` counts it again.
                unsafe { ptr::copy(base.add(tail_start), base.add(*len), tail_len) };
                *len += tail_len;
            });

            // SAFETY: the drained elements not yet returned are initialized, and `next` was
            // moved past them first, so they are dropped exactly once.
            unsafe {
                ptr::drop_in_place(ptr::slice_from_raw_parts_mut(
                    base.add(remaining.start),
                    remaining.len(),
                ));
            }
        }
    }
}

/// The owning iterator of a [`SboVec`], returned by its `into_iter`.
pub struct IntoIter<T, const N: usize> {
    inner: IntoIterInner<T, N>,
}

enum IntoIterInner<T, const N: usize> {
    /// `buf[start..end]` is initialized and not yet returned.
    Inline {
        buf: [MaybeUninit<T>; N],
        start: usize,
        end: usize,
    },
    Heap(std::vec::IntoIter<T>),
}

impl<T, const N: usize> Iterator for IntoIter<T, N> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        match &mut self.inner {
            IntoIterInner::Inline { buf, start, end } => {
                if *start == *end {
                    return None;
                }
                let index = *start;
                *start += 1;
                // SAFETY: `buf[index]` was initialized and not yet returned; moving `start` past
                // it first makes the iterator treat it as moved out.
                Some(unsafe { buf[index].assume_init_read() })
            }
            IntoIterInner::Heap(iter) => iter.next(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = match &self.inner {
            IntoIterInner::Inline { start, end, .. } => end - start,
            IntoIterInner::Heap(iter) => iter.len(),
        };
        (len, Some(len))
    }
}

impl<T, const N: usize> DoubleEndedIterator for IntoIter<T, N> {
    fn next_back(&mut self) -> Option<T> {
        match &mut self.inner {
            IntoIterInner::Inline { buf, start, end } => {
                if *start == *end {
                    return None;
                }
                *end -= 1;
                // SAFETY: `buf[end]` was initialized and not yet returned; lowering `end` first
                // makes the iterator treat it as moved out.
                Some(unsafe { buf[*end].assume_init_read() })
            }
            IntoIterInner::Heap(iter) => iter.next_back(),
        }
    }
}

impl<T, const N: usize> ExactSizeIterator for IntoIter<T, N> {}

impl<T, const N: usize> FusedIterator for IntoIter<T, N> {}

impl<T, const N: usize> Drop for IntoIter<T, N> {
    fn drop(&mut self) {
        if let IntoIterInner::Inline { buf, start, end } = &mut self.inner {
            let remaining = &mut buf[*start..*end];
            // SAFETY: the elements not yet returned are initialized and dropped only here; a
            // `Heap` iterator drops its own.
            unsafe {
                ptr::drop_in_place(ptr::slice_from_raw_parts_mut(
                    remaining.as_mut_ptr().cast::<T>(),
                    remaining.len(),
                ));
            }
        }
    }
}

impl<T: PartialEq<U>, U, const N: usize, const M: usize> PartialEq<SboVec<U, M>> for SboVec<T, N> {
    fn eq(&self, other: &SboVec<U, M>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: PartialEq<U>, U, const N: usize> PartialEq<[U]> for SboVec<T, N> {
    fn eq(&self, other: &[U]) -> bool {
        self.as_slice() == other
    }
}

impl<T: PartialEq<U>, U, const N: usize> PartialEq<&[U]> for SboVec<T, N> {
    fn eq(&self, other: &&[U]) -> bool {
        self.as_slice() == *other
    }
}

impl<T: PartialEq<U>, U, const N: usize, const M: usize> PartialEq<[U; M]> for SboVec<T, N> {
    fn eq(&self, other: &[U; M]) -> bool {
        self.as_slice() == other
    }
}

impl<T: PartialEq<U>, U, const N: usize> PartialEq<Vec<U>> for SboVec<T, N> {
    fn eq(&self, other: &Vec<U>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Eq, const N: usize> Eq for SboVec<T, N> {}

impl<T: PartialOrd, const N: usize> PartialOrd for SboVec<T, N> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        self.as_slice().partial_cmp(other.as_slice())
    }
}

impl<T: Ord, const N: usize> Ord for SboVec<T, N> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_slice().cmp(other.as_slice())
    }
}

impl<T: Hash, const N: usize> Hash for SboVec<T, N> {
    /// Hashes like the slice of its elements (and so like a `Vec` with the same elements).
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use super::*;

    /// Counts its drops in a shared counter and can panic when cloned or dropped.
    #[derive(Debug)]
    struct Tracked {
        value: u32,
        drops: Rc<Cell<usize>>,
        panic_on_clone: bool,
        panic_on_drop: bool,
    }

    impl Tracked {
        fn new(value: u32, drops: &Rc<Cell<usize>>) -> Self {
            Self {
                value,
                drops: drops.clone(),
                panic_on_clone: false,
                panic_on_drop: false,
            }
        }
    }

    impl Clone for Tracked {
        fn clone(&self) -> Self {
            assert!(!self.panic_on_clone, "clone panicked");
            Self::new(self.value, &self.drops)
        }
    }

    impl Drop for Tracked {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
            if self.panic_on_drop {
                panic!("drop panicked");
            }
        }
    }

    fn values<const N: usize>(vec: &SboVec<Tracked, N>) -> Vec<u32> {
        vec.iter().map(|tracked| tracked.value).collect()
    }

    #[test]
    fn new_is_empty_and_inline() {
        let vec = SboVec::<u32, 4>::new();

        assert!(vec.is_empty());
        assert_eq!(vec.len(), 0);
        assert_eq!(vec.capacity(), 4);
        assert!(!vec.spilled());
        assert_eq!(vec.as_slice(), &[] as &[u32]);
    }

    #[test]
    fn push_stays_inline_up_to_n_then_spills() {
        let mut vec = SboVec::<u32, 3>::new();
        for value in 0..3 {
            vec.push(value);
        }
        assert!(!vec.spilled());
        assert_eq!(vec.capacity(), 3);

        vec.push(3);
        assert!(vec.spilled());
        assert!(vec.capacity() >= 4);
        assert_eq!(vec.as_slice(), &[0, 1, 2, 3]);

        for value in 4..100 {
            vec.push(value);
        }
        assert_eq!(vec.as_slice(), (0..100).collect::<Vec<_>>().as_slice());
    }

    #[test]
    fn pop_inline_and_spilled() {
        let mut vec = SboVec::<String, 2>::new();
        assert_eq!(vec.pop(), None);

        vec.push("a".to_string());
        vec.push("b".to_string());
        assert_eq!(vec.pop(), Some("b".to_string()));
        assert_eq!(vec.pop(), Some("a".to_string()));
        assert_eq!(vec.pop(), None);

        for value in ["a", "b", "c"] {
            vec.push(value.to_string());
        }
        assert!(vec.spilled());
        assert_eq!(vec.pop(), Some("c".to_string()));
        // stays on the heap after shrinking below N
        assert_eq!(vec.pop(), Some("b".to_string()));
        assert!(vec.spilled());
    }

    #[test]
    fn with_capacity_chooses_storage() {
        let small = SboVec::<u32, 4>::with_capacity(4);
        assert!(!small.spilled());
        assert_eq!(small.capacity(), 4);

        let large = SboVec::<u32, 4>::with_capacity(5);
        assert!(large.spilled());
        assert!(large.capacity() >= 5);
        assert!(large.is_empty());
    }

    #[test]
    fn reserve_spills_only_when_needed() {
        let mut vec = SboVec::<u32, 4>::new();
        vec.push(1);
        vec.push(2);

        vec.reserve(2);
        assert!(!vec.spilled());

        vec.reserve(3);
        assert!(vec.spilled());
        assert!(vec.capacity() >= 5);
        assert_eq!(vec.as_slice(), &[1, 2]);

        vec.reserve(100);
        assert!(vec.capacity() >= 102);
    }

    #[test]
    #[should_panic(expected = "capacity overflow")]
    fn reserve_overflow_panics() {
        let mut vec = SboVec::<u32, 4>::new();
        vec.push(1);
        vec.reserve(usize::MAX);
    }

    #[test]
    fn truncate_and_clear_drop_elements_once() {
        for spilled in [false, true] {
            let drops = Rc::new(Cell::new(0));
            let mut vec = SboVec::<Tracked, 4>::new();
            let count = if spilled { 6 } else { 4 };
            for value in 0..count {
                vec.push(Tracked::new(value, &drops));
            }
            assert_eq!(vec.spilled(), spilled);

            vec.truncate(count as usize + 1);
            assert_eq!(drops.get(), 0);

            vec.truncate(2);
            assert_eq!(values(&vec), vec![0, 1]);
            assert_eq!(drops.get(), count as usize - 2);

            vec.clear();
            assert!(vec.is_empty());
            assert_eq!(vec.spilled(), spilled);
            assert_eq!(drops.get(), count as usize);

            drop(vec);
            assert_eq!(drops.get(), count as usize);
        }
    }

    #[test]
    fn drop_drops_every_element_once() {
        for count in [0, 3, 4, 10] {
            let drops = Rc::new(Cell::new(0));
            let mut vec = SboVec::<Tracked, 4>::new();
            for value in 0..count {
                vec.push(Tracked::new(value, &drops));
            }
            drop(vec);
            assert_eq!(drops.get(), count as usize);
        }
    }

    #[test]
    fn spilling_moves_without_dropping() {
        let drops = Rc::new(Cell::new(0));
        let mut vec = SboVec::<Tracked, 2>::new();
        for value in 0..3 {
            vec.push(Tracked::new(value, &drops));
        }
        assert!(vec.spilled());
        assert_eq!(drops.get(), 0);
        assert_eq!(values(&vec), vec![0, 1, 2]);

        drop(vec);
        assert_eq!(drops.get(), 3);
    }

    #[test]
    fn into_vec_and_from_vec() {
        let mut inline = SboVec::<String, 4>::new();
        inline.push("a".to_string());
        inline.push("b".to_string());
        assert_eq!(inline.into_vec(), vec!["a".to_string(), "b".to_string()]);

        let mut spilled = SboVec::<u32, 1>::new();
        for value in 1..=3 {
            spilled.push(value);
        }
        assert_eq!(spilled.into_vec(), vec![1, 2, 3]);

        let from = SboVec::<u32, 4>::from(vec![1, 2]);
        assert!(from.spilled());
        assert_eq!(from.as_slice(), &[1, 2]);
    }

    #[test]
    fn into_vec_drops_nothing() {
        let drops = Rc::new(Cell::new(0));
        let mut vec = SboVec::<Tracked, 4>::new();
        for value in 0..3 {
            vec.push(Tracked::new(value, &drops));
        }

        let converted = vec.into_vec();
        assert_eq!(drops.get(), 0);
        assert_eq!(converted.len(), 3);

        drop(converted);
        assert_eq!(drops.get(), 3);
    }

    #[test]
    fn deref_gives_slice_methods() {
        let mut vec = SboVec::<u32, 4>::new();
        for value in [3, 1, 2] {
            vec.push(value);
        }

        vec.sort();
        assert_eq!(&vec[..], &[1, 2, 3]);
        assert_eq!(vec.iter().sum::<u32>(), 6);
        assert_eq!(vec.first(), Some(&1));

        vec[0] = 10;
        for value in vec.iter_mut() {
            *value += 1;
        }
        assert_eq!(&vec[..], &[11, 3, 4]);
    }

    #[test]
    fn clone_debug_default() {
        let mut vec = SboVec::<String, 2>::default();
        assert!(vec.is_empty());

        vec.push("a".to_string());
        let inline_clone = vec.clone();
        assert!(!inline_clone.spilled());
        assert_eq!(inline_clone.as_slice(), vec.as_slice());

        vec.push("b".to_string());
        vec.push("c".to_string());
        let spilled_clone = vec.clone();
        assert!(spilled_clone.spilled());
        assert_eq!(spilled_clone.as_slice(), vec.as_slice());

        assert_eq!(format!("{vec:?}"), r#"["a", "b", "c"]"#);
    }

    #[test]
    fn clone_of_a_short_spilled_vector_is_inline() {
        let mut vec: SboVec<u32, 2> = (0..5).collect();
        vec.truncate(2);
        assert!(vec.spilled());

        let clone = vec.clone();
        assert!(!clone.spilled());
        assert_eq!(clone, [0, 1]);
    }

    /// Clones a vector of three elements, the last of which panics when it is cloned.
    fn clone_panic_drops_partial_clone<const N: usize>() {
        let drops = Rc::new(Cell::new(0));
        let mut vec = SboVec::<Tracked, N>::new();
        for value in 0..3 {
            vec.push(Tracked::new(value, &drops));
        }
        vec[2].panic_on_clone = true;

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| vec.clone()));
        assert!(result.is_err());
        // the two elements cloned before the panic were dropped with the partial clone
        assert_eq!(drops.get(), 2);
        assert_eq!(values(&vec), vec![0, 1, 2]);

        drop(vec);
        assert_eq!(drops.get(), 5);
    }

    #[test]
    fn clone_panic_drops_partial_inline_clone() {
        clone_panic_drops_partial_clone::<4>();
    }

    #[test]
    fn clone_panic_drops_partial_spilled_clone() {
        clone_panic_drops_partial_clone::<2>();
    }

    #[test]
    fn extend_from_slice_inline_and_spilled() {
        let mut vec = SboVec::<String, 4>::new();
        vec.extend_from_slice(&["a".to_string(), "b".to_string()]);
        assert!(!vec.spilled());

        vec.extend_from_slice(&["c".to_string(), "d".to_string()]);
        assert!(!vec.spilled());
        assert_eq!(vec.capacity(), 4);

        vec.extend_from_slice(&[]);
        assert!(!vec.spilled());

        vec.extend_from_slice(&["e".to_string()]);
        assert!(vec.spilled());
        vec.extend_from_slice(&["f".to_string()]);
        assert_eq!(vec, ["a", "b", "c", "d", "e", "f"]);
    }

    #[test]
    fn extend_from_slice_clone_panic_keeps_the_appended_elements() {
        let drops = Rc::new(Cell::new(0));
        let mut sources = Vec::new();
        for value in 0..3 {
            sources.push(Tracked::new(value, &drops));
        }
        sources[2].panic_on_clone = true;
        let mut vec = SboVec::<Tracked, 8>::new();
        vec.push(Tracked::new(10, &drops));

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            vec.extend_from_slice(&sources)
        }));
        assert!(result.is_err());
        assert!(!vec.spilled());
        assert_eq!(values(&vec), vec![10, 0, 1]);

        drop(vec);
        assert_eq!(drops.get(), 3);
        drop(sources);
        assert_eq!(drops.get(), 6);
    }

    #[test]
    fn truncate_panic_drops_every_element_once() {
        let drops = Rc::new(Cell::new(0));
        let mut vec = SboVec::<Tracked, 4>::new();
        for value in 0..4 {
            vec.push(Tracked::new(value, &drops));
        }
        vec[1].panic_on_drop = true;

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| vec.truncate(0)));
        assert!(result.is_err());
        // all four were dropped, despite the panic in the second drop
        assert_eq!(drops.get(), 4);
        assert!(vec.is_empty());

        drop(vec);
        assert_eq!(drops.get(), 4);
    }

    #[test]
    fn zero_inline_capacity() {
        let mut vec = SboVec::<u32, 0>::new();
        assert_eq!(vec.capacity(), 0);
        assert!(!vec.spilled());
        assert_eq!(vec.pop(), None);

        vec.push(1);
        assert!(vec.spilled());
        assert_eq!(vec.as_slice(), &[1]);
    }

    #[test]
    fn zero_sized_elements() {
        let mut vec = SboVec::<(), 2>::new();
        for _ in 0..5 {
            vec.push(());
        }
        assert_eq!(vec.len(), 5);
        assert!(vec.spilled());
        assert_eq!(vec.pop(), Some(()));
        assert_eq!(vec.len(), 4);
    }

    fn tracked<const N: usize>(count: u32, drops: &Rc<Cell<usize>>) -> SboVec<Tracked, N> {
        (0..count).map(|value| Tracked::new(value, drops)).collect()
    }

    #[test]
    fn insert_inline_and_spilled() {
        let mut vec = SboVec::<u32, 4>::new();
        vec.insert(0, 2);
        vec.insert(0, 0);
        vec.insert(1, 1);
        vec.insert(3, 3);
        assert!(!vec.spilled());
        assert_eq!(vec, [0, 1, 2, 3]);

        // the inline buffer is full: spills
        vec.insert(2, 10);
        assert!(vec.spilled());
        assert_eq!(vec, [0, 1, 10, 2, 3]);

        vec.insert(5, 20);
        assert_eq!(vec, [0, 1, 10, 2, 3, 20]);
    }

    #[test]
    #[should_panic(expected = "insertion index (is 2) should be <= len (is 1)")]
    fn insert_out_of_bounds_panics() {
        let mut vec = SboVec::<u32, 4>::new();
        vec.push(0);
        vec.insert(2, 1);
    }

    #[test]
    fn remove_inline_and_spilled() {
        for count in [4, 6] {
            let drops = Rc::new(Cell::new(0));
            let mut vec = tracked::<4>(count, &drops);

            assert_eq!(vec.remove(1).value, 1);
            assert_eq!(vec.remove(0).value, 0);
            assert_eq!(vec.remove(vec.len() - 1).value, count - 1);
            assert_eq!(drops.get(), 3);

            let expected: Vec<_> = (2..count - 1).collect();
            assert_eq!(values(&vec), expected);

            drop(vec);
            assert_eq!(drops.get(), count as usize);
        }
    }

    #[test]
    #[should_panic(expected = "removal index (is 1) should be < len (is 1)")]
    fn remove_out_of_bounds_panics() {
        let mut vec = SboVec::<u32, 4>::new();
        vec.push(0);
        vec.remove(1);
    }

    #[test]
    fn swap_remove_inline_and_spilled() {
        for count in [4, 6] {
            let drops = Rc::new(Cell::new(0));
            let mut vec = tracked::<4>(count, &drops);

            // the last element moves into the gap
            assert_eq!(vec.swap_remove(0).value, 0);
            assert_eq!(vec[0].value, count - 1);
            // removing the last element moves nothing
            assert_eq!(vec.swap_remove(vec.len() - 1).value, count - 2);
            assert_eq!(drops.get(), 2);
            assert_eq!(vec.len(), count as usize - 2);

            drop(vec);
            assert_eq!(drops.get(), count as usize);
        }
    }

    #[test]
    #[should_panic(expected = "swap_remove index (is 0) should be < len (is 0)")]
    fn swap_remove_out_of_bounds_panics() {
        let mut vec = SboVec::<u32, 4>::new();
        vec.swap_remove(0);
    }

    #[test]
    fn retain_keeps_order_and_calls_keep_once() {
        for count in [8, 20] {
            let drops = Rc::new(Cell::new(0));
            let mut vec = tracked::<8>(count, &drops);

            let mut visited = Vec::new();
            vec.retain(|tracked| {
                visited.push(tracked.value);
                tracked.value % 3 == 1
            });

            assert_eq!(visited, (0..count).collect::<Vec<_>>());
            assert_eq!(values(&vec), (1..count).step_by(3).collect::<Vec<_>>());
            assert_eq!(drops.get(), count as usize - vec.len());

            vec.retain(|_| true);
            assert_eq!(values(&vec), (1..count).step_by(3).collect::<Vec<_>>());

            vec.retain(|_| false);
            assert!(vec.is_empty());
            assert_eq!(drops.get(), count as usize);
        }
    }

    #[test]
    fn retain_panic_in_keep_keeps_unvisited_elements() {
        let drops = Rc::new(Cell::new(0));
        let mut vec = tracked::<8>(6, &drops);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            vec.retain(|tracked| {
                assert_ne!(tracked.value, 3, "keep panicked");
                tracked.value % 2 == 0
            });
        }));
        assert!(result.is_err());

        // 1 was removed; 3 (where `keep` panicked) and everything after it stay
        assert_eq!(values(&vec), vec![0, 2, 3, 4, 5]);
        assert_eq!(drops.get(), 1);

        drop(vec);
        assert_eq!(drops.get(), 6);
    }

    #[test]
    fn retain_panic_in_drop_drops_every_element_once() {
        let drops = Rc::new(Cell::new(0));
        let mut vec = tracked::<8>(6, &drops);
        vec[1].panic_on_drop = true;

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            vec.retain(|tracked| tracked.value % 2 == 0);
        }));
        assert!(result.is_err());

        // 1 was dropped (and panicked); the unvisited 2..6 stay
        assert_eq!(values(&vec), vec![0, 2, 3, 4, 5]);
        assert_eq!(drops.get(), 1);

        drop(vec);
        assert_eq!(drops.get(), 6);
    }

    #[test]
    fn extend_and_from_iterator() {
        let mut vec: SboVec<u32, 4> = (0..3).collect();
        assert!(!vec.spilled());
        assert_eq!(vec, [0, 1, 2]);

        vec.extend([3]);
        assert!(!vec.spilled());

        vec.extend(&[4, 5]);
        assert!(vec.spilled());
        assert_eq!(vec, [0, 1, 2, 3, 4, 5]);

        // an iterator without a size hint
        vec.extend((6..10).filter(|_| true));
        assert_eq!(vec, (0..10).collect::<Vec<_>>());
    }

    #[test]
    fn extend_without_a_size_hint_fills_the_buffer_before_it_spills() {
        let mut vec: SboVec<u32, 4> = (0..2).filter(|_| true).collect();
        assert!(!vec.spilled());

        vec.extend((2..4).filter(|_| true));
        assert!(!vec.spilled());
        assert_eq!(vec, [0, 1, 2, 3]);

        vec.extend((4..4).filter(|_| true));
        assert!(!vec.spilled());

        let mut crossing: SboVec<u32, 4> = (0..2).collect();
        crossing.extend((2..10).filter(|_| true));
        assert!(crossing.spilled());
        assert_eq!(crossing, (0..10).collect::<Vec<_>>());
    }

    #[test]
    fn collect_with_a_size_hint_beyond_the_buffer_is_spilled() {
        let vec: SboVec<u32, 4> = (0..10).collect();

        assert!(vec.spilled());
        assert_eq!(vec, (0..10).collect::<Vec<_>>());
    }

    /// Extends a vector from an iterator without a size hint that panics at its fourth
    /// element.
    fn extend_panic_keeps_the_appended_elements<const N: usize>() {
        let drops = Rc::new(Cell::new(0));
        let mut vec = SboVec::<Tracked, N>::new();

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            vec.extend((0..6).filter(|_| true).map(|value| {
                assert_ne!(value, 3, "iterator panicked");
                Tracked::new(value, &drops)
            }));
        }));
        assert!(result.is_err());
        assert_eq!(values(&vec), vec![0, 1, 2]);
        assert_eq!(drops.get(), 0);

        drop(vec);
        assert_eq!(drops.get(), 3);
    }

    #[test]
    fn extend_panic_keeps_the_appended_inline_elements() {
        extend_panic_keeps_the_appended_elements::<4>();
    }

    #[test]
    fn extend_panic_keeps_the_appended_spilled_elements() {
        extend_panic_keeps_the_appended_elements::<2>();
    }

    #[test]
    fn into_iter_inline_and_spilled() {
        for count in [3, 10] {
            let vec: SboVec<String, 4> = (0..count).map(|value| value.to_string()).collect();
            let mut iter = vec.into_iter();
            assert_eq!(iter.len(), count);

            assert_eq!(iter.next(), Some("0".to_string()));
            assert_eq!(iter.next_back(), Some((count - 1).to_string()));
            assert_eq!(iter.len(), count - 2);

            let rest: Vec<_> = iter.collect();
            assert_eq!(
                rest,
                (1..count - 1)
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn into_iter_drops_remaining_once() {
        for count in [4, 6] {
            let drops = Rc::new(Cell::new(0));
            let vec = tracked::<4>(count, &drops);

            let mut iter = vec.into_iter();
            let first = iter.next().unwrap();
            let last = iter.next_back().unwrap();
            assert_eq!(drops.get(), 0);

            drop(iter);
            assert_eq!(drops.get(), count as usize - 2);

            drop((first, last));
            assert_eq!(drops.get(), count as usize);
        }
    }

    #[test]
    fn into_iter_is_fused_and_handles_zero_sized_elements() {
        let vec: SboVec<(), 2> = std::iter::repeat_n((), 2).collect();
        let mut iter = vec.into_iter();
        assert_eq!(iter.next(), Some(()));
        assert_eq!(iter.next(), Some(()));
        assert_eq!(iter.next(), None);
        assert_eq!(iter.next_back(), None);
        assert_eq!(iter.next(), None);
    }

    #[test]
    fn iterate_by_reference() {
        let mut vec: SboVec<u32, 4> = (0..3).collect();

        for value in &mut vec {
            *value *= 10;
        }

        let mut sum = 0;
        for value in &vec {
            sum += value;
        }
        assert_eq!(sum, 30);
    }

    #[test]
    fn comparisons_and_hash() {
        use std::hash::{BuildHasher, RandomState};

        let inline: SboVec<u32, 8> = (0..3).collect();
        let spilled: SboVec<u32, 1> = (0..3).collect();

        assert_eq!(inline, spilled);
        assert_eq!(inline, [0, 1, 2]);
        assert_eq!(inline, vec![0, 1, 2]);
        assert_eq!(inline, &[0, 1, 2][..]);
        assert_eq!(inline, *[0, 1, 2].as_slice());
        assert_ne!(inline, [0, 1]);

        let smaller: SboVec<u32, 8> = [0, 1, 1].into_iter().collect();
        assert!(smaller < inline);
        assert_eq!(inline.cmp(&smaller), Ordering::Greater);
        assert_eq!(inline.partial_cmp(&inline.clone()), Some(Ordering::Equal));

        let state = RandomState::new();
        assert_eq!(state.hash_one(&inline), state.hash_one(vec![0u32, 1, 2]));
        assert_eq!(state.hash_one(&inline), state.hash_one(&spilled));
    }

    #[test]
    fn drain_middle_inline_and_spilled() {
        for count in [6, 12] {
            let mut vec: SboVec<u32, 8> = (0..count).collect();

            let drained: Vec<_> = vec.drain(2..4).collect();
            assert_eq!(drained, vec![2, 3]);

            let mut expected = vec![0, 1];
            expected.extend(4..count);
            assert_eq!(vec, expected);
        }
    }

    #[test]
    fn drain_range_forms() {
        use std::ops::Bound;

        let make = || (0..6).collect::<SboVec<u32, 8>>();

        let mut vec = make();
        assert_eq!(vec.drain(..).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4, 5]);
        assert!(vec.is_empty());

        let mut vec = make();
        assert_eq!(vec.drain(..=1).collect::<Vec<_>>(), vec![0, 1]);
        assert_eq!(vec, [2, 3, 4, 5]);

        let mut vec = make();
        assert_eq!(vec.drain(4..).collect::<Vec<_>>(), vec![4, 5]);
        assert_eq!(vec, [0, 1, 2, 3]);

        let mut vec = make();
        assert_eq!(vec.drain(3..3).count(), 0);
        assert_eq!(vec, [0, 1, 2, 3, 4, 5]);

        let mut vec = make();
        let drained: Vec<_> = vec
            .drain((Bound::Excluded(0), Bound::Included(2)))
            .collect();
        assert_eq!(drained, vec![1, 2]);
        assert_eq!(vec, [0, 3, 4, 5]);
    }

    #[test]
    fn drain_from_both_ends() {
        let mut vec: SboVec<u32, 8> = (0..6).collect();
        let mut drain = vec.drain(1..5);
        assert_eq!(drain.len(), 4);
        assert_eq!(drain.next(), Some(1));
        assert_eq!(drain.next_back(), Some(4));
        assert_eq!(drain.len(), 2);
        assert_eq!(drain.next_back(), Some(3));
        assert_eq!(drain.next(), Some(2));
        assert_eq!(drain.next(), None);
        assert_eq!(drain.next_back(), None);
        drop(drain);

        assert_eq!(vec, [0, 5]);
    }

    #[test]
    fn drain_drops_unreturned_elements_once() {
        for count in [6, 12] {
            let drops = Rc::new(Cell::new(0));
            let mut vec = tracked::<8>(count, &drops);

            let mut drain = vec.drain(1..5);
            let first = drain.next().unwrap();
            drop(drain);
            // 2, 3 and 4 were dropped with the drain; 1 is still owned by `first`
            assert_eq!(drops.get(), 3);
            assert_eq!(first.value, 1);

            let mut expected = vec![0];
            expected.extend(5..count);
            assert_eq!(values(&vec), expected);

            drop((first, vec));
            assert_eq!(drops.get(), count as usize);
        }
    }

    #[test]
    fn drain_panic_in_drop_restores_tail() {
        let drops = Rc::new(Cell::new(0));
        let mut vec = tracked::<8>(6, &drops);
        vec[2].panic_on_drop = true;

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(vec.drain(1..4));
        }));
        assert!(result.is_err());

        // 1, 2 and 3 were dropped despite the panic in 2's drop, and the tail moved back
        assert_eq!(drops.get(), 3);
        assert_eq!(values(&vec), vec![0, 4, 5]);

        drop(vec);
        assert_eq!(drops.get(), 6);
    }

    #[test]
    fn drain_leaked_keeps_only_the_head() {
        let mut vec: SboVec<u32, 8> = (0..6).collect();
        mem::forget(vec.drain(2..4));
        assert_eq!(vec, [0, 1]);

        // still usable afterwards
        vec.push(10);
        assert_eq!(vec, [0, 1, 10]);
    }

    #[test]
    fn drain_zero_sized_elements() {
        let mut vec: SboVec<(), 4> = std::iter::repeat_n((), 6).collect();
        assert_eq!(vec.drain(1..4).count(), 3);
        assert_eq!(vec.len(), 3);

        let mut vec: SboVec<(), 4> = std::iter::repeat_n((), 3).collect();
        assert_eq!(vec.drain(..2).count(), 2);
        assert_eq!(vec.len(), 1);
    }

    #[test]
    #[should_panic(expected = "slice index starts at 3 but ends at 2")]
    fn drain_start_after_end_panics() {
        let mut vec: SboVec<u32, 8> = (0..6).collect();
        #[allow(clippy::reversed_empty_ranges)]
        vec.drain(3..2);
    }

    #[test]
    #[should_panic(expected = "range end index 7 out of range for slice of length 6")]
    fn drain_end_after_len_panics() {
        let mut vec: SboVec<u32, 8> = (0..6).collect();
        vec.drain(..7);
    }

    #[test]
    #[should_panic(expected = "attempted to index slice up to maximum usize")]
    fn drain_end_overflow_panics() {
        let mut vec: SboVec<u32, 8> = (0..6).collect();
        vec.drain(..=usize::MAX);
    }

    #[test]
    fn drain_is_send_and_sync_like_vec_drain() {
        fn assert_send_sync<X: Send + Sync>() {}
        assert_send_sync::<Drain<'static, u32>>();
    }

    #[test]
    fn split_off_inline_and_spilled() {
        let mut vec: SboVec<u32, 4> = (0..4).collect();
        let tail = vec.split_off(1);
        assert_eq!(vec, [0]);
        assert_eq!(tail, [1, 2, 3]);
        assert!(!tail.spilled());

        let mut vec: SboVec<u32, 4> = (0..10).collect();
        let tail = vec.split_off(3);
        assert_eq!(vec, [0, 1, 2]);
        assert!(vec.spilled());
        assert_eq!(tail, (3..10).collect::<Vec<_>>());
        assert!(tail.spilled());

        // a short tail of a spilled vector is stored inline
        let mut vec: SboVec<u32, 4> = (0..10).collect();
        assert!(!vec.split_off(8).spilled());
    }

    #[test]
    fn split_off_at_the_ends() {
        let mut vec: SboVec<u32, 4> = (0..3).collect();
        assert!(vec.split_off(3).is_empty());
        assert_eq!(vec, [0, 1, 2]);

        assert_eq!(vec.split_off(0), [0, 1, 2]);
        assert!(vec.is_empty());
    }

    #[test]
    #[should_panic(expected = "`at` split index (is 4) should be <= len (is 3)")]
    fn split_off_out_of_bounds_panics() {
        let mut vec: SboVec<u32, 4> = (0..3).collect();
        vec.split_off(4);
    }

    #[test]
    fn splice_replaces_with_more_fewer_and_equal() {
        let make = || (0..6).collect::<SboVec<u32, 8>>();

        let mut vec = make();
        let removed: Vec<_> = vec.splice(1..3, [10, 11, 12, 13]).collect();
        assert_eq!(removed, vec![1, 2]);
        assert_eq!(vec, [0, 10, 11, 12, 13, 3, 4, 5]);
        assert!(!vec.spilled());

        let mut vec = make();
        let removed: Vec<_> = vec.splice(1..5, [10]).collect();
        assert_eq!(removed, vec![1, 2, 3, 4]);
        assert_eq!(vec, [0, 10, 5]);

        let mut vec = make();
        assert_eq!(vec.splice(2..4, [10, 11]).len(), 2);
        assert_eq!(vec, [0, 1, 10, 11, 4, 5]);

        // an empty range inserts
        let mut vec = make();
        assert_eq!(vec.splice(3..3, [10]).len(), 0);
        assert_eq!(vec, [0, 1, 2, 10, 3, 4, 5]);

        // growing past `N` spills
        let mut vec = make();
        vec.splice(.., 0..20);
        assert!(vec.spilled());
        assert_eq!(vec, (0..20).collect::<Vec<_>>());
    }

    #[test]
    fn splice_drops_every_element_once() {
        let drops = Rc::new(Cell::new(0));
        let mut vec = tracked::<4>(6, &drops);

        let replacements: Vec<_> = (10..13).map(|value| Tracked::new(value, &drops)).collect();
        let mut removed = vec.splice(1..3, replacements);
        assert_eq!(drops.get(), 0);
        assert_eq!(values(&vec), vec![0, 10, 11, 12, 3, 4, 5]);

        assert_eq!(removed.next().unwrap().value, 1);
        assert_eq!(drops.get(), 1);
        drop(removed);
        assert_eq!(drops.get(), 2);

        drop(vec);
        assert_eq!(drops.get(), 9);
    }

    #[test]
    fn splice_panic_in_replace_with_keeps_the_tail() {
        let drops = Rc::new(Cell::new(0));
        let mut vec = tracked::<8>(6, &drops);

        let replace_with = (10..13).map(|value| {
            assert_ne!(value, 12, "replace_with panicked");
            Tracked::new(value, &drops)
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(vec.splice(1..3, replace_with));
        }));
        assert!(result.is_err());

        // 1 and 2 were removed and dropped; 10 and 11 made it in before the panic
        assert_eq!(values(&vec), vec![0, 10, 11, 3, 4, 5]);
        assert_eq!(drops.get(), 2);

        drop(vec);
        assert_eq!(drops.get(), 8);
    }

    #[test]
    #[should_panic(expected = "range end index 7 out of range for slice of length 6")]
    fn splice_out_of_bounds_panics() {
        let mut vec: SboVec<u32, 8> = (0..6).collect();
        vec.splice(..7, []);
    }

    #[test]
    fn dedup_inline_and_spilled() {
        let input = [1, 1, 2, 3, 3, 3, 1, 4, 4];
        let expected = [1, 2, 3, 1, 4];

        let mut inline: SboVec<u32, 16> = input.into_iter().collect();
        inline.dedup();
        assert!(!inline.spilled());
        assert_eq!(inline, expected);

        let mut spilled: SboVec<u32, 2> = input.into_iter().collect();
        spilled.dedup();
        assert_eq!(spilled, expected);

        let mut empty = SboVec::<u32, 4>::new();
        empty.dedup();
        assert!(empty.is_empty());

        let mut single: SboVec<u32, 4> = [7].into_iter().collect();
        single.dedup();
        assert_eq!(single, [7]);
    }

    #[test]
    fn dedup_by_key_and_dedup_by() {
        let mut vec: SboVec<i32, 8> = [10, 11, 20, 21, 22, 30].into_iter().collect();
        vec.dedup_by_key(|value| *value / 10);
        assert_eq!(vec, [10, 20, 30]);

        // `same_bucket(a, b)` gets the later element first
        let mut vec: SboVec<i32, 8> = [1, 2, 4, 5, 7].into_iter().collect();
        let mut calls = Vec::new();
        vec.dedup_by(|a, b| {
            calls.push((*a, *b));
            *a - *b == 1
        });
        assert_eq!(vec, [1, 4, 7]);
        assert_eq!(calls, vec![(2, 1), (4, 1), (5, 4), (7, 4)]);
    }

    #[test]
    fn dedup_drops_removed_elements_once() {
        let drops = Rc::new(Cell::new(0));
        let mut vec: SboVec<Tracked, 8> = [0, 0, 1, 1, 1, 2]
            .into_iter()
            .map(|value| Tracked::new(value, &drops))
            .collect();

        vec.dedup_by(|a, b| a.value == b.value);
        assert_eq!(values(&vec), vec![0, 1, 2]);
        assert_eq!(drops.get(), 3);

        drop(vec);
        assert_eq!(drops.get(), 6);
    }

    #[test]
    fn dedup_panic_keeps_every_element() {
        let drops = Rc::new(Cell::new(0));
        let mut vec: SboVec<Tracked, 8> = [0, 0, 1, 2, 2]
            .into_iter()
            .map(|value| Tracked::new(value, &drops))
            .collect();

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            vec.dedup_by(|a, b| {
                assert_ne!(a.value, 2, "same_bucket panicked");
                a.value == b.value
            });
        }));
        assert!(result.is_err());

        assert_eq!(drops.get(), 0);
        let mut remaining = values(&vec);
        remaining.sort_unstable();
        assert_eq!(remaining, vec![0, 0, 1, 2, 2]);

        drop(vec);
        assert_eq!(drops.get(), 5);
    }

    #[test]
    fn as_ref_as_mut_and_borrow() {
        use std::collections::HashSet;

        let mut vec: SboVec<u32, 4> = (0..3).collect();
        assert_eq!(AsRef::<[u32]>::as_ref(&vec), &[0, 1, 2]);
        AsMut::<[u32]>::as_mut(&mut vec)[0] = 10;
        BorrowMut::<[u32]>::borrow_mut(&mut vec)[1] = 11;
        assert_eq!(Borrow::<[u32]>::borrow(&vec), &[10, 11, 2]);

        // `Borrow<[T]>` allows looking up a set of vectors by a slice
        let set: HashSet<SboVec<u32, 4>> = [vec].into_iter().collect();
        assert!(set.contains(&[10, 11, 2][..]));
        assert!(!set.contains(&[10, 11][..]));
    }

    #[test]
    fn sbo_vec_macro() {
        let empty: SboVec<u32, 4> = sbo_vec![];
        assert!(empty.is_empty());

        let listed: SboVec<u32, 4> = sbo_vec![1, 2, 3,];
        assert_eq!(listed, [1, 2, 3]);
        assert!(!listed.spilled());

        let spilled: SboVec<u32, 2> = sbo_vec![1, 2, 3];
        assert!(spilled.spilled());
        assert_eq!(spilled, [1, 2, 3]);

        let repeated: SboVec<String, 4> = sbo_vec!["x".to_string(); 3];
        assert_eq!(repeated, ["x", "x", "x"]);

        let none: SboVec<String, 4> = sbo_vec!["x".to_string(); 0];
        assert!(none.is_empty());
    }
}
