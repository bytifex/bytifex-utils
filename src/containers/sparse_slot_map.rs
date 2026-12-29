use std::{mem::DropGuard, num::NonZeroU64};

#[cfg(feature = "serde")]
use crate::containers::slot_map_serde::{self, SlotMapData};
use crate::containers::{
    free_slots::{FreeSlots, MaybeOccupiedSlots, MaybeOccupiedWord, SetBits},
    slot_map::{FIRST_VERSION, MAX_REUSABLE_RELEASED_VERSION, SlotMapIndex, version_after},
};

struct Slot<T> {
    /// Odd while the slot is occupied, even while it is free.
    version: NonZeroU64,
    /// `Some` while the slot is occupied.
    value: Option<T>,
}

/// The slots of a map, handing out references to the objects of the occupied ones.
trait SlotValues {
    type Value;

    /// Returns the version and the object of slot `index`, or `None` if the slot is not
    /// occupied.
    ///
    /// `index` must be greater than every slot asked for before.
    fn value_at(&mut self, index: usize) -> Option<(NonZeroU64, Self::Value)>;

    /// Returns the version of every slot in `slots`, in order, each with the object of the
    /// slot if it is occupied.
    ///
    /// `slots.start` must be greater than every slot asked for before.
    fn values_in(
        &mut self,
        slots: std::ops::Range<usize>,
    ) -> impl Iterator<Item = (NonZeroU64, Option<Self::Value>)>;
}

impl<'a, T> SlotValues for &'a [Slot<T>] {
    type Value = &'a T;

    fn value_at(&mut self, index: usize) -> Option<(NonZeroU64, &'a T)> {
        let slots: &'a [Slot<T>] = self;
        let slot = slots.get(index)?;

        Some((slot.version, slot.value.as_ref()?))
    }

    fn values_in(
        &mut self,
        slots: std::ops::Range<usize>,
    ) -> impl Iterator<Item = (NonZeroU64, Option<&'a T>)> {
        let all_slots: &'a [Slot<T>] = self;

        all_slots[slots]
            .iter()
            .map(|slot| (slot.version, slot.value.as_ref()))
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

    fn value_at(&mut self, index: usize) -> Option<(NonZeroU64, &'a mut T)> {
        let slot = self.rest.nth(index - self.consumed)?;
        self.consumed = index + 1;

        Some((slot.version, slot.value.as_mut()?))
    }

    fn values_in(
        &mut self,
        slots: std::ops::Range<usize>,
    ) -> impl Iterator<Item = (NonZeroU64, Option<&'a mut T>)> {
        let rest = std::mem::take(&mut self.rest).into_slice();
        let (asked_for, rest) = rest[slots.start - self.consumed..].split_at_mut(slots.len());
        self.rest = rest.iter_mut();
        self.consumed = slots.end;

        asked_for
            .iter_mut()
            .map(|slot| (slot.version, slot.value.as_mut()))
    }
}

/// Yields the objects of the occupied slots with their indices, in slot order.
struct OccupiedSlots<'a, Slots> {
    maybe_occupied: MaybeOccupiedSlots<'a>,
    slots: Slots,
    /// The number of occupied slots not yielded yet.
    remaining: usize,
}

impl<Slots: SlotValues> Iterator for OccupiedSlots<'_, Slots> {
    type Item = (SlotMapIndex, Slots::Value);

    fn next(&mut self) -> Option<Self::Item> {
        // stops before the free slots that may follow the last occupied one
        while self.remaining > 0 {
            let index = self.maybe_occupied.next()?;
            // the others are cached free slots and retired ones
            if let Some((version, value)) = self.slots.value_at(index) {
                self.remaining -= 1;
                return Some((SlotMapIndex::new(index, version), value));
            }
        }

        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }

    /// Visits the slots a bitmap word at a time, and walks the slots of a word without a free
    /// slot as a plain slice.
    fn fold<Accumulator, F>(mut self, init: Accumulator, mut f: F) -> Accumulator
    where
        F: FnMut(Accumulator, Self::Item) -> Accumulator,
    {
        let mut accumulator = init;
        while let Some(word) = self.maybe_occupied.next_word() {
            match word {
                MaybeOccupiedWord::Whole(slots) => {
                    let first = slots.start;
                    for (offset, (version, value)) in self.slots.values_in(slots).enumerate() {
                        if let Some(value) = value {
                            let index = SlotMapIndex::new(first + offset, version);
                            accumulator = f(accumulator, (index, value));
                        }
                    }
                }
                MaybeOccupiedWord::Part(slots) => {
                    for index in slots {
                        if let Some((version, value)) = self.slots.value_at(index) {
                            let index = SlotMapIndex::new(index, version);
                            accumulator = f(accumulator, (index, value));
                        }
                    }
                }
            }
        }

        accumulator
    }
}

