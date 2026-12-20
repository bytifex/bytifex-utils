use std::mem::DropGuard;

use crate::containers::{
    free_slots::FreeSlots,
    slot_map::{DefaultSlotMapIndex, MAX_REUSABLE_RELEASED_VERSION, SlotMapIndex},
};

// The old name of `SlotMapIndex`. It has no `#[deprecated]` because rustc does not report uses
// of a deprecated re-export, and a trait has no other kind of alias.
pub use crate::containers::slot_map::SlotMapIndex as DenseSlotMapIndex;

#[deprecated(note = "renamed to `containers::slot_map::DefaultSlotMapIndex`")]
pub type DefaultDenseSlotMapIndex = DefaultSlotMapIndex;

#[deprecated(note = "renamed to `slot_map_index!`")]
#[macro_export]
macro_rules! dense_slot_map_index {
    ($($declaration:tt)*) => {
        $crate::slot_map_index!($($declaration)*);
    };
}

struct Slot {
    version: isize,
    /// Position of the object in `values`; meaningful only while the slot is live (odd version).
    dense_index: usize,
}

/// Stores its objects densely in one `Vec`, so iteration never skips gaps.
///
/// Handles point to slots, and a live slot points to its object's position in `values`.
/// Removing an object moves the last object into the freed position (`swap_remove`), so
/// iteration order is not creation order once objects have been removed.
///
/// # Deterministic indices
///
/// Indices and iteration order depend only on the sequence of operations, never on the objects,
/// their type, the initial capacity or the size of the free slot cache. If the same operations
/// are applied to two maps, even ones with different object types, they return the same indices
/// and iterate in the same order. An index from one map can then be used with the other, e.g.
/// to keep the columns of a struct-of-arrays in separate maps.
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
pub struct DenseSlotMap<T, IndexType: SlotMapIndex, const FREE_CACHE_SIZE: usize = 16> {
    values: Vec<T>,
    /// `dense_to_slot[i]` is the slot of `values[i]`.
    dense_to_slot: Vec<usize>,
    slots: Vec<Slot>,
    free_slots: FreeSlots<FREE_CACHE_SIZE>,
    _marker: std::marker::PhantomData<IndexType>,
}

impl<T, IndexType: SlotMapIndex, const FREE_CACHE_SIZE: usize> Default
    for DenseSlotMap<T, IndexType, FREE_CACHE_SIZE>
{
    fn default() -> Self {
        Self::new()
    }
}

