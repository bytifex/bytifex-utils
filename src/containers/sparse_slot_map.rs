use std::mem::DropGuard;

use crate::containers::slot_map::{
    DefaultSlotMapIndex, MAX_REUSABLE_RELEASED_VERSION, SlotMapIndex,
};

const WORD_BITS: usize = u64::BITS as usize;

/// Iterates over the set bits of `bits`, lowest first, and yields `first_index` plus the
/// position of each.
struct SetBits {
    bits: u64,
    first_index: usize,
}

impl Iterator for SetBits {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        if self.bits == 0 {
            return None;
        }

        let position = self.bits.trailing_zeros() as usize;
        // clears the lowest set bit
        self.bits &= self.bits - 1;

        Some(self.first_index + position)
    }
}

/// The set of the free slots that may be reused, as one bit per slot.
///
/// Summary levels above the bits make finding the lowest slot of the set take one step per
/// level, however many slots there are.
#[derive(Default)]
struct FreeSlots {
    /// Bit `i` of a level is bit `i % 64` of its word `i / 64`. Bit `i` of `levels[0]` is set
    /// if slot `i` is in the set, and bit `i` of `levels[n + 1]` is set if word `i` of
    /// `levels[n]` is not zero. The last level has one word.
    levels: Vec<Vec<u64>>,
    /// The slots are `0..slot_count`; the bits past them are not set.
    slot_count: usize,
}

// The functions on the path of an insertion, a removal or an iteration step are `#[inline]`:
// they are not generic, so they would otherwise stay function calls in the other crates that
// use the map.
impl FreeSlots {
    fn with_capacity(slot_count: usize) -> Self {
        let mut free_slots = Self::default();
        free_slots.cover(slot_count);

        free_slots
    }

    /// Adds a slot after the last one. It is not in the set.
    #[inline]
    fn add_slot(&mut self) {
        self.slot_count += 1;
        self.cover(self.slot_count);
    }

    /// Makes the levels large enough for `slot_count` slots.
    fn cover(&mut self, slot_count: usize) {
        let mut word_count = slot_count.div_ceil(WORD_BITS);
        if word_count <= self.words().len() {
            return;
        }

        let mut level = 0;
        loop {
            if level == self.levels.len() {
                // the level below was the last one until now, so it had one word to summarize
                let summary = level
                    .checked_sub(1)
                    .is_some_and(|below| self.levels[below][0] != 0);
                self.levels.push(vec![u64::from(summary)]);
            }

            let words = &mut self.levels[level];
            if words.len() < word_count {
                words.resize(word_count, 0);
            }

            if word_count == 1 {
                break;
            }
            word_count = word_count.div_ceil(WORD_BITS);
            level += 1;
        }
    }

    #[inline]
    fn insert(&mut self, mut index: usize) {
        for words in &mut self.levels {
            let word = &mut words[index / WORD_BITS];
            let was_zero = *word == 0;
            *word |= 1 << (index % WORD_BITS);
            if !was_zero {
                // the summary bit of this word is set already
                break;
            }
            index /= WORD_BITS;
        }
    }

    #[inline]
    fn remove(&mut self, mut index: usize) {
        for words in &mut self.levels {
            let word = &mut words[index / WORD_BITS];
            *word &= !(1 << (index % WORD_BITS));
            if *word != 0 {
                // the summary bit of this word stays set
                break;
            }
            index /= WORD_BITS;
        }
    }

    /// Returns the lowest slot of the set.
    #[inline]
    fn lowest(&self) -> Option<usize> {
        let mut index = 0;
        for words in self.levels.iter().rev() {
            // only the word of the last level can be zero: every other word is reached through
            // its set summary bit
            let word = words[index];
            if word == 0 {
                return None;
            }
            index = index * WORD_BITS + word.trailing_zeros() as usize;
        }

        (!self.levels.is_empty()).then_some(index)
    }

    /// One bit per slot, set if the slot is in the set.
    #[inline]
    fn words(&self) -> &[u64] {
        self.levels.first().map_or(&[], |words| words)
    }

    /// The number of words that have a bit of a slot.
    #[inline]
    fn word_count(&self) -> usize {
        self.slot_count.div_ceil(WORD_BITS)
    }

    /// Returns the slots of word `word_index` that are not in the set, lowest first.
    ///
    /// `word_index` must be less than [`word_count`](Self::word_count).
    #[inline]
    fn not_free_in_word(&self, word_index: usize) -> SetBits {
        not_free_in_word(self.words()[word_index], word_index, self.slot_count)
    }

    /// Returns the slots that are not in the set, lowest first.
    #[inline]
    fn not_free(&self) -> NotFreeSlots<'_> {
        NotFreeSlots {
            words: self.words()[..self.word_count()].iter().enumerate(),
            slot_count: self.slot_count,
            current_word: SetBits {
                bits: 0,
                first_index: 0,
            },
        }
    }
}