/// Stores every object in its slot, so inserting and removing an object never moves another.
///
/// Handles point to slots. Iteration visits the occupied slots in slot order and skips the
/// free ones, so it is not creation order once slots have been reused.
///
/// # Indices
///
/// The map hands out [`SlotMapIndex<Tag>`](SlotMapIndex) and accepts no index with another
/// tag. `Tag` is `T` unless another type is given, e.g. to tell two maps of the same objects
/// apart, or [`AnyType`](crate::containers::slot_map::AnyType) for indices without a type.
///
/// # Deterministic indices
///
/// An insertion reuses the free slot with the lowest index, and adds a slot only if none is
/// free. Indices and iteration order therefore depend only on the sequence of operations, never
/// on the objects, their type, the initial capacity or the size of the free slot cache. If the
/// same operations are applied to two maps, even ones with different object types, they return
/// the same indices and iterate in the same order. An index from one map can then be used with
/// the other (after a [`cast`](SlotMapIndex::cast), if their tags differ), e.g. to keep the
/// columns of a struct-of-arrays in separate maps.
///
/// "The same operations" means the same calls in the same order, with the same indices, and
/// the same outcomes where the caller decides them: whether an
/// [`insert_with_index`](Self::insert_with_index) callback succeeds, fails or panics, and
/// what each [`retain`](Self::retain) call to `keep` returns (`keep` visits objects in
/// iteration order, so the n-th calls of both maps visit corresponding objects).
///
/// # Free slot cache
///
/// Up to `FREE_CACHE_SIZE` of the lowest free slots are kept in a cache, from which they are
/// reused in fewer steps than the other free slots. Removing one object and inserting another,
/// again and again, uses the cache only. A larger cache also serves longer runs of removals
/// that are followed by as many insertions, and takes `FREE_CACHE_SIZE` more machine words in
/// the map; `0` turns the cache off. The size does not change the indices the map returns.
///
/// # Serialization
///
/// With the `serde` feature the map is saved as the version of every slot and the occupied
/// slots with their objects, e.g. as `{"versions":[1,2,1],"objects":[[0,"a"],[2,"c"]]}` in
/// JSON. The size of the free slot cache is not saved, so the map can be loaded with another.
///
/// A loaded map continues where the saved one was: every index refers to the same object as
/// before, or to nothing as before, and the same operations return the same indices. Loading
/// fails if no map can be in the saved state, e.g. if a slot has two objects. The objects may
/// be listed in any order.
pub struct SparseSlotMap<T, Tag: ?Sized = T, const FREE_CACHE_SIZE: usize = 16> {
    slots: Vec<Slot<T>>,
    free_slots: FreeSlots<FREE_CACHE_SIZE>,
    /// The number of occupied slots.
    len: usize,
    /// A function pointer type, so that the map does not depend on the auto traits or the
    /// size of the tag.
    _marker: std::marker::PhantomData<fn() -> Tag>,
}

impl<T, Tag: ?Sized, const FREE_CACHE_SIZE: usize> Default
    for SparseSlotMap<T, Tag, FREE_CACHE_SIZE>
{
    fn default() -> Self {
        Self::new()
    }
}

impl<T, Tag: ?Sized, const FREE_CACHE_SIZE: usize> SparseSlotMap<T, Tag, FREE_CACHE_SIZE> {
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