impl<T, IndexType: SlotMapIndex, const FREE_CACHE_SIZE: usize>
    DenseSlotMap<T, IndexType, FREE_CACHE_SIZE>
{
    pub fn new() -> Self {
        DenseSlotMap {
            values: Vec::new(),
            dense_to_slot: Vec::new(),
            slots: Vec::new(),
            free_slots: FreeSlots::with_capacity(0),
            _marker: Default::default(),
        }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        DenseSlotMap {
            values: Vec::with_capacity(capacity),
            dense_to_slot: Vec::with_capacity(capacity),
            slots: Vec::with_capacity(capacity),
            free_slots: FreeSlots::with_capacity(capacity),
            _marker: Default::default(),
        }
    }

    pub fn insert(&mut self, value: T) -> IndexType {
        let dense_index = self.values.len();

        let (index, version) = match self.free_slots.take_lowest() {
            Some(index) => {
                let slot = &mut self.slots[index];
                slot.version += 1;
                slot.dense_index = dense_index;

                (index, slot.version)
            }
            None => {
                let index = self.slots.len();
                let version = 1;
                self.slots.push(Slot {
                    version,
                    dense_index,
                });
                self.free_slots.add_slot();

                (index, version)
            }
        };

        self.values.push(value);
        self.dense_to_slot.push(index);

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
        // The lowest free slot, or else a fresh one, which is `slots.len()` and is not added
        // before `f` has returned.
        let (index, version) = match self.free_slots.lowest() {
            Some(index) => (index, self.slots[index].version + 1),
            None => (self.slots.len(), 1),
        };
        let map_index: IndexType = DefaultSlotMapIndex { index, version }.into();

        // `f` sees the handle before the slot is committed and may keep a copy of it. If `f`
        // fails or panics, the guard burns that version so it is never issued again.
        let guard = DropGuard::new(&mut *self, |map: &mut Self| map.burn_reserved_slot(index));
        let value = f(&map_index)?;
        let map = DropGuard::dismiss(guard);

        let dense_index = map.values.len();
        if index == map.slots.len() {
            map.slots.push(Slot {
                version,
                dense_index,
            });
            map.free_slots.add_slot();
        } else {
            let taken = map.free_slots.take_lowest();
            debug_assert_eq!(taken, Some(index));
            let slot = &mut map.slots[index];
            slot.version = version;
            slot.dense_index = dense_index;
        }

        map.values.push(value);
        map.dense_to_slot.push(index);

        Ok((map_index, &map.values[dense_index]))
    }

    /// Skips the next version of the free slot `index`, so the index with that version never
    /// refers to an object. The slot stays free, or is retired if it passes
    /// [`MAX_REUSABLE_RELEASED_VERSION`].
    ///
    /// `index` must be the lowest free slot, or `slots.len()` if there is none: that slot is
    /// added as a free one.
    fn burn_reserved_slot(&mut self, index: usize) {
        let Some(slot) = self.slots.get_mut(index) else {
            // the skipped version is 1
            self.slots.push(Slot {
                version: 2,
                dense_index: 0,
            });
            self.free_slots.add_slot();
            self.free_slots.insert(index);
            return;
        };
        // a free slot's version is even and at most MAX_REUSABLE_RELEASED_VERSION, so adding 2
        // keeps it even (free) and cannot overflow
        slot.version += 2;
        if slot.version > MAX_REUSABLE_RELEASED_VERSION {
            let retired = self.free_slots.take_lowest();
            debug_assert_eq!(retired, Some(index));
        }
    }

    /// Removes the object `index` points to and returns it, or `None` if `index` does not
    /// point to a live object. The last object is moved into the freed position.
    pub fn remove(&mut self, index: IndexType) -> Option<T> {
        self.remove_with_position(index).map(|(_, value)| value)
    }

    /// Like [`remove`](Self::remove), but also returns the position the object had in
    /// iteration order, which the last object now occupies (unless the removed one was last).
    pub fn remove_with_position(&mut self, index: IndexType) -> Option<(usize, T)> {
        let index: DefaultSlotMapIndex = index.into();
        let slot = self.slots.get(index.index)?;
        if slot.version != index.version {
            return None;
        }

        let position = slot.dense_index;
        Some((position, self.remove_at(index.index, position)))
    }

    /// Returns the position of the object `index` points to in iteration order, or `None` if
    /// `index` does not point to a live object. Positions change when objects are removed.
    pub fn position_of(&self, index: IndexType) -> Option<usize> {
        let index: DefaultSlotMapIndex = index.into();
        let slot = self.slots.get(index.index)?;
        (slot.version == index.version).then_some(slot.dense_index)
    }

    /// Returns the index of the object at `position` in iteration order, or `None` if
    /// `position` is not less than [`len`](Self::len).
    pub fn index_at(&self, position: usize) -> Option<IndexType> {
        let &index = self.dense_to_slot.get(position)?;
        let handle = DefaultSlotMapIndex {
            index,
            version: self.slots[index].version,
        };
        Some(handle.into())
    }

    /// Removes the live object in slot `index`, stored at `dense_index` in `values`, and
    /// returns it. The last object is moved into the freed position.
    fn remove_at(&mut self, index: usize, dense_index: usize) -> T {
        self.free_slot(index);

        // the last object moves into the freed position: point its slot there
        let value = self.values.swap_remove(dense_index);
        self.dense_to_slot.swap_remove(dense_index);
        if let Some(&moved_slot) = self.dense_to_slot.get(dense_index) {
            self.slots[moved_slot].dense_index = dense_index;
        }

        value
    }

    /// Marks the live slot `index` as free and makes it reusable, or retires it if its version
    /// passes [`MAX_REUSABLE_RELEASED_VERSION`]. Does not touch its object.
    fn free_slot(&mut self, index: usize) {
        let slot = &mut self.slots[index];
        // a live slot's version is odd and at most MAX_REUSABLE_RELEASED_VERSION + 1, so this
        // cannot overflow
        slot.version += 1;
        if slot.version <= MAX_REUSABLE_RELEASED_VERSION {
            self.free_slots.insert(index);
        }
    }

    pub fn get(&self, index: IndexType) -> Option<&T> {
        let index: DefaultSlotMapIndex = index.into();
        let slot = self.slots.get(index.index)?;
        if slot.version == index.version {
            Some(&self.values[slot.dense_index])
        } else {
            None
        }
    }

    pub fn get_mut(&mut self, index: IndexType) -> Option<&mut T> {
        let index: DefaultSlotMapIndex = index.into();
        let slot = self.slots.get(index.index)?;
        if slot.version == index.version {
            Some(&mut self.values[slot.dense_index])
        } else {
            None
        }
    }

    pub fn iter(&self) -> DenseSlotMapIter<'_, T> {
        DenseSlotMapIter {
            inner_iterator: self.values.iter(),
        }
    }

    pub fn iter_mut(&mut self) -> DenseSlotMapIterMut<'_, T> {
        DenseSlotMapIterMut {
            inner_iterator: self.values.iter_mut(),
        }
    }

    /// Iterates over the objects together with their handles, in the same order as
    /// [`iter`](Self::iter).
    pub fn iter_with_index(&self) -> impl Iterator<Item = (IndexType, &T)> {
        self.dense_to_slot
            .iter()
            .zip(&self.values)
            .map(|(&index, value)| {
                let handle = DefaultSlotMapIndex {
                    index,
                    version: self.slots[index].version,
                };
                (handle.into(), value)
            })
    }

    /// Keeps only the objects for which `keep` returns `true` and removes the others, like
    /// [`Vec::retain`]. `keep` is called exactly once for each object.
    ///
    /// Unlike `Vec::retain`, the order of the kept objects is not preserved: every removal
    /// moves the last object into the freed position.
    ///
    /// ```
    /// # use bytifex_utils::containers::{dense_slot_map::DenseSlotMap, slot_map::DefaultSlotMapIndex};
    /// let mut map = DenseSlotMap::<u32, DefaultSlotMapIndex>::new();
    /// for value in 0..10 {
    ///     map.insert(value);
    /// }
    ///
    /// map.retain(|value| value % 2 == 1);
    ///
    /// assert!(map.iter().all(|value| value % 2 == 1));
    /// assert_eq!(map.len(), 5);
    /// ```
    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        let mut dense_index = 0;
        while dense_index < self.values.len() {
            if keep(&self.values[dense_index]) {
                dense_index += 1;
            } else {
                // the last, not yet visited object moves into `dense_index`: visit it next
                self.remove_at(self.dense_to_slot[dense_index], dense_index);
            }
        }
    }

    /// Removes all objects and returns them as an iterator. Indices from before the drain no
    /// longer refer to an object, as after [`remove`](Self::remove).
    pub fn drain(&mut self) -> DenseSlotMapDrain<T> {
        let mut dense_to_slot = std::mem::take(&mut self.dense_to_slot);
        for index in dense_to_slot.drain(..) {
            self.free_slot(index);
        }
        // keeps its allocation
        self.dense_to_slot = dense_to_slot;

        DenseSlotMapDrain {
            inner_iterator: std::mem::take(&mut self.values).into_iter(),
        }
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

crate::containers::slot_map::impl_slot_map!(DenseSlotMap);

pub struct DenseSlotMapIter<'a, T> {
    inner_iterator: std::slice::Iter<'a, T>,
}