/// Returns the slots of a word of [`FreeSlots::words`] that are not free, lowest first. `free`
/// is the word, which must have a bit of a slot, and `slot_count` the number of slots.
#[inline]
fn not_free_in_word(free: u64, word_index: usize, slot_count: usize) -> SetBits {
    let first_index = word_index * WORD_BITS;
    // 1..=64, as the word has a bit of a slot
    let slots_in_word = (slot_count - first_index).min(WORD_BITS);
    let slots = u64::MAX >> (WORD_BITS - slots_in_word);

    SetBits {
        bits: !free & slots,
        first_index,
    }
}

struct NotFreeSlots<'a> {
    /// The words after the current one.
    words: std::iter::Enumerate<std::slice::Iter<'a, u64>>,
    slot_count: usize,
    current_word: SetBits,
}

impl Iterator for NotFreeSlots<'_> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        loop {
            if let Some(index) = self.current_word.next() {
                return Some(index);
            }

            let (word_index, &free) = self.words.next()?;
            self.current_word = not_free_in_word(free, word_index, self.slot_count);
        }
    }
}

struct Slot<T> {
    /// Odd while the slot is occupied, even while it is free.
    version: isize,
    /// `Some` while the slot is occupied.
    value: Option<T>,
}

/// The slots of a map, handing out references to the objects of the occupied ones.
trait SlotValues {
    type Value;

    /// Returns the version and the object of slot `index`, or `None` if the slot is not
    /// occupied.
    ///
    /// `index` must be greater than in every earlier call.
    fn value_at(&mut self, index: usize) -> Option<(isize, Self::Value)>;
}

impl<'a, T> SlotValues for &'a [Slot<T>] {
    type Value = &'a T;

    fn value_at(&mut self, index: usize) -> Option<(isize, &'a T)> {
        let slots: &'a [Slot<T>] = self;
        let slot = slots.get(index)?;

        Some((slot.version, slot.value.as_ref()?))
    }
}

/// Hands out mutable references, each of which needs its slot taken out of the slice.
struct SlotsMut<'a, T> {
    rest: std::slice::IterMut<'a, Slot<T>>,
    /// The number of slots taken from `rest`.
    consumed: usize,
}

impl<'a, T> SlotValues for SlotsMut<'a, T> {
    type Value = &'a mut T;

    fn value_at(&mut self, index: usize) -> Option<(isize, &'a mut T)> {
        let slot = self.rest.nth(index - self.consumed)?;
        self.consumed = index + 1;

        Some((slot.version, slot.value.as_mut()?))
    }
}

/// Yields the objects of the occupied slots with their indices, in slot order.
struct OccupiedSlots<'a, Slots> {
    not_free: NotFreeSlots<'a>,
    slots: Slots,
    /// The number of occupied slots not yielded yet.
    remaining: usize,
}