    pub fn insert(&mut self, value: T) -> SlotMapIndex<Tag> {
        let (index, version) = match self.free_slots.take_lowest() {
            Some(index) => {
                let slot = &mut self.slots[index];
                slot.version = version_after(slot.version, 1);
                slot.value = Some(value);

                (index, slot.version)
            }
            None => {
                let index = self.slots.len();
                let version = FIRST_VERSION;
                self.slots.push(Slot {
                    version,
                    value: Some(value),
                });
                self.free_slots.add_slot();

                (index, version)
            }
        };
        self.len += 1;

        SlotMapIndex::new(index, version)
    }

    /// Inserts the object returned by `f` and returns its index and a reference to it.
    ///
    /// `f` gets the new object's index before the object is stored. If `f` returns an error or
    /// panics, nothing is inserted, and the index `f` got never refers to an object.
    pub fn insert_with_index<ErrorType>(
        &mut self,
        f: impl FnOnce(&SlotMapIndex<Tag>) -> Result<T, ErrorType>,
    ) -> Result<(SlotMapIndex<Tag>, &T), ErrorType> {
        // The lowest free slot, or else a fresh one, which is `slots.len()` and is not added
        // before `f` has returned.
        let (index, version) = match self.free_slots.lowest() {
            Some(index) => (index, version_after(self.slots[index].version, 1)),
            None => (self.slots.len(), FIRST_VERSION),
        };
        let map_index = SlotMapIndex::new(index, version);

        // `f` sees the handle before the slot is committed and may keep a copy of it. If `f`
        // fails or panics, the guard burns that version so it is never issued again.
        let guard = DropGuard::new(&mut *self, |map: &mut Self| map.burn_reserved_slot(index));
        let value = f(&map_index)?;
        let map = DropGuard::dismiss(guard);

        if index == map.slots.len() {
            map.slots.push(Slot {
                version,
                value: None,
            });
            map.free_slots.add_slot();
        } else {
            let taken = map.free_slots.take_lowest();
            debug_assert_eq!(taken, Some(index));
            map.slots[index].version = version;
        }
        map.len += 1;

        Ok((map_index, map.slots[index].value.insert(value)))
    }

    /// Skips the next version of the free slot `index`, so the index with that version never
    /// refers to an object. The slot stays free, or is retired if it passes
    /// [`MAX_REUSABLE_RELEASED_VERSION`].
    ///
    /// `index` must be the lowest free slot, or `slots.len()` if there is none: that slot is
    /// added as a free one.
    fn burn_reserved_slot(&mut self, index: usize) {
        let Some(slot) = self.slots.get_mut(index) else {
            // the skipped version is the first one
            self.slots.push(Slot {
                version: version_after(FIRST_VERSION, 1),
                value: None,
            });
            self.free_slots.add_slot();
            self.free_slots.insert(index);
            return;
        };
        // a free slot's version is even and at most MAX_REUSABLE_RELEASED_VERSION, so adding 2
        // keeps it even (free) and cannot overflow
        slot.version = version_after(slot.version, 2);
        if slot.version.get() > MAX_REUSABLE_RELEASED_VERSION {
            let retired = self.free_slots.take_lowest();
            debug_assert_eq!(retired, Some(index));
        }
    }

    /// Removes the object `index` points to and returns it, or `None` if `index` does not
    /// point to a live object.
    pub fn remove(&mut self, index: SlotMapIndex<Tag>) -> Option<T> {
        let slot = self.slots.get(index.slot())?;
        if slot.version != index.version {
            return None;
        }

        self.take_at(index.slot())
    }

    /// Takes the object out of slot `index` and returns it, or `None` if the slot is not
    /// occupied. The slot becomes free and reusable, or is retired if its version passes
    /// [`MAX_REUSABLE_RELEASED_VERSION`].
    fn take_at(&mut self, index: usize) -> Option<T> {
        let slot = &mut self.slots[index];
        let value = slot.value.take()?;

        // an occupied slot's version is odd and at most MAX_REUSABLE_RELEASED_VERSION + 1, so
        // this cannot overflow
        slot.version = version_after(slot.version, 1);
        if slot.version.get() <= MAX_REUSABLE_RELEASED_VERSION {
            self.free_slots.insert(index);
        }
        self.len -= 1;

        Some(value)
    }

    pub fn get(&self, index: SlotMapIndex<Tag>) -> Option<&T> {
        let slot = self.slots.get(index.slot())?;
        if slot.version == index.version {
            slot.value.as_ref()
        } else {
            None
        }
    }