impl<'a, T> Iterator for DenseSlotMapIter<'a, T> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner_iterator.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner_iterator.size_hint()
    }
}

pub struct DenseSlotMapIterMut<'a, T> {
    inner_iterator: std::slice::IterMut<'a, T>,
}

impl<'a, T> Iterator for DenseSlotMapIterMut<'a, T> {
    type Item = &'a mut T;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner_iterator.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner_iterator.size_hint()
    }
}

pub struct DenseSlotMapDrain<T> {
    inner_iterator: std::vec::IntoIter<T>,
}

impl<T> Iterator for DenseSlotMapDrain<T> {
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
    use crate::infallible::UnwrapInfallible;

    use super::*;

    #[test]
    fn insert_remove_insert() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        let index0 = map.insert("item0".to_string());
        let index1 = map.insert("item1".to_string());
        let index2 = map.insert("item2".to_string());
        let index3 = map
            .insert_with_index(|_index| Ok("item3".to_string()))
            .infallible()
            .0;
        let index4 = map
            .insert_with_index(|_index| Ok("item4".to_string()))
            .infallible()
            .0;

        assert_eq!(
            index0,
            DefaultSlotMapIndex {
                index: 0,
                version: 1
            }
        );
        assert_eq!(
            index1,
            DefaultSlotMapIndex {
                index: 1,
                version: 1
            }
        );
        assert_eq!(
            index2,
            DefaultSlotMapIndex {
                index: 2,
                version: 1
            }
        );
        assert_eq!(
            index3,
            DefaultSlotMapIndex {
                index: 3,
                version: 1
            }
        );
        assert_eq!(
            index4,
            DefaultSlotMapIndex {
                index: 4,
                version: 1
            }
        );