impl<Slots: SlotValues> Iterator for OccupiedSlots<'_, Slots> {
    type Item = (DefaultSlotMapIndex, Slots::Value);

    fn next(&mut self) -> Option<Self::Item> {
        // stops before the free slots that may follow the last occupied one
        while self.remaining > 0 {
            let index = self.not_free.next()?;
            // a slot that is neither free nor occupied is a retired one
            if let Some((version, value)) = self.slots.value_at(index) {
                self.remaining -= 1;
                return Some((DefaultSlotMapIndex { index, version }, value));
            }
        }

        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

/// Stores every object in its slot, so inserting and removing an object never moves another.
///
/// Handles point to slots. Iteration visits the occupied slots in slot order and skips the
/// free ones, so it is not creation order once slots have been reused.
///
/// # Deterministic indices
///
/// An insertion reuses the free slot with the lowest index, and adds a slot only if none is
/// free. Indices and iteration order therefore depend only on the sequence of operations, never
/// on the objects, their type or the initial capacity. If the same operations are applied to
/// two maps, even ones with different object types, they return the same indices and iterate
/// in the same order. An index from one map can then be used with the other, e.g. to keep the
/// columns of a struct-of-arrays in separate maps.
///
/// "The same operations" means the same calls in the same order, with the same indices, and
/// the same outcomes where the caller decides them: whether an
/// [`insert_with_index`](Self::insert_with_index) callback succeeds, fails or panics, and
/// what each [`retain`](Self::retain) call to `keep` returns (`keep` visits objects in
/// iteration order, so the n-th calls of both maps visit corresponding objects).
pub struct SparseSlotMap<T, IndexType> {
    slots: Vec<Slot<T>>,
    free_slots: FreeSlots,
    /// The number of occupied slots.
    len: usize,
    _marker: std::marker::PhantomData<IndexType>,
}

impl<T, IndexType: SlotMapIndex> Default for SparseSlotMap<T, IndexType> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, IndexType: SlotMapIndex> SparseSlotMap<T, IndexType> {
    pub fn new() -> Self {
        Self::with_capacity(0)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        SparseSlotMap {
            slots: Vec::with_capacity(capacity),
            free_slots: FreeSlots::with_capacity(capacity),
            len: 0,
            _marker: Default::default(),
        }
    }

    pub fn insert(&mut self, value: T) -> IndexType {
        let (index, version) = match self.free_slots.lowest() {
            Some(index) => {
                self.free_slots.remove(index);
                let slot = &mut self.slots[index];
                slot.version += 1;
                slot.value = Some(value);

                (index, slot.version)
            }
            None => {
                let index = self.slots.len();
                let version = 1;
                self.slots.push(Slot {
                    version,
                    value: Some(value),
                });
                self.free_slots.add_slot();

                (index, version)
            }
        };
        self.len += 1;

        DefaultSlotMapIndex { index, version }.into()
    }

    /// Inserts the object returned by `f` and returns its index and a reference to it.
    ///
    /// `f` gets the new object's index before the object is stored. If `f` returns an error or
    /// panics, nothing is inserted, and the index `f` got never refers to an object.
    pub fn insert_with_index<ErrorType>(
        &mut self,
        f: impl FnOnce(&IndexType) -> Result<T, ErrorType>,
    ) -> Result<(IndexType, &T), ErrorType> {
        // Reserve a free slot. A fresh slot is added as a free placeholder (version 0), so both
        // cases are handled identically from here on.
        let index = match self.free_slots.lowest() {
            Some(index) => index,
            None => {
                let index = self.slots.len();
                self.slots.push(Slot {
                    version: 0,
                    value: None,
                });
                self.free_slots.add_slot();
                self.free_slots.insert(index);
                index
            }
        };

        let version = self.slots[index].version + 1;
        let map_index: IndexType = DefaultSlotMapIndex { index, version }.into();

        // `f` sees the handle before the slot is committed and may keep a copy of it. If `f`
        // fails or panics, the guard burns that version so it is never issued again.
        let guard = DropGuard::new(&mut *self, |map: &mut Self| map.burn_reserved_slot(index));
        let value = f(&map_index)?;
        let map = DropGuard::dismiss(guard);

        map.free_slots.remove(index);
        map.len += 1;

        let slot = &mut map.slots[index];
        slot.version = version;

        Ok((map_index, slot.value.insert(value)))
    }

    /// Skips the next version of the free slot `index`, so the index with that version never
    /// refers to an object. The slot stays free, or is retired if it passes
    /// [`MAX_REUSABLE_RELEASED_VERSION`].
    fn burn_reserved_slot(&mut self, index: usize) {
        let slot = &mut self.slots[index];
        // a free slot's version is even and at most MAX_REUSABLE_RELEASED_VERSION, so adding 2
        // keeps it even (free) and cannot overflow
        slot.version += 2;
        if slot.version > MAX_REUSABLE_RELEASED_VERSION {
            self.free_slots.remove(index);
        }
    }

    /// Removes the object `index` points to and returns it, or `None` if `index` does not
    /// point to a live object.
    pub fn remove(&mut self, index: IndexType) -> Option<T> {
        let index: DefaultSlotMapIndex = index.into();
        let slot = self.slots.get(index.index)?;
        if slot.version != index.version {
            return None;
        }

        self.take_at(index.index)
    }

    /// Takes the object out of slot `index` and returns it, or `None` if the slot is not
    /// occupied. The slot becomes free and reusable, or is retired if its version passes
    /// [`MAX_REUSABLE_RELEASED_VERSION`].
    fn take_at(&mut self, index: usize) -> Option<T> {
        let slot = &mut self.slots[index];
        let value = slot.value.take()?;

        // an occupied slot's version is odd and at most MAX_REUSABLE_RELEASED_VERSION + 1, so
        // this cannot overflow
        slot.version += 1;
        if slot.version <= MAX_REUSABLE_RELEASED_VERSION {
            self.free_slots.insert(index);
        }
        self.len -= 1;

        Some(value)
    }

    pub fn get(&self, index: IndexType) -> Option<&T> {
        let index: DefaultSlotMapIndex = index.into();
        let slot = self.slots.get(index.index)?;
        if slot.version == index.version {
            slot.value.as_ref()
        } else {
            None
        }
    }

    pub fn get_mut(&mut self, index: IndexType) -> Option<&mut T> {
        let index: DefaultSlotMapIndex = index.into();
        let slot = self.slots.get_mut(index.index)?;
        if slot.version == index.version {
            slot.value.as_mut()
        } else {
            None
        }
    }

    pub fn iter(&self) -> SparseSlotMapIter<'_, T> {
        SparseSlotMapIter {
            occupied_slots: self.occupied_slots(),
        }
    }

    pub fn iter_mut(&mut self) -> SparseSlotMapIterMut<'_, T> {
        SparseSlotMapIterMut {
            occupied_slots: OccupiedSlots {
                not_free: self.free_slots.not_free(),
                slots: SlotsMut {
                    rest: self.slots.iter_mut(),
                    consumed: 0,
                },
                remaining: self.len,
            },
        }
    }

    /// Iterates over the objects together with their handles, in the same order as
    /// [`iter`](Self::iter).
    pub fn iter_with_index(&self) -> impl Iterator<Item = (IndexType, &T)> {
        self.occupied_slots()
            .map(|(index, value)| (index.into(), value))
    }

    fn occupied_slots(&self) -> OccupiedSlots<'_, &[Slot<T>]> {
        OccupiedSlots {
            not_free: self.free_slots.not_free(),
            slots: &self.slots,
            remaining: self.len,
        }
    }

    /// Keeps only the objects for which `keep` returns `true` and removes the others, like
    /// [`Vec::retain`]. `keep` is called exactly once for each object, in iteration order, and
    /// the kept objects stay in that order.
    ///
    /// ```
    /// # use bytifex_utils::containers::{slot_map::DefaultSlotMapIndex, sparse_slot_map::SparseSlotMap};
    /// let mut map = SparseSlotMap::<u32, DefaultSlotMapIndex>::new();
    /// for value in 0..10 {
    ///     map.insert(value);
    /// }
    ///
    /// map.retain(|value| value % 2 == 1);
    ///
    /// assert!(map.iter().eq(&[1, 3, 5, 7, 9]));
    /// ```
    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        for word_index in 0..self.free_slots.word_count() {
            // the slots of the word are read before any of them is freed
            for index in self.free_slots.not_free_in_word(word_index) {
                // a slot without an object is a retired one
                if self.slots[index].value.as_ref().is_none_or(&mut keep) {
                    continue;
                }
                self.take_at(index);
            }
        }
    }

    /// Removes all objects and returns them as an iterator, in iteration order. Indices from
    /// before the drain no longer refer to an object, as after [`remove`](Self::remove).
    pub fn drain(&mut self) -> SparseSlotMapDrain<T> {
        let mut values = Vec::with_capacity(self.len);
        for word_index in 0..self.free_slots.word_count() {
            // the slots of the word are read before any of them is freed
            for index in self.free_slots.not_free_in_word(word_index) {
                values.extend(self.take_at(index));
            }
        }

        SparseSlotMapDrain {
            inner_iterator: values.into_iter(),
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

crate::containers::slot_map::impl_slot_map!(SparseSlotMap);

pub struct SparseSlotMapIter<'a, T> {
    occupied_slots: OccupiedSlots<'a, &'a [Slot<T>]>,
}

impl<'a, T> Iterator for SparseSlotMapIter<'a, T> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        self.occupied_slots.next().map(|(_, value)| value)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.occupied_slots.size_hint()
    }
}