    pub fn get_mut(&mut self, index: SlotMapIndex<Tag>) -> Option<&mut T> {
        let slot = self.slots.get_mut(index.slot())?;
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
                maybe_occupied: self.free_slots.maybe_occupied(),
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
    pub fn iter_with_index(&self) -> impl Iterator<Item = (SlotMapIndex<Tag>, &T)> {
        self.occupied_slots()
            .map(|(index, value)| (index.cast(), value))
    }

    fn occupied_slots(&self) -> OccupiedSlots<'_, &[Slot<T>]> {
        OccupiedSlots {
            maybe_occupied: self.free_slots.maybe_occupied(),
            slots: &self.slots,
            remaining: self.len,
        }
    }

    /// Keeps only the objects for which `keep` returns `true` and removes the others, like
    /// [`Vec::retain`]. `keep` is called exactly once for each object, in iteration order, and
    /// the kept objects stay in that order.
    ///
    /// ```
    /// # use bytifex_utils::containers::sparse_slot_map::SparseSlotMap;
    /// let mut map = SparseSlotMap::<u32>::new();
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
            for index in self.free_slots.maybe_occupied_in_word(word_index) {
                // a slot without an object is a cached free slot or a retired one
                if self.slots[index].value.as_ref().is_none_or(&mut keep) {
                    continue;
                }
                self.take_at(index);
            }
        }
    }

    /// Removes all objects and returns them as an iterator, in iteration order. Indices from
    /// before the drain no longer refer to an object, as after [`remove`](Self::remove).
    ///
    /// Each object is removed when the iterator yields it, and dropping the iterator removes
    /// the rest. If the iterator is leaked instead (with [`std::mem::forget`]), the objects it
    /// has not yielded stay in the map.
    pub fn drain(&mut self) -> SparseSlotMapDrain<'_, T, Tag, FREE_CACHE_SIZE> {
        SparseSlotMapDrain {
            word_indices: 0..self.free_slots.word_count(),
            current_word: SetBits::default(),
            map: self,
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

#[cfg(feature = "serde")]
impl<T, Tag, const FREE_CACHE_SIZE: usize> serde::Serialize
    for SparseSlotMap<T, Tag, FREE_CACHE_SIZE>
where
    T: serde::Serialize,
    Tag: ?Sized,
{
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        slot_map_serde::serialize(
            serializer,
            || self.slots.iter().map(|slot| slot.version),
            || {
                self.occupied_slots()
                    .map(|(index, value)| (index.slot(), value))
            },
        )
    }
}

#[cfg(feature = "serde")]
impl<'de, T, Tag, const FREE_CACHE_SIZE: usize> serde::Deserialize<'de>
    for SparseSlotMap<T, Tag, FREE_CACHE_SIZE>
where
    T: serde::Deserialize<'de>,
    Tag: ?Sized,
{
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let data = <SlotMapData<T> as serde::Deserialize>::deserialize(deserializer)?;
        let free_slots = data.free_slots();
        let (versions, objects) = data.into_parts();

        let mut slots: Vec<Slot<T>> = versions
            .into_iter()
            .map(|version| Slot {
                version,
                value: None,
            })
            .collect();
        let len = objects.len();
        for (index, value) in objects {
            slots[index].value = Some(value);
        }

        Ok(SparseSlotMap {
            slots,
            free_slots,
            len,
            _marker: Default::default(),
        })
    }
}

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

    fn fold<Accumulator, F>(self, init: Accumulator, mut f: F) -> Accumulator
    where
        F: FnMut(Accumulator, Self::Item) -> Accumulator,
    {
        self.occupied_slots
            .fold(init, |accumulator, (_, value)| f(accumulator, value))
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

    fn fold<Accumulator, F>(self, init: Accumulator, mut f: F) -> Accumulator
    where
        F: FnMut(Accumulator, Self::Item) -> Accumulator,
    {
        self.occupied_slots
            .fold(init, |accumulator, (_, value)| f(accumulator, value))
    }
}