        assert_eq!(map.get(index0).cloned(), Some("item0".to_string()));
        assert_eq!(map.get(index1).cloned(), Some("item1".to_string()));
        assert_eq!(map.get(index2).cloned(), Some("item2".to_string()));
        assert_eq!(map.get(index3).cloned(), Some("item3".to_string()));
        assert_eq!(map.get(index4).cloned(), Some("item4".to_string()));

        assert_eq!(map.remove(index2), Some("item2".to_string()));
        assert_eq!(map.remove(index1), Some("item1".to_string()));
        assert_eq!(map.remove(index4), Some("item4".to_string()));

        let index5 = map.insert("item5".to_string());
        assert_eq!(
            index5,
            DefaultSlotMapIndex {
                index: 1,
                version: 3
            }
        );
        assert_eq!(map.get(index5).cloned(), Some("item5".to_string()));
    }

    #[test]
    fn accessing_removed_object() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        let _index0 = map.insert("item0".to_string());
        let index1 = map.insert("item1".to_string());
        let index2 = map.insert("item2".to_string());
        let _index3 = map
            .insert_with_index(|_index| Ok("item3".to_string()))
            .infallible()
            .0;
        let index4 = map
            .insert_with_index(|_index| Ok("item4".to_string()))
            .infallible()
            .0;

        assert_eq!(map.len(), 5);

        assert_eq!(map.remove(index2), Some("item2".to_string()));
        assert_eq!(map.remove(index1), Some("item1".to_string()));
        assert_eq!(map.remove(index4), Some("item4".to_string()));

        assert_eq!(map.len(), 2);

        assert_eq!(map.get(index1), None);
        assert_eq!(map.get(index2), None);
        assert_eq!(map.get(index4), None);

        assert_eq!(map.get_mut(index1), None);
        assert_eq!(map.get_mut(index2), None);
        assert_eq!(map.get_mut(index4), None);
    }

    #[test]
    fn removing_invalid_index() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        let _index0 = map.insert("item0".to_string());
        let _index1 = map.insert("item1".to_string());
        let index2 = map.insert("item2".to_string());
        let _index3 = map
            .insert_with_index(|_index| Ok("item3".to_string()))
            .infallible()
            .0;
        let _index4 = map
            .insert_with_index(|_index| Ok("item4".to_string()))
            .infallible()
            .0;

        assert_eq!(map.remove(index2), Some("item2".to_string()));
        assert!(map.remove(index2).is_none());
    }

    /// Calls `insert_with_index` with a callback that leaks its handle and then fails.
    fn leak_handle_and_fail(
        map: &mut DenseSlotMap<String, DefaultSlotMapIndex>,
    ) -> DefaultSlotMapIndex {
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
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        let leaked = leak_handle_and_fail(&mut map);
        assert_eq!(map.len(), 0);
        assert_eq!(map.iter().count(), 0);

        let index = map.insert("item0".to_string());
        assert_ne!(index, leaked);
        assert_eq!(map.get(leaked), None);
        assert_eq!(map.remove(leaked), None);
        assert_eq!(map.get(index).cloned(), Some("item0".to_string()));
    }

    #[test]
    fn failed_insert_with_index_on_free_slot_burns_handle() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        let index0 = map.insert("item0".to_string());
        assert_eq!(map.remove(index0), Some("item0".to_string()));

        let leaked = leak_handle_and_fail(&mut map);
        assert_eq!(map.len(), 0);

        let index = map
            .insert_with_index(|_index| Ok("item1".to_string()))
            .infallible()
            .0;
        // the free slot is still reused, but with a version the callback never saw
        assert_eq!(
            index,
            DefaultSlotMapIndex {
                index: 0,
                version: 5
            }
        );
        assert_eq!(map.get(leaked), None);
        assert_eq!(map.remove(leaked), None);
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn panicking_insert_with_index_burns_handle() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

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
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();
        let _index0 = map.insert("item0".to_string());

        // fast-forward slot 0 to the last version that may still be reused
        map.slots[0].version = MAX_REUSABLE_RELEASED_VERSION - 1;
        let index = DefaultSlotMapIndex {
            index: 0,
            version: MAX_REUSABLE_RELEASED_VERSION - 1,
        };
        assert_eq!(map.remove(index), Some("item0".to_string()));

        let index = map.insert("reused".to_string());
        assert_eq!(
            index,
            DefaultSlotMapIndex {
                index: 0,
                version: MAX_REUSABLE_RELEASED_VERSION + 1
            }
        );

        // the next reuse would come too close to overflow: the slot is retired
        assert_eq!(map.remove(index), Some("reused".to_string()));
        let index = map.insert("fresh".to_string());
        assert_eq!(
            index,
            DefaultSlotMapIndex {
                index: 1,
                version: 1
            }
        );
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn failed_insert_with_index_retires_slot_near_overflow() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();
        let _index0 = map.insert("item0".to_string());

        // slot 0 is free with the highest reusable version
        map.slots[0].version = MAX_REUSABLE_RELEASED_VERSION - 1;
        let index = DefaultSlotMapIndex {
            index: 0,
            version: MAX_REUSABLE_RELEASED_VERSION - 1,
        };
        assert_eq!(map.remove(index), Some("item0".to_string()));

        // burning a version pushes the slot past the limit, so it must be retired
        let leaked = leak_handle_and_fail(&mut map);
        assert_eq!(leaked.index, 0);

        let index = map.insert("fresh".to_string());
        assert_eq!(
            index,
            DefaultSlotMapIndex {
                index: 1,
                version: 1
            }
        );
        assert_eq!(map.get(leaked), None);
    }

    #[test]
    fn iterate_ref_on_empty() {
        let map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();
        let mut counter = 0;
        for _ in map.iter() {
            counter += 1;
        }
        assert_eq!(counter, 0);
    }

    #[test]
    fn iterate_mut_on_empty() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();
        let mut counter = 0;
        for _ in map.iter_mut() {
            counter += 1;
        }
        assert_eq!(counter, 0);
    }

    #[test]
    fn iterate_ref() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        let _index0 = map.insert("item0".to_string());
        let index1 = map.insert("item1".to_string());
        let _index2 = map.insert("item2".to_string());
        let index3 = map
            .insert_with_index(|_index| Ok("item3".to_string()))
            .infallible()
            .0;
        let index4 = map
            .insert_with_index(|_index| Ok("item4".to_string()))
            .infallible()
            .0;

        {
            let mut counter = 0;
            for item in map.iter() {
                match counter {
                    0 => assert_eq!(item, "item0"),
                    1 => assert_eq!(item, "item1"),
                    2 => assert_eq!(item, "item2"),
                    3 => assert_eq!(item, "item3"),
                    4 => assert_eq!(item, "item4"),
                    _ => (),
                };

                counter += 1;
            }
            assert_eq!(counter, 5);
        }

        assert_eq!(map.remove(index1), Some("item1".to_string()));
        assert_eq!(map.remove(index3), Some("item3".to_string()));
        assert_eq!(map.remove(index4), Some("item4".to_string()));

        {
            let mut counter = 0;
            for item in map.iter() {
                match counter {
                    0 => assert_eq!(item, "item0"),
                    1 => assert_eq!(item, "item2"),
                    _ => (),
                };

                counter += 1;
            }
            assert_eq!(counter, 2);
        }
    }

    #[test]
    fn iterate_mut() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        let index0 = map.insert("item0".to_string());
        let index1 = map.insert("item1".to_string());
        let index2 = map.insert("item2".to_string());
        let index3 = map
            .insert_with_index(|_index| Ok("item3".to_string()))
            .infallible()
            .0;
        let index4 = map
            .insert_with_index(|_index| Ok("item4".to_string()))
            .infallible()
            .0;

        {
            let mut counter = 0;
            for item in map.iter_mut() {
                match counter {
                    0 => assert_eq!(item, "item0"),
                    1 => assert_eq!(item, "item1"),
                    2 => assert_eq!(item, "item2"),
                    3 => assert_eq!(item, "item3"),
                    4 => assert_eq!(item, "item4"),
                    _ => (),
                };

                counter += 1;
            }
            assert_eq!(counter, 5);
        }

        assert_eq!(map.remove(index1), Some("item1".to_string()));
        assert_eq!(map.remove(index3), Some("item3".to_string()));
        assert_eq!(map.remove(index4), Some("item4".to_string()));

        {
            let mut counter = 0;
            for item in map.iter_mut() {
                match counter {
                    0 => assert_eq!(item, "item0"),
                    1 => assert_eq!(item, "item2"),
                    _ => (),
                };

                *item = "new value".to_string();

                counter += 1;
            }
            assert_eq!(counter, 2);
        }

        assert_eq!(map.get(index0).cloned(), Some("new value".to_string()));
        assert_eq!(map.get(index2).cloned(), Some("new value".to_string()));
    }

    #[test]
    fn remove_moves_last_object_into_the_gap() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        let index0 = map.insert("item0".to_string());
        let index1 = map.insert("item1".to_string());
        let index2 = map.insert("item2".to_string());
        let index3 = map.insert("item3".to_string());

        assert_eq!(map.remove(index1), Some("item1".to_string()));
        assert_eq!(
            map.iter().collect::<Vec<_>>(),
            vec!["item0", "item3", "item2"]
        );

        // the moved object is still reachable, changeable and removable through its handle
        assert_eq!(map.get(index3).cloned(), Some("item3".to_string()));
        *map.get_mut(index3).unwrap() = "item3 changed".to_string();
        assert_eq!(map.remove(index3), Some("item3 changed".to_string()));
        assert_eq!(map.iter().collect::<Vec<_>>(), vec!["item0", "item2"]);

        // removing the last object moves nothing
        assert_eq!(map.remove(index2), Some("item2".to_string()));
        assert_eq!(map.iter().collect::<Vec<_>>(), vec!["item0"]);
        assert_eq!(map.get(index0).cloned(), Some("item0".to_string()));
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn remove_with_position_returns_the_freed_position() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        let index0 = map.insert("item0".to_string());
        let index1 = map.insert("item1".to_string());
        let index2 = map.insert("item2".to_string());

        assert_eq!(
            map.remove_with_position(index0),
            Some((0, "item0".to_string()))
        );
        // the last object moved into position 0
        assert_eq!(map.index_at(0), Some(index2));
        assert_eq!(map.remove_with_position(index0), None);

        assert_eq!(
            map.remove_with_position(index1),
            Some((1, "item1".to_string()))
        );
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn position_of_and_index_at_follow_iteration_order() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();
        assert_eq!(map.index_at(0), None);

        let index0 = map.insert("item0".to_string());
        let index1 = map.insert("item1".to_string());
        let index2 = map.insert("item2".to_string());
        assert_eq!(map.remove(index0), Some("item0".to_string()));

        assert_eq!(map.position_of(index0), None);
        assert_eq!(map.position_of(index2), Some(0));
        assert_eq!(map.position_of(index1), Some(1));
        assert_eq!(map.index_at(0), Some(index2));
        assert_eq!(map.index_at(1), Some(index1));
        assert_eq!(map.index_at(2), None);

        for (position, (index, value)) in map.iter_with_index().enumerate() {
            assert_eq!(map.position_of(index), Some(position));
            assert_eq!(map.index_at(position), Some(index));
            assert_eq!(map.iter().nth(position), Some(value));
        }
    }

    #[test]
    fn iterators_report_the_number_of_objects_left() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();
        let indices: Vec<_> = (0..5)
            .map(|item| map.insert(format!("item{item}")))
            .collect();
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
    fn iter_with_index_on_empty() {
        let map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        assert_eq!(map.iter_with_index().count(), 0);
    }

    #[test]
    fn iter_with_index_returns_current_handles_in_iter_order() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        let index0 = map.insert("item0".to_string());
        let index1 = map.insert("item1".to_string());
        let index2 = map.insert("item2".to_string());
        assert_eq!(map.remove(index0), Some("item0".to_string()));

        // reuses slot 0 with a new version
        let index3 = map.insert("item3".to_string());
        assert_eq!(index3.index, index0.index);
        assert_ne!(index3, index0);

        let pairs: Vec<_> = map.iter_with_index().collect();
        assert_eq!(
            pairs,
            vec![
                (index2, &"item2".to_string()),
                (index1, &"item1".to_string()),
                (index3, &"item3".to_string()),
            ]
        );
        assert!(map.iter().eq(pairs.iter().map(|(_, value)| *value)));
        for (index, value) in pairs {
            assert_eq!(map.get(index), Some(value));
        }
    }

    #[test]
    fn retain_on_empty() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        map.retain(|_| panic!("called on an empty map"));
        assert!(map.is_empty());
    }

    #[test]
    fn retain_calls_keep_once_per_object() {
        let mut map = DenseSlotMap::<u32, DefaultSlotMapIndex>::new();
        let indices: Vec<_> = (0..100).map(|value| map.insert(value)).collect();

        // removes runs of consecutive objects, including the last one
        let mut visited = Vec::new();
        map.retain(|&value| {
            visited.push(value);
            value.is_multiple_of(3) && value != 99
        });

        visited.sort_unstable();
        assert_eq!(visited, (0..100).collect::<Vec<_>>());

        let mut remaining: Vec<_> = map.iter().copied().collect();
        remaining.sort_unstable();
        assert_eq!(remaining, (0..99).step_by(3).collect::<Vec<_>>());
        assert_eq!(map.len(), 33);

        // kept handles still work, removed ones are stale
        for (value, index) in (0..).zip(indices) {
            if value % 3 == 0 && value != 99 {
                assert_eq!(map.get(index), Some(&value));
            } else {
                assert_eq!(map.get(index), None);
            }
        }
    }

    #[test]
    fn retain_frees_slots_for_reuse() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        let index0 = map.insert("item0".to_string());
        let _index1 = map.insert("item1".to_string());

        map.retain(|item| item != "item0");
        assert_eq!(map.len(), 1);

        let index2 = map.insert("item2".to_string());
        assert_eq!(index2.index, index0.index);
        assert_eq!(map.get(index0), None);
        assert_eq!(map.get(index2).cloned(), Some("item2".to_string()));
    }

    #[test]
    fn drain_on_empty() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        let items: Vec<_> = map.drain().collect();

        assert!(items.is_empty());
        assert!(map.is_empty());
    }

    #[test]
    fn drain_returns_all_items_and_empties_map() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        let _index0 = map.insert("item0".to_string());
        let index1 = map.insert("item1".to_string());
        let _index2 = map.insert("item2".to_string());

        assert_eq!(map.remove(index1), Some("item1".to_string()));

        let _index3 = map.insert("item3".to_string());

        let items: Vec<_> = map.drain().collect();

        assert_eq!(
            items,
            vec![
                "item0".to_string(),
                "item2".to_string(),
                "item3".to_string()
            ]
        );

        assert!(map.is_empty());
        assert_eq!(map.len(), 0);
        assert_eq!(map.iter().count(), 0);
    }

    #[test]
    fn map_is_reusable_after_drain() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        let _index0 = map.insert("item0".to_string());
        let _index1 = map.insert("item1".to_string());

        let drained: Vec<_> = map.drain().collect();
        assert_eq!(drained.len(), 2);

        let index = map.insert("new item".to_string());

        assert_eq!(map.len(), 1);
        assert_eq!(map.get(index).cloned(), Some("new item".to_string()));
        // the slot is reused with a new version
        assert_eq!(
            index,
            DefaultSlotMapIndex {
                index: 0,
                version: 3
            }
        );
    }

    #[test]
    fn indices_from_before_drain_stay_stale() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();

        let index0 = map.insert("item0".to_string());
        let index1 = map.insert("item1".to_string());
        drop(map.drain());

        let new0 = map.insert("new0".to_string());
        let new1 = map.insert("new1".to_string());
        assert_eq!((new0.index, new1.index), (index0.index, index1.index));

        assert_eq!(map.get(index0), None);
        assert_eq!(map.get(index1), None);
        assert_eq!(map.remove(index0), None);
        assert_eq!(map.len(), 2);
    }

    fn assert_same_state<A, B, const B_FREE_CACHE_SIZE: usize>(
        a: &DenseSlotMap<A, DefaultSlotMapIndex>,
        b: &DenseSlotMap<B, DefaultSlotMapIndex, B_FREE_CACHE_SIZE>,
    ) {
        let slots = |slots: &[Slot]| {
            slots
                .iter()
                .map(|slot| (slot.version, slot.dense_index))
                .collect::<Vec<_>>()
        };
        assert_eq!(slots(&a.slots), slots(&b.slots));
        assert_eq!(a.dense_to_slot, b.dense_to_slot);
        assert_eq!(a.free_slots.lowest(), b.free_slots.lowest());
        assert!(
            a.iter_with_index()
                .map(|(index, _)| index)
                .eq(b.iter_with_index().map(|(index, _)| index))
        );
    }

    #[test]
    fn same_operations_give_same_indices_for_different_object_types() {
        let mut rng = fastrand::Rng::with_seed(0x5107);
        let mut a = DenseSlotMap::<String, DefaultSlotMapIndex>::new();
        // another object type, capacity and free slot cache size
        let mut b = DenseSlotMap::<(), DefaultSlotMapIndex, 2>::with_capacity(16);
        let mut issued = Vec::new();

        for step in 0..5000 {
            match rng.u8(0..100) {
                0..35 => {
                    let index = a.insert(step.to_string());
                    assert_eq!(b.insert(()), index);
                    issued.push(index);
                }
                35..45 => {
                    let index = a.insert_with_index(|_| Ok(step.to_string())).infallible().0;
                    assert_eq!(b.insert_with_index(|_| Ok(())).infallible().0, index);
                    issued.push(index);
                }
                45..50 => {
                    assert!(a.insert_with_index(|_| Err::<String, ()>(())).is_err());
                    assert!(b.insert_with_index(|_| Err::<(), ()>(())).is_err());
                }
                50..90 if !issued.is_empty() => {
                    // may be live or stale
                    let index = issued[rng.usize(..issued.len())];
                    assert_eq!(a.remove(index).is_some(), b.remove(index).is_some());
                }
                90..98 => {
                    let decisions: Vec<bool> = (0..a.len()).map(|_| rng.bool()).collect();
                    let mut a_decisions = decisions.iter();
                    a.retain(|_| *a_decisions.next().unwrap());
                    let mut b_decisions = decisions.iter();
                    b.retain(|_| *b_decisions.next().unwrap());
                }
                98..100 => {
                    drop(a.drain());
                    drop(b.drain());
                }
                _ => {}
            }

            assert_same_state(&a, &b);
        }
    }

    #[test]
    fn drain_retires_slots_near_version_overflow() {
        let mut map = DenseSlotMap::<String, DefaultSlotMapIndex>::new();
        let _index0 = map.insert("item0".to_string());

        // slot 0 is live with the highest version that may still be freed for reuse
        map.slots[0].version = MAX_REUSABLE_RELEASED_VERSION + 1;
        drop(map.drain());

        // freeing it would come too close to overflow: the slot is retired
        let index = map.insert("fresh".to_string());
        assert_eq!(
            index,
            DefaultSlotMapIndex {
                index: 1,
                version: 1
            }
        );
    }
}