pub struct SparseSlotMapIterMut<'a, T> {
    occupied_slots: OccupiedSlots<'a, SlotsMut<'a, T>>,
}

impl<'a, T> Iterator for SparseSlotMapIterMut<'a, T> {
    type Item = &'a mut T;

    fn next(&mut self) -> Option<Self::Item> {
        self.occupied_slots.next().map(|(_, value)| value)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.occupied_slots.size_hint()
    }
}

pub struct SparseSlotMapDrain<T> {
    inner_iterator: std::vec::IntoIter<T>,
}

impl<T> Iterator for SparseSlotMapDrain<T> {
    type Item = T;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner_iterator.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner_iterator.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use crate::infallible::UnwrapInfallible;

    use super::*;

    type Map<T> = SparseSlotMap<T, DefaultSlotMapIndex>;

    fn handle(index: usize, version: isize) -> DefaultSlotMapIndex {
        DefaultSlotMapIndex { index, version }
    }

    /// A map with the objects "item0", "item1", ... and their indices.
    fn items(count: usize) -> (Map<String>, Vec<DefaultSlotMapIndex>) {
        let mut map = Map::new();
        let indices = (0..count)
            .map(|item| map.insert(format!("item{item}")))
            .collect();

        (map, indices)
    }

    fn values(map: &Map<String>) -> Vec<&str> {
        map.iter().map(String::as_str).collect()
    }

    #[test]
    fn free_slots_match_a_model_across_levels() {
        let mut rng = fastrand::Rng::with_seed(0xf5ee);
        let mut free_slots = FreeSlots::default();
        let mut model = BTreeSet::new();
        assert_eq!(free_slots.lowest(), None);
        assert_eq!(free_slots.not_free().next(), None);

        // more than 64 * 64 slots need three levels
        for step in 0..30_000 {
            match rng.u8(0..10) {
                0..2 => free_slots.add_slot(),
                2..6 if free_slots.slot_count > 0 => {
                    let index = rng.usize(..free_slots.slot_count);
                    free_slots.insert(index);
                    model.insert(index);
                }
                6..9 if free_slots.slot_count > 0 => {
                    let index = rng.usize(..free_slots.slot_count);
                    free_slots.remove(index);
                    model.remove(&index);
                }
                9 => {
                    // empties the set from its low end
                    for _ in 0..rng.usize(..200) {
                        let lowest = free_slots.lowest();
                        assert_eq!(lowest, model.pop_first());
                        if let Some(lowest) = lowest {
                            free_slots.remove(lowest);
                        }
                    }
                }
                _ => {}
            }

            assert_eq!(free_slots.lowest(), model.first().copied());
            if step % 500 == 0 {
                let not_free = (0..free_slots.slot_count).filter(|index| !model.contains(index));
                assert!(free_slots.not_free().eq(not_free));
            }
        }
        assert_eq!(free_slots.levels.len(), 3);
    }