pub struct SparseSlotMapDrain<'a, T, Tag: ?Sized, const FREE_CACHE_SIZE: usize> {
    map: &'a mut SparseSlotMap<T, Tag, FREE_CACHE_SIZE>,
    /// The bitmap words after the current one.
    word_indices: std::ops::Range<usize>,
    /// The slots of the current word that may be occupied and have not been visited.
    current_word: SetBits,
}

impl<T, Tag: ?Sized, const FREE_CACHE_SIZE: usize> Iterator
    for SparseSlotMapDrain<'_, T, Tag, FREE_CACHE_SIZE>
{
    type Item = T;

    // Without the hint the function is not inlined, and each object is copied once more on
    // its way out, which costs more the larger the objects are.
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(index) = self.current_word.next() {
                // a slot without an object is a cached free slot or a retired one
                if let Some(value) = self.map.take_at(index) {
                    return Some(value);
                }
            } else {
                let word_index = self.word_indices.next()?;
                // the slots of the word are read before any of them is freed
                self.current_word = self.map.free_slots.maybe_occupied_in_word(word_index);
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        // the objects that were yielded have left the map
        (self.map.len, Some(self.map.len))
    }
}

impl<T, Tag: ?Sized, const FREE_CACHE_SIZE: usize> Drop
    for SparseSlotMapDrain<'_, T, Tag, FREE_CACHE_SIZE>
{
    fn drop(&mut self) {
        // removes the objects that were not yielded
        self.for_each(drop);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::infallible::UnwrapInfallible;

    use crate::containers::slot_map::AnyType;

    use super::*;

    type Map<T> = SparseSlotMap<T, AnyType>;

    fn handle(index: usize, version: u64) -> SlotMapIndex {
        SlotMapIndex::from_raw(index, version)
    }

    /// A map with the objects "item0", "item1", ... and their indices.
    fn items(count: usize) -> (Map<String>, Vec<SlotMapIndex>) {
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
        assert_eq!(reused.slot(), indices[0].slot());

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
        assert_eq!(map.get(SlotMapIndex::invalid()), None);
    }

    #[test]
    fn insert_with_index_passes_the_index_it_returns() {
        let mut map = Map::<String>::new();

        let mut seen = SlotMapIndex::invalid();
        let (index, value) = map
            .insert_with_index(|index| {
                seen = *index;
                Ok(format!("slot {}", index.slot()))
            })
            .infallible();

        assert_eq!(value, "slot 0");
        assert_eq!(index, seen);
        assert_eq!(map.get(index), Some(&"slot 0".to_string()));
        assert_eq!(map.len(), 1);
    }

    /// Calls `insert_with_index` with a callback that leaks its handle and then fails.
    fn leak_handle_and_fail(map: &mut Map<String>) -> SlotMapIndex {
        let mut leaked = SlotMapIndex::invalid();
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

        let mut leaked = SlotMapIndex::invalid();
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
        map.slots[0].version = NonZeroU64::new(MAX_REUSABLE_RELEASED_VERSION - 1).unwrap();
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
        map.slots[0].version = NonZeroU64::new(MAX_REUSABLE_RELEASED_VERSION - 1).unwrap();
        let index = handle(0, MAX_REUSABLE_RELEASED_VERSION - 1);
        assert_eq!(map.remove(index), Some("item0".to_string()));

        // burning a version pushes the slot past the limit, so it must be retired
        let leaked = leak_handle_and_fail(&mut map);
        assert_eq!(leaked.slot(), 0);

        assert_eq!(map.insert("fresh".to_string()), handle(1, 1));
        assert_eq!(map.get(leaked), None);
    }

    #[test]
    fn retired_slots_are_skipped() {
        let (mut map, indices) = items(3);

        // freeing slot 1 with this version retires it
        map.slots[1].version = NonZeroU64::new(MAX_REUSABLE_RELEASED_VERSION + 1).unwrap();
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
        assert_eq!(map.insert("a".to_string()).slot(), 0);
        assert_eq!(map.insert("b".to_string()).slot(), 2);
        assert_eq!(map.insert("c".to_string()).slot(), 3);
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
        assert_eq!(index3.slot(), 0);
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
    fn fold_continues_where_next_stopped() {
        // with a cache of 2, the other free slots are in the bitmap
        let mut map = SparseSlotMap::<usize, AnyType, 2>::new();
        let indices: Vec<_> = (0..300).map(|value| map.insert(value)).collect();
        // Word 0 gets a cached free slot and word 1 a retired slot, which leaves both without a
        // free slot in the bitmap, like word 3. Word 2 gets free slots, and so does the last
        // word, which has 44 slots.
        map.slots[70].version = NonZeroU64::new(MAX_REUSABLE_RELEASED_VERSION + 1).unwrap();
        assert_eq!(
            map.remove(handle(70, MAX_REUSABLE_RELEASED_VERSION + 1)),
            Some(70)
        );
        for removed in [10, 128, 133, 150, 191, 299] {
            assert_eq!(map.remove(indices[removed]), Some(removed));
        }

        // a `for` loop only calls `next`
        let mut expected = Vec::new();
        for (index, value) in map.iter_with_index() {
            expected.push((index, *value));
        }
        assert_eq!(expected.len(), 293);

        for yielded in 0..=expected.len() {
            let left = &expected[yielded..];

            let mut iter = map.iter();
            assert_eq!(iter.by_ref().take(yielded).count(), yielded);
            let mut folded = Vec::new();
            iter.for_each(|value| folded.push(*value));
            assert!(folded.iter().eq(left.iter().map(|(_, value)| value)));

            let mut iter = map.iter_with_index();
            assert_eq!(iter.by_ref().take(yielded).count(), yielded);
            let mut folded = Vec::new();
            iter.for_each(|(index, value)| folded.push((index, *value)));
            assert_eq!(folded, left);

            let mut iter = map.iter_mut();
            assert_eq!(iter.by_ref().take(yielded).count(), yielded);
            let folded = iter.fold(Vec::new(), |mut folded, value| {
                folded.push(*value);
                folded
            });
            assert!(folded.iter().eq(left.iter().map(|(_, value)| value)));
        }
    }

    #[test]
    fn fold_through_iter_mut_changes_the_objects() {
        let mut map = Map::<usize>::new();
        let indices: Vec<_> = (0..200).map(|value| map.insert(value)).collect();
        assert_eq!(map.remove(indices[150]), Some(150));

        map.iter_mut().for_each(|value| *value += 1000);

        let expected = (0..200)
            .filter(|&value| value != 150)
            .map(|value| value + 1000);
        assert!(map.iter().copied().eq(expected));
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
    fn dropping_a_started_drain_removes_the_remaining_objects() {
        // the objects span four bitmap words
        let (mut map, indices) = items(200);

        let mut drain = map.drain();
        assert_eq!(drain.by_ref().take(70).count(), 70);
        assert_eq!(drain.size_hint(), (130, Some(130)));
        drop(drain);

        assert!(map.is_empty());
        assert_eq!(map.iter().count(), 0);
        assert!(indices.iter().all(|&index| map.get(index).is_none()));
        assert_eq!(map.insert("new".to_string()), handle(0, 3));
    }

    #[test]
    fn leaked_drain_keeps_the_objects_it_has_not_yielded() {
        let (mut map, indices) = items(200);

        let mut drain = map.drain();
        assert_eq!(drain.next().as_deref(), Some("item0"));
        assert_eq!(drain.next().as_deref(), Some("item1"));
        std::mem::forget(drain);

        assert_eq!(map.len(), 198);
        assert_eq!(map.get(indices[1]), None);
        assert_eq!(map.get(indices[2]).map(String::as_str), Some("item2"));
        assert_eq!(values(&map).len(), 198);
        assert_eq!(map.insert("new".to_string()), handle(0, 3));
        assert_eq!(map.drain().count(), 199);
        assert!(map.is_empty());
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
        map.slots[0].version = NonZeroU64::new(MAX_REUSABLE_RELEASED_VERSION + 1).unwrap();
        drop(map.drain());

        // freeing it would come too close to overflow: the slot is retired
        assert_eq!(map.insert("fresh".to_string()), handle(1, 1));
    }

    /// Applies random operations to a map, to a second map with another object type, capacity
    /// and free slot cache size, and to a model of what the slots should hold.
    #[test]
    fn random_operations_match_a_model() {
        let mut rng = fastrand::Rng::with_seed(0x5107);
        let mut map = Map::<u32>::new();
        let mut other = SparseSlotMap::<(), AnyType, 3>::with_capacity(300);
        // the live objects by slot
        let mut model = BTreeMap::<usize, (SlotMapIndex, u32)>::new();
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
                    assert_eq!(index.slot(), lowest_free);
                    assert_eq!(model.insert(index.slot(), (index, step)), None);
                    slot_count = slot_count.max(lowest_free + 1);
                    issued.push(index);
                }
                400..500 => {
                    let (index, value) = map.insert_with_index(|_| Ok(step)).infallible();
                    assert_eq!(*value, step);
                    assert_eq!(other.insert_with_index(|_| Ok(())).infallible().0, index);
                    assert_eq!(index.slot(), lowest_free);
                    assert_eq!(model.insert(index.slot(), (index, step)), None);
                    slot_count = slot_count.max(lowest_free + 1);
                    issued.push(index);
                }
                500..550 => {
                    let mut leaked = SlotMapIndex::invalid();
                    let result = map.insert_with_index(|index| {
                        leaked = *index;
                        Err::<u32, ()>(())
                    });
                    assert!(result.is_err());
                    assert!(other.insert_with_index(|_| Err::<(), ()>(())).is_err());
                    // the slot it reserved stays, as a free one
                    assert_eq!(leaked.slot(), lowest_free);
                    slot_count = slot_count.max(lowest_free + 1);
                    issued.push(leaked);
                }
                550..900 if !issued.is_empty() => {
                    // may be live, stale or never have referred to an object
                    let index = issued[rng.usize(..issued.len())];
                    let expected = match model.get(&index.slot()) {
                        Some(&(live, value)) if live == index => {
                            model.remove(&index.slot());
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
            let mut folded = Vec::with_capacity(model.len());
            map.iter().for_each(|value| folded.push(*value));
            assert!(folded.iter().eq(model.values().map(|(_, value)| value)));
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

        // the run used several 64-bit words of the free-slot bitmap
        assert_eq!(map.slots.len(), slot_count);
        assert!(slot_count > 128);
    }

    #[cfg(feature = "serde")]
    mod serialization {
        use super::*;

        /// Saves the map and loads it with the free slot cache size `CACHE_SIZE`.
        fn reloaded<T, const CACHE_SIZE: usize>(
            map: &Map<T>,
        ) -> SparseSlotMap<T, AnyType, CACHE_SIZE>
        where
            T: serde::Serialize + serde::de::DeserializeOwned,
        {
            serde_json::from_str(&serde_json::to_string(map).unwrap()).unwrap()
        }

        /// Applies the random insertions, failed insertions and removals chosen by `seed`.
        /// `issued` are the indices the map has handed out, to which the new ones are added.
        fn apply_random_operations<const CACHE_SIZE: usize>(
            map: &mut SparseSlotMap<u32, AnyType, CACHE_SIZE>,
            issued: &mut Vec<SlotMapIndex>,
            seed: u64,
        ) {
            let mut rng = fastrand::Rng::with_seed(seed);
            for step in 0..3_000 {
                match rng.u16(0..100) {
                    0..45 => issued.push(map.insert(step)),
                    45..50 => {
                        let mut leaked = SlotMapIndex::invalid();
                        let result = map.insert_with_index(|index| {
                            leaked = *index;
                            Err::<u32, ()>(())
                        });
                        assert!(result.is_err());
                        issued.push(leaked);
                    }
                    _ if !issued.is_empty() => {
                        // may be live, stale or never have referred to an object
                        map.remove(issued[rng.usize(..issued.len())]);
                    }
                    _ => {}
                }
            }
        }

        #[test]
        fn map_is_saved_as_its_versions_and_its_objects_by_slot() {
            let (mut map, indices) = items(3);
            map.remove(indices[1]);

            assert_eq!(
                serde_json::to_string(&map).unwrap(),
                r#"{"versions":[1,2,1],"objects":[[0,"item0"],[2,"item2"]]}"#
            );
            assert_eq!(
                serde_json::to_string(&Map::<String>::new()).unwrap(),
                r#"{"versions":[],"objects":[]}"#
            );
        }

        #[test]
        fn loaded_map_has_the_same_objects_under_the_same_indices() {
            let (mut map, indices) = items(4);
            map.remove(indices[1]);
            map.remove(indices[3]);

            let loaded: Map<String> = reloaded(&map);

            assert_eq!(loaded.len(), 2);
            assert!(loaded.iter_with_index().eq(map.iter_with_index()));
            assert_eq!(loaded.get(indices[0]).map(String::as_str), Some("item0"));
            assert_eq!(loaded.get(indices[1]), None);
            assert_eq!(loaded.get(indices[2]).map(String::as_str), Some("item2"));
            assert_eq!(loaded.get(indices[3]), None);
        }

        #[test]
        fn loaded_empty_map_is_empty() {
            let mut loaded: Map<String> = reloaded(&Map::new());

            assert!(loaded.is_empty());
            assert_eq!(loaded.iter().next(), None);
            assert_eq!(loaded.insert("first".to_string()), handle(0, 1));
        }

        #[test]
        fn loaded_map_reuses_the_lowest_free_slot_with_its_next_version() {
            let (mut map, indices) = items(4);
            map.remove(indices[2]);
            map.remove(indices[0]);

            let mut loaded: Map<String> = reloaded(&map);

            assert_eq!(loaded.insert("a".to_string()), handle(0, 3));
            assert_eq!(loaded.insert("b".to_string()), handle(2, 3));
            assert_eq!(loaded.insert("c".to_string()), handle(4, 1));
            // the indices of the removed objects stay stale
            assert_eq!(loaded.get(indices[0]), None);
            assert_eq!(loaded.get(indices[2]), None);
        }

        #[test]
        fn loaded_map_keeps_retired_slots_retired() {
            let (mut map, indices) = items(2);

            // freeing slot 0 with this version retires it
            map.slots[0].version = NonZeroU64::new(MAX_REUSABLE_RELEASED_VERSION + 1).unwrap();
            let retired = handle(0, MAX_REUSABLE_RELEASED_VERSION + 1);
            assert_eq!(map.remove(retired), Some("item0".to_string()));

            let mut loaded: Map<String> = reloaded(&map);

            assert_eq!(loaded.get(retired), None);
            assert_eq!(values(&loaded), vec!["item1"]);
            assert_eq!(loaded.get(indices[1]).map(String::as_str), Some("item1"));
            assert_eq!(loaded.insert("fresh".to_string()), handle(2, 1));
        }

        #[test]
        fn objects_are_loaded_in_any_order() {
            let json = r#"{"versions":[1,2,5],"objects":[[2,"c"],[0,"a"]]}"#;
            let loaded: Map<String> = serde_json::from_str(json).unwrap();

            assert_eq!(values(&loaded), vec!["a", "c"]);
            assert_eq!(loaded.get(handle(2, 5)).map(String::as_str), Some("c"));
        }

        #[test]
        fn inconsistent_data_is_rejected() {
            let json = r#"{"versions":[1],"objects":[[0,"a"],[0,"b"]]}"#;
            let error = serde_json::from_str::<Map<String>>(json).err().unwrap();

            assert!(
                error
                    .to_string()
                    .contains("slot 0 has more than one object")
            );
        }

        /// The loaded map has another free slot cache size, which does not change what it does.
        #[test]
        fn loaded_map_continues_like_the_saved_one() {
            let mut map = Map::<u32>::new();
            let mut issued = Vec::new();
            apply_random_operations(&mut map, &mut issued, 0x5a7e);
            // frees slots in several 64-bit words of the bitmap
            map.retain(|value| !value.is_multiple_of(3));
            assert!(map.slots.len() - map.len() > 128);

            let mut loaded: SparseSlotMap<u32, AnyType, 3> = reloaded(&map);
            let mut issued_by_loaded = issued.clone();

            assert_eq!(loaded.len(), map.len());
            assert!(loaded.iter_with_index().eq(map.iter_with_index()));
            for &index in &issued {
                assert_eq!(loaded.get(index), map.get(index));
            }
            apply_random_operations(&mut map, &mut issued, 0x10ad);
            apply_random_operations(&mut loaded, &mut issued_by_loaded, 0x10ad);

            assert_eq!(issued_by_loaded, issued);
            assert!(loaded.iter_with_index().eq(map.iter_with_index()));
        }
    }
}