    #[test]
    fn free_slots_capacity_does_not_add_slots() {
        let mut free_slots = FreeSlots::with_capacity(1000);
        assert_eq!(free_slots.lowest(), None);
        assert_eq!(free_slots.not_free().next(), None);

        free_slots.add_slot();
        assert_eq!(free_slots.not_free().collect::<Vec<_>>(), vec![0]);
        free_slots.insert(0);
        assert_eq!(free_slots.lowest(), Some(0));
        assert_eq!(free_slots.not_free().next(), None);
    }

    #[test]
    fn insert_remove_insert() {
        let (mut map, indices) = items(5);

        for (slot, &index) in indices.iter().enumerate() {
            assert_eq!(index, handle(slot, 1));
            assert_eq!(map.get(index), Some(&format!("item{slot}")));
        }

        assert_eq!(map.remove(indices[2]), Some("item2".to_string()));
        assert_eq!(map.remove(indices[1]), Some("item1".to_string()));
        assert_eq!(map.remove(indices[4]), Some("item4".to_string()));

        // the lowest free slot is reused first, then the next one
        let index5 = map.insert("item5".to_string());
        assert_eq!(index5, handle(1, 3));
        assert_eq!(map.get(index5), Some(&"item5".to_string()));
        assert_eq!(map.insert("item6".to_string()), handle(2, 3));
        assert_eq!(map.insert("item7".to_string()), handle(4, 3));
        assert_eq!(map.insert("item8".to_string()), handle(5, 1));
    }

    #[test]
    fn accessing_removed_object() {
        let (mut map, indices) = items(5);
        assert_eq!(map.len(), 5);

        for removed in [2, 1, 4] {
            assert_eq!(map.remove(indices[removed]), Some(format!("item{removed}")));
        }
        assert_eq!(map.len(), 2);

        for removed in [1, 2, 4] {
            assert_eq!(map.get(indices[removed]), None);
            assert_eq!(map.get_mut(indices[removed]), None);
            assert_eq!(map.remove(indices[removed]), None);
        }
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn stale_index_does_not_reach_the_next_object_of_its_slot() {
        let (mut map, indices) = items(2);

        assert_eq!(map.remove(indices[0]), Some("item0".to_string()));
        let reused = map.insert("new".to_string());
        assert_eq!(reused.index, indices[0].index);

        assert_eq!(map.get(indices[0]), None);
        assert_eq!(map.get_mut(indices[0]), None);
        assert_eq!(map.remove(indices[0]), None);
        assert_eq!(map.get(reused), Some(&"new".to_string()));
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn index_past_the_last_slot_points_to_nothing() {
        let (mut map, _indices) = items(2);

        assert_eq!(map.get(handle(2, 1)), None);
        assert_eq!(map.get_mut(handle(2, 1)), None);
        assert_eq!(map.remove(handle(2, 1)), None);
        assert_eq!(map.get(DefaultSlotMapIndex::invalid()), None);
    }

    #[test]
    fn insert_with_index_passes_the_index_it_returns() {
        let mut map = Map::<String>::new();

        let mut seen = DefaultSlotMapIndex::invalid();
        let (index, value) = map
            .insert_with_index(|index| {
                seen = *index;
                Ok(format!("slot {}", index.index))
            })
            .infallible();

        assert_eq!(value, "slot 0");
        assert_eq!(index, seen);
        assert_eq!(map.get(index), Some(&"slot 0".to_string()));
        assert_eq!(map.len(), 1);
    }

    /// Calls `insert_with_index` with a callback that leaks its handle and then fails.
    fn leak_handle_and_fail(map: &mut Map<String>) -> DefaultSlotMapIndex {
        let mut leaked = DefaultSlotMapIndex::invalid();
        let result = map.insert_with_index(|index| {
            leaked = *index;
            Err::<String, ()>(())
        });
        assert!(result.is_err());
        leaked
    }

    #[test]
    fn failed_insert_with_index_on_fresh_slot_burns_handle() {
        let mut map = Map::<String>::new();

        let leaked = leak_handle_and_fail(&mut map);
        assert_eq!(map.len(), 0);
        assert_eq!(map.iter().count(), 0);

        // the slot is reused, but with a version the callback never saw
        let index = map.insert("item0".to_string());
        assert_eq!(index, handle(0, 3));
        assert_eq!(map.get(leaked), None);
        assert_eq!(map.remove(leaked), None);
        assert_eq!(map.get(index), Some(&"item0".to_string()));
    }

    #[test]
    fn failed_insert_with_index_on_free_slot_burns_handle() {
        let (mut map, indices) = items(1);
        assert_eq!(map.remove(indices[0]), Some("item0".to_string()));

        let leaked = leak_handle_and_fail(&mut map);
        assert_eq!(map.len(), 0);

        let index = map
            .insert_with_index(|_index| Ok("item1".to_string()))
            .infallible()
            .0;
        assert_eq!(index, handle(0, 5));
        assert_eq!(map.get(leaked), None);
        assert_eq!(map.remove(leaked), None);
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn panicking_insert_with_index_burns_handle() {
        let mut map = Map::<String>::new();

        let mut leaked = DefaultSlotMapIndex::invalid();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = map.insert_with_index(|index| -> Result<String, ()> {
                leaked = *index;
                panic!("callback panicked");
            });
        }));
        assert!(result.is_err());
        assert_eq!(map.len(), 0);

        let index = map.insert("item0".to_string());
        assert_ne!(index, leaked);
        assert_eq!(map.get(leaked), None);
    }

    #[test]
    fn slot_is_retired_before_version_overflow() {
        let (mut map, _indices) = items(1);

        // fast-forward slot 0 to the last version that may still be reused
        map.slots[0].version = MAX_REUSABLE_RELEASED_VERSION - 1;
        let index = handle(0, MAX_REUSABLE_RELEASED_VERSION - 1);
        assert_eq!(map.remove(index), Some("item0".to_string()));

        let index = map.insert("reused".to_string());
        assert_eq!(index, handle(0, MAX_REUSABLE_RELEASED_VERSION + 1));

        // the next reuse would come too close to overflow: the slot is retired
        assert_eq!(map.remove(index), Some("reused".to_string()));
        assert_eq!(map.insert("fresh".to_string()), handle(1, 1));
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn failed_insert_with_index_retires_slot_near_overflow() {
        let (mut map, _indices) = items(1);

        // slot 0 is free with the highest reusable version
        map.slots[0].version = MAX_REUSABLE_RELEASED_VERSION - 1;
        let index = handle(0, MAX_REUSABLE_RELEASED_VERSION - 1);
        assert_eq!(map.remove(index), Some("item0".to_string()));

        // burning a version pushes the slot past the limit, so it must be retired
        let leaked = leak_handle_and_fail(&mut map);
        assert_eq!(leaked.index, 0);

        assert_eq!(map.insert("fresh".to_string()), handle(1, 1));
        assert_eq!(map.get(leaked), None);
    }

    #[test]
    fn retired_slots_are_skipped() {
        let (mut map, indices) = items(3);

        // freeing slot 1 with this version retires it
        map.slots[1].version = MAX_REUSABLE_RELEASED_VERSION + 1;
        let index = handle(1, MAX_REUSABLE_RELEASED_VERSION + 1);
        assert_eq!(map.remove(index), Some("item1".to_string()));

        assert_eq!(map.len(), 2);
        assert_eq!(values(&map), vec!["item0", "item2"]);
        assert_eq!(map.iter().size_hint(), (2, Some(2)));
        assert_eq!(
            map.iter_with_index()
                .map(|(index, _)| index)
                .collect::<Vec<_>>(),
            vec![indices[0], indices[2]]
        );

        map.retain(|item| item != "item0");
        assert_eq!(values(&map), vec!["item2"]);
        assert_eq!(map.drain().collect::<Vec<_>>(), vec!["item2".to_string()]);
        assert!(map.is_empty());

        // slots 0 and 2 are reused, the retired slot 1 never is
        assert_eq!(map.insert("a".to_string()).index, 0);
        assert_eq!(map.insert("b".to_string()).index, 2);
        assert_eq!(map.insert("c".to_string()).index, 3);
    }

    #[test]
    fn iteration_on_empty() {
        let mut map = Map::<String>::new();

        assert_eq!(map.iter().next(), None);
        assert_eq!(map.iter_mut().next(), None);
        assert_eq!(map.iter_with_index().count(), 0);

        // only free slots are left
        let index = map.insert("item0".to_string());
        assert_eq!(map.remove(index), Some("item0".to_string()));
        assert_eq!(map.iter().next(), None);
        assert_eq!(map.iter_mut().next(), None);
        assert_eq!(map.iter_with_index().count(), 0);
    }

    #[test]
    fn remove_keeps_the_other_objects_in_place() {
        let (mut map, indices) = items(4);
        assert_eq!(values(&map), vec!["item0", "item1", "item2", "item3"]);

        assert_eq!(map.remove(indices[1]), Some("item1".to_string()));
        assert_eq!(values(&map), vec!["item0", "item2", "item3"]);

        assert_eq!(map.remove(indices[3]), Some("item3".to_string()));
        assert_eq!(values(&map), vec!["item0", "item2"]);
        assert_eq!(map.get(indices[0]), Some(&"item0".to_string()));
        assert_eq!(map.get(indices[2]), Some(&"item2".to_string()));
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn iteration_is_in_slot_order() {
        let (mut map, indices) = items(3);
        assert_eq!(map.remove(indices[0]), Some("item0".to_string()));

        // reuses slot 0, so the newest object comes first
        let index3 = map.insert("item3".to_string());
        assert_eq!(index3.index, 0);
        assert_eq!(values(&map), vec!["item3", "item1", "item2"]);

        let pairs: Vec<_> = map.iter_with_index().collect();
        assert_eq!(
            pairs,
            vec![
                (index3, &"item3".to_string()),
                (indices[1], &"item1".to_string()),
                (indices[2], &"item2".to_string()),
            ]
        );
        for (index, value) in pairs {
            assert_eq!(map.get(index), Some(value));
        }
    }

    #[test]
    fn iter_mut_changes_the_objects() {
        let (mut map, indices) = items(4);
        assert_eq!(map.remove(indices[1]), Some("item1".to_string()));

        for item in map.iter_mut() {
            item.push_str(" changed");
        }
        *map.get_mut(indices[3]).unwrap() += " twice";

        assert_eq!(
            values(&map),
            vec!["item0 changed", "item2 changed", "item3 changed twice"]
        );
    }

    #[test]
    fn iteration_skips_free_slots_across_words() {
        let mut map = Map::<usize>::new();
        let indices: Vec<_> = (0..300).map(|value| map.insert(value)).collect();

        // frees single slots, whole words and the last slots
        let kept =
            |value: &usize| value.is_multiple_of(7) && !(64..192).contains(value) && *value < 290;
        for (value, &index) in indices.iter().enumerate() {
            if !kept(&value) {
                assert_eq!(map.remove(index), Some(value));
            }
        }

        let expected: Vec<usize> = (0..300).filter(kept).collect();
        assert_eq!(map.len(), expected.len());
        assert!(map.iter().eq(&expected));
        assert!(map.iter_mut().map(|value| *value).eq(expected.clone()));
        assert!(
            map.iter_with_index()
                .eq(expected.iter().map(|value| (indices[*value], value)))
        );
    }

    #[test]
    fn iterators_report_the_number_of_objects_left() {
        let (mut map, indices) = items(5);
        assert_eq!(map.remove(indices[1]), Some("item1".to_string()));
        assert_eq!(map.remove(indices[4]), Some("item4".to_string()));

        let mut iter = map.iter();
        assert_eq!(iter.size_hint(), (3, Some(3)));
        iter.next();
        assert_eq!(iter.size_hint(), (2, Some(2)));
        assert_eq!(iter.by_ref().count(), 2);
        assert_eq!(iter.size_hint(), (0, Some(0)));
        assert_eq!(iter.next(), None);

        assert_eq!(map.iter_with_index().size_hint(), (3, Some(3)));
        assert_eq!(map.iter_mut().size_hint(), (3, Some(3)));
        assert_eq!(map.drain().size_hint(), (3, Some(3)));
    }

    #[test]
    fn retain_on_empty() {
        let mut map = Map::<String>::new();

        map.retain(|_| panic!("called on an empty map"));
        assert!(map.is_empty());
    }

    #[test]
    fn retain_calls_keep_once_per_object_and_keeps_the_order() {
        let mut map = Map::<u32>::new();
        let indices: Vec<_> = (0..200).map(|value| map.insert(value)).collect();

        // removes runs of consecutive objects, including the last one
        let mut visited = Vec::new();
        map.retain(|&value| {
            visited.push(value);
            value.is_multiple_of(3) && value != 198
        });

        assert_eq!(visited, (0..200).collect::<Vec<_>>());
        assert!(map.iter().copied().eq((0..198).step_by(3)));
        assert_eq!(map.len(), 66);

        // kept handles still work, removed ones are stale
        for (value, index) in (0u32..).zip(indices) {
            if value.is_multiple_of(3) && value != 198 {
                assert_eq!(map.get(index), Some(&value));
            } else {
                assert_eq!(map.get(index), None);
            }
        }
    }

    #[test]
    fn retain_frees_slots_for_reuse() {
        let (mut map, indices) = items(3);

        map.retain(|item| item == "item1");
        assert_eq!(map.len(), 1);

        let index3 = map.insert("item3".to_string());
        assert_eq!(index3, handle(0, 3));
        assert_eq!(map.insert("item4".to_string()), handle(2, 3));
        assert_eq!(map.get(indices[0]), None);
        assert_eq!(values(&map), vec!["item3", "item1", "item4"]);
    }

    #[test]
    fn drain_on_empty() {
        let mut map = Map::<String>::new();

        assert_eq!(map.drain().next(), None);
        assert!(map.is_empty());
    }

    #[test]
    fn drain_returns_all_objects_and_empties_the_map() {
        let (mut map, indices) = items(3);
        assert_eq!(map.remove(indices[1]), Some("item1".to_string()));
        let _index3 = map.insert("item3".to_string());

        let drained: Vec<_> = map.drain().collect();

        assert_eq!(drained, vec!["item0", "item3", "item2"]);
        assert!(map.is_empty());
        assert_eq!(map.len(), 0);
        assert_eq!(map.iter().count(), 0);
    }

    #[test]
    fn dropping_the_drain_iterator_still_empties_the_map() {
        let (mut map, _indices) = items(3);

        drop(map.drain());

        assert!(map.is_empty());
        assert_eq!(map.iter().count(), 0);
    }

    #[test]
    fn indices_from_before_drain_stay_stale() {
        let (mut map, indices) = items(2);
        drop(map.drain());

        // the slots are reused from the lowest one, with new versions
        let new0 = map.insert("new0".to_string());
        let new1 = map.insert("new1".to_string());
        assert_eq!((new0, new1), (handle(0, 3), handle(1, 3)));

        assert_eq!(map.get(indices[0]), None);
        assert_eq!(map.get(indices[1]), None);
        assert_eq!(map.remove(indices[0]), None);
        assert_eq!(values(&map), vec!["new0", "new1"]);
    }

    #[test]
    fn drain_retires_slots_near_version_overflow() {
        let (mut map, _indices) = items(1);

        // slot 0 is live with the highest version that may still be freed for reuse
        map.slots[0].version = MAX_REUSABLE_RELEASED_VERSION + 1;
        drop(map.drain());

        // freeing it would come too close to overflow: the slot is retired
        assert_eq!(map.insert("fresh".to_string()), handle(1, 1));
    }

    /// Applies random operations to a map, to a second map with another object type and
    /// capacity, and to a model of what the slots should hold.
    #[test]
    fn random_operations_match_a_model() {
        let mut rng = fastrand::Rng::with_seed(0x5107);
        let mut map = Map::<u32>::new();
        let mut other = Map::<()>::with_capacity(300);
        // the live objects by slot
        let mut model = BTreeMap::<usize, (DefaultSlotMapIndex, u32)>::new();
        let mut slot_count = 0;
        let mut issued = Vec::new();

        for step in 0..20_000 {
            let lowest_free = (0..slot_count)
                .find(|slot| !model.contains_key(slot))
                .unwrap_or(slot_count);

            match rng.u16(0..1000) {
                0..400 => {
                    let index = map.insert(step);
                    assert_eq!(other.insert(()), index);
                    assert_eq!(index.index, lowest_free);
                    assert_eq!(model.insert(index.index, (index, step)), None);
                    slot_count = slot_count.max(lowest_free + 1);
                    issued.push(index);
                }
                400..500 => {
                    let (index, value) = map.insert_with_index(|_| Ok(step)).infallible();
                    assert_eq!(*value, step);
                    assert_eq!(other.insert_with_index(|_| Ok(())).infallible().0, index);
                    assert_eq!(index.index, lowest_free);
                    assert_eq!(model.insert(index.index, (index, step)), None);
                    slot_count = slot_count.max(lowest_free + 1);
                    issued.push(index);
                }
                500..550 => {
                    let mut leaked = DefaultSlotMapIndex::invalid();
                    let result = map.insert_with_index(|index| {
                        leaked = *index;
                        Err::<u32, ()>(())
                    });
                    assert!(result.is_err());
                    assert!(other.insert_with_index(|_| Err::<(), ()>(())).is_err());
                    // the slot it reserved stays, as a free one
                    assert_eq!(leaked.index, lowest_free);
                    slot_count = slot_count.max(lowest_free + 1);
                    issued.push(leaked);
                }
                550..900 if !issued.is_empty() => {
                    // may be live, stale or never have referred to an object
                    let index = issued[rng.usize(..issued.len())];
                    let expected = match model.get(&index.index) {
                        Some(&(live, value)) if live == index => {
                            model.remove(&index.index);
                            Some(value)
                        }
                        _ => None,
                    };
                    assert_eq!(map.get(index).copied(), expected);
                    assert_eq!(map.remove(index), expected);
                    assert_eq!(other.remove(index).is_some(), expected.is_some());
                }
                900..903 => {
                    let divisor = rng.u32(2..5);
                    let keep = |value: &u32| !value.is_multiple_of(divisor);

                    let mut decisions = model.values().map(|(_, value)| keep(value));
                    other.retain(|_| decisions.next().unwrap());
                    map.retain(keep);
                    model.retain(|_, (_, value)| keep(value));
                }
                903..904 => {
                    let drained: Vec<u32> = map.drain().collect();
                    assert!(drained.iter().eq(model.values().map(|(_, value)| value)));
                    assert_eq!(other.drain().count(), drained.len());
                    model.clear();
                }
                _ => {}
            }

            assert_eq!(map.len(), model.len());
            assert_eq!(map.is_empty(), model.is_empty());
            assert_eq!(map.iter().size_hint(), (model.len(), Some(model.len())));
            assert!(map.iter().eq(model.values().map(|(_, value)| value)));
            assert!(
                map.iter_with_index()
                    .eq(model.values().map(|(index, value)| (*index, value)))
            );
            assert!(
                other
                    .iter_with_index()
                    .map(|(index, _)| index)
                    .eq(model.values().map(|(index, _)| *index))
            );
        }

        // the run used several bitmap words
        assert_eq!(map.slots.len(), slot_count);
        assert!(slot_count > 2 * WORD_BITS);
    }
}
