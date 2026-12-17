use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::mem::DropGuard;

pub trait ObjectPoolIndex:
    Sized + Into<DefaultObjectPoolIndex> + From<DefaultObjectPoolIndex>
{
    fn invalid() -> Self;
    fn is_valid(&self) -> bool;
    fn invalidate(&mut self) -> Self;
    fn next_index<T>(&self, object_pool: &ObjectPool<T, Self>) -> Self;
}

impl<IndexType> ObjectPoolIndex for IndexType
where
    IndexType: From<DefaultObjectPoolIndex> + Into<DefaultObjectPoolIndex> + Clone,
{
    fn invalid() -> Self {
        DefaultObjectPoolIndex::invalid().into()
    }

    fn is_valid(&self) -> bool {
        let default_index: DefaultObjectPoolIndex = self.clone().into();
        default_index.is_valid()
    }

    fn invalidate(&mut self) -> Self {
        let mut id = Self::invalid();
        std::mem::swap(&mut id, self);

        id
    }

    fn next_index<T>(&self, object_pool: &ObjectPool<T, Self>) -> Self {
        let default_index: DefaultObjectPoolIndex = self.clone().into();
        default_index.next_index(object_pool).into()
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct DefaultObjectPoolIndex {
    index: usize,
    version: isize,
}

/// Declares a newtype wrapping [`DefaultObjectPoolIndex`] with the `From`/`Into` impls
/// required by [`ObjectPoolIndex`], so it can be used as an [`ObjectPool`] index type.
///
/// Usable both inside and outside this crate, e.g.:
/// ```
/// bytifex_utils::object_pool_index!(struct MyIndex);
/// bytifex_utils::object_pool_index!(pub struct MyPublicIndex);
/// ```
#[macro_export]
macro_rules! object_pool_index {
    ($(#[$meta:meta])* $vis:vis struct $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash)]
        $vis struct $name($crate::containers::object_pool::DefaultObjectPoolIndex);

        impl ::std::convert::From<$name> for $crate::containers::object_pool::DefaultObjectPoolIndex {
            fn from(index: $name) -> $crate::containers::object_pool::DefaultObjectPoolIndex {
                index.0
            }
        }

        impl ::std::convert::From<$crate::containers::object_pool::DefaultObjectPoolIndex> for $name {
            fn from(index: $crate::containers::object_pool::DefaultObjectPoolIndex) -> Self {
                Self(index)
            }
        }
    };
}

impl DefaultObjectPoolIndex {
    pub fn invalid() -> Self {
        Self {
            index: 0,
            version: -1,
        }
    }

    /// Whether this is not the [`invalid`](Self::invalid) handle. It does not check whether the
    /// object is still in a pool; use [`ObjectPool::get_ref`] for that.
    pub fn is_valid(&self) -> bool {
        *self != Self::invalid()
    }

    pub fn invalidate(&mut self) -> Self {
        let mut id = Self::invalid();
        std::mem::swap(&mut id, self);

        id
    }

    /// The handle of the object stored right after this one in iteration (dense) order.
    ///
    /// Returns the invalid handle at the end, and for a stale handle, whose object has no
    /// position anymore. To release objects while walking, continue from the handle that
    /// [`ObjectPool::release_object`] leaves behind instead of calling this:
    ///
    /// ```
    /// # use bytifex_utils::containers::object_pool::{DefaultObjectPoolIndex, ObjectPool};
    /// let mut pool = ObjectPool::<u32, DefaultObjectPoolIndex>::new();
    /// for value in 0..10 {
    ///     pool.create_object(value);
    /// }
    ///
    /// let mut cur = pool.first_index();
    /// while cur.is_valid() {
    ///     if pool.get_ref(cur).is_some_and(|value| value % 2 == 0) {
    ///         pool.release_object(&mut cur);
    ///     } else {
    ///         cur = cur.next_index(&pool);
    ///     }
    /// }
    ///
    /// assert!(pool.iter().all(|value| value % 2 == 1));
    /// assert_eq!(pool.len(), 5);
    /// ```
    pub fn next_index<T, IndexType: ObjectPoolIndex>(
        &self,
        object_pool: &ObjectPool<T, IndexType>,
    ) -> Self {
        match object_pool.slots.get(self.index) {
            Some(slot)
                if slot.version == self.version
                    && slot.dense_index + 1 < object_pool.values.len() =>
            {
                object_pool.index_at(slot.dense_index + 1)
            }
            _ => Self::invalid(),
        }
    }
}

struct Slot {
    version: isize,
    /// Position of the object in `values`; meaningful only while the slot is live (odd version).
    dense_index: usize,
}

/// The largest version a free slot may have and still be reused.
///
/// Live objects have odd versions, free slots even ones. Reusing a free slot issues
/// `version + 1` and releasing it again gives `version + 2`, which must not overflow: a wrapped
/// version would eventually repeat an old one, letting a stale handle match a recycled slot
/// (ABA). Slots past this limit are retired, i.e. never reused.
const MAX_REUSABLE_RELEASED_VERSION: isize = isize::MAX - 3;

/// Stores its objects densely in one `Vec`, so iteration never skips gaps.
///
/// Handles point to slots, and a live slot points to its object's position in `values`.
/// Releasing an object moves the last object into the freed position (`swap_remove`), so
/// iteration order is not creation order once objects have been released.
pub struct ObjectPool<T, IndexType: ObjectPoolIndex> {
    values: Vec<T>,
    /// `dense_to_slot[i]` is the slot of `values[i]`.
    dense_to_slot: Vec<usize>,
    slots: Vec<Slot>,
    free_slots: BinaryHeap<Reverse<usize>>,
    _marker: std::marker::PhantomData<IndexType>,
}

impl<T, IndexType: ObjectPoolIndex> Default for ObjectPool<T, IndexType> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, IndexType: ObjectPoolIndex> ObjectPool<T, IndexType> {
    pub fn new() -> Self {
        ObjectPool {
            values: Vec::new(),
            dense_to_slot: Vec::new(),
            slots: Vec::new(),
            free_slots: BinaryHeap::new(),
            _marker: Default::default(),
        }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        ObjectPool {
            values: Vec::with_capacity(capacity),
            dense_to_slot: Vec::with_capacity(capacity),
            slots: Vec::with_capacity(capacity),
            free_slots: BinaryHeap::with_capacity(capacity),
            _marker: Default::default(),
        }
    }

    pub fn create_object(&mut self, value: T) -> IndexType {
        let dense_index = self.values.len();

        let (index, version) = match self.free_slots.pop() {
            Some(Reverse(index)) => {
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

                (index, version)
            }
        };

        self.values.push(value);
        self.dense_to_slot.push(index);

        DefaultObjectPoolIndex { index, version }.into()
    }

    pub fn create_object_with_fn<ErrorType>(
        &mut self,
        f: impl FnOnce(&IndexType) -> Result<T, ErrorType>,
    ) -> Result<(IndexType, &T), ErrorType> {
        // Reserve a free slot. A fresh slot is pushed as a free placeholder (version 0), so both
        // cases are handled identically from here on.
        let index = match self.free_slots.peek() {
            Some(&Reverse(index)) => index,
            None => {
                let index = self.slots.len();
                self.slots.push(Slot {
                    version: 0,
                    dense_index: 0,
                });
                self.free_slots.push(Reverse(index));
                index
            }
        };

        let version = self.slots[index].version + 1;
        let pool_index: IndexType = DefaultObjectPoolIndex { index, version }.into();

        // `f` sees the handle before the slot is committed and may keep a copy of it. If `f`
        // fails or panics, the guard burns that version so it is never issued again.
        let guard = DropGuard::new(&mut *self, |pool: &mut Self| pool.burn_reserved_slot(index));
        let value = f(&pool_index)?;
        let pool = DropGuard::dismiss(guard);

        pool.free_slots.pop();

        let dense_index = pool.values.len();
        let slot = &mut pool.slots[index];
        slot.version = version;
        slot.dense_index = dense_index;

        pool.values.push(value);
        pool.dense_to_slot.push(index);

        Ok((pool_index, &pool.values[dense_index]))
    }

    /// Burns the version handed out for the free slot `index` (the top of `free_slots`) by a
    /// `create_object_with_fn` call whose callback failed or panicked.
    fn burn_reserved_slot(&mut self, index: usize) {
        let slot = &mut self.slots[index];
        // a free slot's version is even and at most MAX_REUSABLE_RELEASED_VERSION, so adding 2
        // keeps it even (free) and cannot overflow
        slot.version += 2;
        if slot.version > MAX_REUSABLE_RELEASED_VERSION {
            // retire the slot; the callback cannot touch the pool, so it is still on top
            let retired = self.free_slots.pop();
            debug_assert_eq!(retired, Some(Reverse(index)));
        }
    }

    /// Releases the object `index` points to and returns it.
    ///
    /// The last object is moved into the freed position, and `index` is set to that object's
    /// handle, which is the next one to visit when walking forward (see
    /// [`DefaultObjectPoolIndex::next_index`]). If no object was moved, or `index` did not point
    /// to a live object, `index` becomes invalid.
    pub fn release_object(&mut self, index: &mut IndexType) -> Option<T> {
        // stays invalid unless another object moves into the freed position
        let released: DefaultObjectPoolIndex = index.invalidate().into();
        let slot = self.slots.get_mut(released.index)?;
        if slot.version != released.version {
            return None;
        }

        // a matching version is odd (live) and at most MAX_REUSABLE_RELEASED_VERSION + 1,
        // so this cannot overflow
        slot.version += 1;
        let dense_index = slot.dense_index;
        if slot.version <= MAX_REUSABLE_RELEASED_VERSION {
            self.free_slots.push(Reverse(released.index));
        }

        // the last object moves into the freed position: point its slot there
        let value = self.values.swap_remove(dense_index);
        self.dense_to_slot.swap_remove(dense_index);
        if let Some(&moved_slot) = self.dense_to_slot.get(dense_index) {
            self.slots[moved_slot].dense_index = dense_index;
            *index = self.index_at(dense_index).into();
        }

        Some(value)
    }

    pub fn get_ref(&self, index: IndexType) -> Option<&T> {
        let index: DefaultObjectPoolIndex = index.into();
        let slot = self.slots.get(index.index)?;
        if slot.version == index.version {
            Some(&self.values[slot.dense_index])
        } else {
            None
        }
    }

    pub fn get_mut(&mut self, index: IndexType) -> Option<&mut T> {
        let index: DefaultObjectPoolIndex = index.into();
        let slot = self.slots.get(index.index)?;
        if slot.version == index.version {
            Some(&mut self.values[slot.dense_index])
        } else {
            None
        }
    }

    pub fn iter(&self) -> ObjectPoolIter<'_, T> {
        ObjectPoolIter {
            inner_iterator: self.values.iter(),
        }
    }

    pub fn iter_mut(&mut self) -> ObjectPoolIterMut<'_, T> {
        ObjectPoolIterMut {
            inner_iterator: self.values.iter_mut(),
        }
    }

    /// Iterates over the objects together with their handles, in the same order as
    /// [`iter`](Self::iter).
    ///
    /// Much faster than walking with [`first_index`](Self::first_index) and
    /// [`next_index`](DefaultObjectPoolIndex::next_index): it steps through positions, so the
    /// loads of one step do not wait for the previous step's.
    pub fn iter_with_index(&self) -> impl Iterator<Item = (IndexType, &T)> {
        self.dense_to_slot
            .iter()
            .zip(&self.values)
            .map(|(&index, value)| {
                let handle = DefaultObjectPoolIndex {
                    index,
                    version: self.slots[index].version,
                };
                (handle.into(), value)
            })
    }

    /// Keeps only the objects for which `keep` returns `true` and releases the others, like
    /// [`Vec::retain`]. `keep` is called exactly once for each object.
    ///
    /// Unlike `Vec::retain`, the order of the kept objects is not preserved: every release
    /// moves the last object into the freed position.
    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        let mut dense_index = 0;
        while dense_index < self.values.len() {
            if keep(&self.values[dense_index]) {
                dense_index += 1;
            } else {
                // the last, not yet visited object moves into `dense_index`: visit it next
                let mut index: IndexType = self.index_at(dense_index).into();
                self.release_object(&mut index);
            }
        }
    }

    pub fn drain(&mut self) -> ObjectPoolDrain<T> {
        self.dense_to_slot.clear();
        self.slots.clear();
        self.free_slots.clear();

        ObjectPoolDrain {
            inner_iterator: std::mem::take(&mut self.values).into_iter(),
        }
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The handle of the first object (in iteration order) matching `pred`, or the invalid
    /// handle if none does.
    pub fn find_first_index(&self, pred: impl Fn(&T) -> bool) -> IndexType {
        match self.values.iter().position(pred) {
            Some(dense_index) => self.index_at(dense_index).into(),
            None => IndexType::invalid(),
        }
    }

    /// The handle of the first object in iteration order, or the invalid handle if the pool is
    /// empty.
    pub fn first_index(&self) -> IndexType {
        if self.values.is_empty() {
            IndexType::invalid()
        } else {
            self.index_at(0).into()
        }
    }

    /// The handle of the object at `dense_index` in `values`.
    fn index_at(&self, dense_index: usize) -> DefaultObjectPoolIndex {
        let index = self.dense_to_slot[dense_index];
        DefaultObjectPoolIndex {
            index,
            version: self.slots[index].version,
        }
    }
}

pub struct ObjectPoolIter<'a, T> {
    inner_iterator: std::slice::Iter<'a, T>,
}

impl<'a, T> Iterator for ObjectPoolIter<'a, T> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner_iterator.next()
    }
}

pub struct ObjectPoolIterMut<'a, T> {
    inner_iterator: std::slice::IterMut<'a, T>,
}

impl<'a, T> Iterator for ObjectPoolIterMut<'a, T> {
    type Item = &'a mut T;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner_iterator.next()
    }
}

pub struct ObjectPoolDrain<T> {
    inner_iterator: std::vec::IntoIter<T>,
}

impl<T> Iterator for ObjectPoolDrain<T> {
    type Item = T;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner_iterator.next()
    }
}

#[cfg(test)]
mod tests {
    use crate::infallible::UnwrapInfallible;

    use super::*;

    #[test]
    fn create_release_create() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let index0 = pool.create_object("item0".to_string());
        let index1 = pool.create_object("item1".to_string());
        let index2 = pool.create_object("item2".to_string());
        let index3 = pool
            .create_object_with_fn(|_index| Ok("item3".to_string()))
            .infallible()
            .0;
        let index4 = pool
            .create_object_with_fn(|_index| Ok("item4".to_string()))
            .infallible()
            .0;

        assert_eq!(
            index0,
            DefaultObjectPoolIndex {
                index: 0,
                version: 1
            }
        );
        assert_eq!(
            index1,
            DefaultObjectPoolIndex {
                index: 1,
                version: 1
            }
        );
        assert_eq!(
            index2,
            DefaultObjectPoolIndex {
                index: 2,
                version: 1
            }
        );
        assert_eq!(
            index3,
            DefaultObjectPoolIndex {
                index: 3,
                version: 1
            }
        );
        assert_eq!(
            index4,
            DefaultObjectPoolIndex {
                index: 4,
                version: 1
            }
        );

        assert_eq!(pool.get_ref(index0).cloned(), Some("item0".to_string()));
        assert_eq!(pool.get_ref(index1).cloned(), Some("item1".to_string()));
        assert_eq!(pool.get_ref(index2).cloned(), Some("item2".to_string()));
        assert_eq!(pool.get_ref(index3).cloned(), Some("item3".to_string()));
        assert_eq!(pool.get_ref(index4).cloned(), Some("item4".to_string()));

        assert_eq!(release(&mut pool, index2), Some("item2".to_string()));
        assert_eq!(release(&mut pool, index1), Some("item1".to_string()));
        assert_eq!(release(&mut pool, index4), Some("item4".to_string()));

        let index5 = pool.create_object("item5".to_string());
        assert_eq!(
            index5,
            DefaultObjectPoolIndex {
                index: 1,
                version: 3
            }
        );
        assert_eq!(pool.get_ref(index5).cloned(), Some("item5".to_string()));
    }

    #[test]
    fn accessing_released_object() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let _index0 = pool.create_object("item0".to_string());
        let index1 = pool.create_object("item1".to_string());
        let index2 = pool.create_object("item2".to_string());
        let _index3 = pool
            .create_object_with_fn(|_index| Ok("item3".to_string()))
            .infallible()
            .0;
        let index4 = pool
            .create_object_with_fn(|_index| Ok("item4".to_string()))
            .infallible()
            .0;

        assert_eq!(pool.len(), 5);

        assert_eq!(release(&mut pool, index2), Some("item2".to_string()));
        assert_eq!(release(&mut pool, index1), Some("item1".to_string()));
        assert_eq!(release(&mut pool, index4), Some("item4".to_string()));

        assert_eq!(pool.len(), 2);

        assert_eq!(pool.get_ref(index1), None);
        assert_eq!(pool.get_ref(index2), None);
        assert_eq!(pool.get_ref(index4), None);

        assert_eq!(pool.get_mut(index1), None);
        assert_eq!(pool.get_mut(index2), None);
        assert_eq!(pool.get_mut(index4), None);
    }

    #[test]
    fn releasing_invalid_index() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let _index0 = pool.create_object("item0".to_string());
        let _index1 = pool.create_object("item1".to_string());
        let index2 = pool.create_object("item2".to_string());
        let _index3 = pool
            .create_object_with_fn(|_index| Ok("item3".to_string()))
            .infallible()
            .0;
        let _index4 = pool
            .create_object_with_fn(|_index| Ok("item4".to_string()))
            .infallible()
            .0;

        assert_eq!(release(&mut pool, index2), Some("item2".to_string()));
        assert!(release(&mut pool, index2).is_none());
    }

    /// Releases through a copy of `index`, so the caller's handle stays as it was (stale).
    fn release(
        pool: &mut ObjectPool<String, DefaultObjectPoolIndex>,
        mut index: DefaultObjectPoolIndex,
    ) -> Option<String> {
        pool.release_object(&mut index)
    }

    /// Calls `create_object_with_fn` with a callback that leaks its handle and then fails.
    fn leak_handle_and_fail(
        pool: &mut ObjectPool<String, DefaultObjectPoolIndex>,
    ) -> DefaultObjectPoolIndex {
        let mut leaked = DefaultObjectPoolIndex::invalid();
        let result = pool.create_object_with_fn(|index| {
            leaked = *index;
            Err::<String, ()>(())
        });
        assert!(result.is_err());
        leaked
    }

    #[test]
    fn failed_create_with_fn_on_fresh_slot_burns_handle() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let leaked = leak_handle_and_fail(&mut pool);
        assert_eq!(pool.len(), 0);
        assert_eq!(pool.iter().count(), 0);
        assert!(!pool.first_index().is_valid());

        let index = pool.create_object("item0".to_string());
        assert_ne!(index, leaked);
        assert_eq!(pool.get_ref(leaked), None);
        assert_eq!(release(&mut pool, leaked), None);
        assert_eq!(pool.get_ref(index).cloned(), Some("item0".to_string()));
    }

    #[test]
    fn failed_create_with_fn_on_free_slot_burns_handle() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let index0 = pool.create_object("item0".to_string());
        assert_eq!(release(&mut pool, index0), Some("item0".to_string()));

        let leaked = leak_handle_and_fail(&mut pool);
        assert_eq!(pool.len(), 0);

        let index = pool
            .create_object_with_fn(|_index| Ok("item1".to_string()))
            .infallible()
            .0;
        // the free slot is still reused, but with a version the callback never saw
        assert_eq!(
            index,
            DefaultObjectPoolIndex {
                index: 0,
                version: 5
            }
        );
        assert_eq!(pool.get_ref(leaked), None);
        assert_eq!(release(&mut pool, leaked), None);
        assert_eq!(pool.len(), 1);
    }

    #[test]
    fn panicking_create_with_fn_burns_handle() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let mut leaked = DefaultObjectPoolIndex::invalid();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = pool.create_object_with_fn(|index| -> Result<String, ()> {
                leaked = *index;
                panic!("callback panicked");
            });
        }));
        assert!(result.is_err());
        assert_eq!(pool.len(), 0);

        let index = pool.create_object("item0".to_string());
        assert_ne!(index, leaked);
        assert_eq!(pool.get_ref(leaked), None);
    }

    #[test]
    fn slot_is_retired_before_version_overflow() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();
        let _index0 = pool.create_object("item0".to_string());

        // fast-forward slot 0 to the last version that may still be reused
        pool.slots[0].version = MAX_REUSABLE_RELEASED_VERSION - 1;
        let index = DefaultObjectPoolIndex {
            index: 0,
            version: MAX_REUSABLE_RELEASED_VERSION - 1,
        };
        assert_eq!(release(&mut pool, index), Some("item0".to_string()));

        let index = pool.create_object("reused".to_string());
        assert_eq!(
            index,
            DefaultObjectPoolIndex {
                index: 0,
                version: MAX_REUSABLE_RELEASED_VERSION + 1
            }
        );

        // the next reuse would come too close to overflow: the slot is retired
        assert_eq!(release(&mut pool, index), Some("reused".to_string()));
        let index = pool.create_object("fresh".to_string());
        assert_eq!(
            index,
            DefaultObjectPoolIndex {
                index: 1,
                version: 1
            }
        );
        assert_eq!(pool.len(), 1);
    }

    #[test]
    fn failed_create_with_fn_retires_slot_near_overflow() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();
        let _index0 = pool.create_object("item0".to_string());

        // slot 0 is free with the highest reusable version
        pool.slots[0].version = MAX_REUSABLE_RELEASED_VERSION - 1;
        let index = DefaultObjectPoolIndex {
            index: 0,
            version: MAX_REUSABLE_RELEASED_VERSION - 1,
        };
        assert_eq!(release(&mut pool, index), Some("item0".to_string()));

        // burning a version pushes the slot past the limit, so it must be retired
        let leaked = leak_handle_and_fail(&mut pool);
        assert_eq!(leaked.index, 0);

        let index = pool.create_object("fresh".to_string());
        assert_eq!(
            index,
            DefaultObjectPoolIndex {
                index: 1,
                version: 1
            }
        );
        assert_eq!(pool.get_ref(leaked), None);
    }

    #[test]
    fn iterate_ref_on_empty() {
        let pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();
        let mut counter = 0;
        for _ in pool.iter() {
            counter += 1;
        }
        assert_eq!(counter, 0);
    }

    #[test]
    fn iterate_mut_on_empty() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();
        let mut counter = 0;
        for _ in pool.iter_mut() {
            counter += 1;
        }
        assert_eq!(counter, 0);
    }

    #[test]
    fn iterate_ref() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let _index0 = pool.create_object("item0".to_string());
        let index1 = pool.create_object("item1".to_string());
        let _index2 = pool.create_object("item2".to_string());
        let index3 = pool
            .create_object_with_fn(|_index| Ok("item3".to_string()))
            .infallible()
            .0;
        let index4 = pool
            .create_object_with_fn(|_index| Ok("item4".to_string()))
            .infallible()
            .0;

        {
            let mut counter = 0;
            for item in pool.iter() {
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

        assert_eq!(release(&mut pool, index1), Some("item1".to_string()));
        assert_eq!(release(&mut pool, index3), Some("item3".to_string()));
        assert_eq!(release(&mut pool, index4), Some("item4".to_string()));

        {
            let mut counter = 0;
            for item in pool.iter() {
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
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let index0 = pool.create_object("item0".to_string());
        let index1 = pool.create_object("item1".to_string());
        let index2 = pool.create_object("item2".to_string());
        let index3 = pool
            .create_object_with_fn(|_index| Ok("item3".to_string()))
            .infallible()
            .0;
        let index4 = pool
            .create_object_with_fn(|_index| Ok("item4".to_string()))
            .infallible()
            .0;

        {
            let mut counter = 0;
            for item in pool.iter_mut() {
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

        assert_eq!(release(&mut pool, index1), Some("item1".to_string()));
        assert_eq!(release(&mut pool, index3), Some("item3".to_string()));
        assert_eq!(release(&mut pool, index4), Some("item4".to_string()));

        {
            let mut counter = 0;
            for item in pool.iter_mut() {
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

        assert_eq!(pool.get_ref(index0).cloned(), Some("new value".to_string()));
        assert_eq!(pool.get_ref(index2).cloned(), Some("new value".to_string()));
    }

    #[test]
    fn first_index() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let index0 = pool.create_object("item0".to_string());
        let index1 = pool.create_object("item1".to_string());
        let _index2 = pool.create_object("item1".to_string());
        let index3 = pool.create_object("item2".to_string());
        let _index4 = pool.create_object("item2".to_string());
        let _index5 = pool.create_object("item2".to_string());

        assert_eq!(pool.find_first_index(|item| item == "item0"), index0);
        assert_eq!(pool.find_first_index(|item| item == "item1"), index1);
        assert_eq!(pool.find_first_index(|item| item == "item2"), index3);
        assert!(!pool.find_first_index(|item| item == "item3").is_valid());
    }

    #[test]
    fn next_index_on_empty_pool() {
        let pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        assert!(!pool.first_index().is_valid());
    }

    #[test]
    fn next_index_finds_immediate_next() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let index0 = pool.create_object("item0".to_string());
        let index1 = pool.create_object("item1".to_string());

        let first = pool.first_index();

        assert_eq!(first, index0);
        assert_eq!(first.next_index(&pool), index1);
        assert!(!index1.next_index(&pool).is_valid());
    }

    #[test]
    fn next_index_skips_released_slots() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let _index0 = pool.create_object("item0".to_string());
        let index1 = pool.create_object("item1".to_string());
        let index2 = pool.create_object("item2".to_string());
        let index3 = pool.create_object("item3".to_string());
        let first = pool.first_index();

        assert_eq!(release(&mut pool, index1), Some("item1".to_string()));
        assert_eq!(release(&mut pool, index2), Some("item2".to_string()));

        assert_eq!(first.next_index(&pool), index3);
        assert!(!index3.next_index(&pool).is_valid());
    }

    #[test]
    fn next_index_from_stale_handle_returns_invalid() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let index0 = pool.create_object("item0".to_string());
        let index1 = pool.create_object("item1".to_string());
        let index2 = pool.create_object("item2".to_string());
        let first = pool.first_index();

        assert_eq!(release(&mut pool, index0), Some("item0".to_string()));

        // a released object has no position anymore
        assert!(!first.next_index(&pool).is_valid());

        // item2 was moved into item0's position
        assert_eq!(pool.first_index(), index2);
        assert_eq!(index2.next_index(&pool), index1);
        assert!(!index1.next_index(&pool).is_valid());
    }

    #[test]
    fn release_moves_last_object_into_the_gap() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let index0 = pool.create_object("item0".to_string());
        let index1 = pool.create_object("item1".to_string());
        let index2 = pool.create_object("item2".to_string());
        let index3 = pool.create_object("item3".to_string());

        assert_eq!(release(&mut pool, index1), Some("item1".to_string()));
        assert_eq!(
            pool.iter().collect::<Vec<_>>(),
            vec!["item0", "item3", "item2"]
        );

        // the moved object is still reachable, changeable and releasable through its handle
        assert_eq!(pool.get_ref(index3).cloned(), Some("item3".to_string()));
        *pool.get_mut(index3).unwrap() = "item3 changed".to_string();
        assert_eq!(
            release(&mut pool, index3),
            Some("item3 changed".to_string())
        );
        assert_eq!(pool.iter().collect::<Vec<_>>(), vec!["item0", "item2"]);

        // releasing the last object moves nothing
        assert_eq!(release(&mut pool, index2), Some("item2".to_string()));
        assert_eq!(pool.iter().collect::<Vec<_>>(), vec!["item0"]);
        assert_eq!(pool.get_ref(index0).cloned(), Some("item0".to_string()));
        assert_eq!(pool.len(), 1);
    }

    #[test]
    fn is_valid() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        assert!(!DefaultObjectPoolIndex::invalid().is_valid());

        let mut index = pool.create_object("item0".to_string());
        assert!(index.is_valid());
        assert!(ObjectPoolIndex::is_valid(&index));

        assert!(index.invalidate().is_valid());
        assert!(!index.is_valid());
    }

    #[test]
    fn release_object_sets_index_to_the_moved_object() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let _index0 = pool.create_object("item0".to_string());
        let index1 = pool.create_object("item1".to_string());
        let index2 = pool.create_object("item2".to_string());
        let index3 = pool.create_object("item3".to_string());

        // item3 (last) moves into item1's position
        let mut index = index1;
        assert_eq!(pool.release_object(&mut index), Some("item1".to_string()));
        assert_eq!(index, index3);

        // item2 is last now: nothing moves
        let mut index = index2;
        assert_eq!(pool.release_object(&mut index), Some("item2".to_string()));
        assert!(!index.is_valid());

        // a stale handle releases nothing and becomes invalid
        let mut index = index1;
        assert_eq!(pool.release_object(&mut index), None);
        assert!(!index.is_valid());

        let mut index = DefaultObjectPoolIndex::invalid();
        assert_eq!(pool.release_object(&mut index), None);
        assert!(!index.is_valid());

        assert_eq!(pool.len(), 2);
    }

    #[test]
    fn release_while_walking_visits_every_object_once() {
        let mut pool = ObjectPool::<u32, DefaultObjectPoolIndex>::new();
        for value in 0..100 {
            pool.create_object(value);
        }

        // removes runs of consecutive objects, including the last one
        let mut visited = Vec::new();
        let mut cur = pool.first_index();
        while cur.is_valid() {
            let value = *pool.get_ref(cur).unwrap();
            visited.push(value);

            if !value.is_multiple_of(3) || value == 99 {
                assert_eq!(pool.release_object(&mut cur), Some(value));
            } else {
                cur = cur.next_index(&pool);
            }
        }

        visited.sort_unstable();
        assert_eq!(visited, (0..100).collect::<Vec<_>>());

        let mut remaining: Vec<_> = pool.iter().copied().collect();
        remaining.sort_unstable();
        assert_eq!(remaining, (0..99).step_by(3).collect::<Vec<_>>());
    }

    #[test]
    fn iter_with_index_on_empty() {
        let pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        assert_eq!(pool.iter_with_index().count(), 0);
    }

    #[test]
    fn iter_with_index_returns_current_handles_in_iter_order() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let index0 = pool.create_object("item0".to_string());
        let index1 = pool.create_object("item1".to_string());
        let index2 = pool.create_object("item2".to_string());
        assert_eq!(release(&mut pool, index0), Some("item0".to_string()));

        // reuses slot 0 with a new version
        let index3 = pool.create_object("item3".to_string());
        assert_eq!(index3.index, index0.index);
        assert_ne!(index3, index0);

        let pairs: Vec<_> = pool.iter_with_index().collect();
        assert_eq!(
            pairs,
            vec![
                (index2, &"item2".to_string()),
                (index1, &"item1".to_string()),
                (index3, &"item3".to_string()),
            ]
        );
        assert!(pool.iter().eq(pairs.iter().map(|(_, value)| *value)));
        for (index, value) in pairs {
            assert_eq!(pool.get_ref(index), Some(value));
        }
    }

    #[test]
    fn retain_on_empty() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        pool.retain(|_| panic!("called on an empty pool"));
        assert!(pool.is_empty());
    }

    #[test]
    fn retain_calls_keep_once_per_object() {
        let mut pool = ObjectPool::<u32, DefaultObjectPoolIndex>::new();
        let indices: Vec<_> = (0..100).map(|value| pool.create_object(value)).collect();

        // releases runs of consecutive objects, including the last one
        let mut visited = Vec::new();
        pool.retain(|&value| {
            visited.push(value);
            value.is_multiple_of(3) && value != 99
        });

        visited.sort_unstable();
        assert_eq!(visited, (0..100).collect::<Vec<_>>());

        let mut remaining: Vec<_> = pool.iter().copied().collect();
        remaining.sort_unstable();
        assert_eq!(remaining, (0..99).step_by(3).collect::<Vec<_>>());
        assert_eq!(pool.len(), 33);

        // kept handles still work, released ones are stale
        for (value, index) in (0..).zip(indices) {
            if value % 3 == 0 && value != 99 {
                assert_eq!(pool.get_ref(index), Some(&value));
            } else {
                assert_eq!(pool.get_ref(index), None);
            }
        }
    }

    #[test]
    fn retain_frees_slots_for_reuse() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let index0 = pool.create_object("item0".to_string());
        let _index1 = pool.create_object("item1".to_string());

        pool.retain(|item| item != "item0");
        assert_eq!(pool.len(), 1);

        let index2 = pool.create_object("item2".to_string());
        assert_eq!(index2.index, index0.index);
        assert_eq!(pool.get_ref(index0), None);
        assert_eq!(pool.get_ref(index2).cloned(), Some("item2".to_string()));
    }

    #[test]
    fn drain_on_empty() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let items: Vec<_> = pool.drain().collect();

        assert!(items.is_empty());
        assert!(pool.is_empty());
    }

    #[test]
    fn drain_returns_all_items_and_empties_pool() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let _index0 = pool.create_object("item0".to_string());
        let index1 = pool.create_object("item1".to_string());
        let _index2 = pool.create_object("item2".to_string());

        assert_eq!(release(&mut pool, index1), Some("item1".to_string()));

        let _index3 = pool.create_object("item3".to_string());

        let items: Vec<_> = pool.drain().collect();

        assert_eq!(
            items,
            vec![
                "item0".to_string(),
                "item2".to_string(),
                "item3".to_string()
            ]
        );

        assert!(pool.is_empty());
        assert_eq!(pool.len(), 0);
        assert_eq!(pool.iter().count(), 0);
        assert!(!pool.first_index().is_valid());
    }

    #[test]
    fn pool_is_reusable_after_drain() {
        let mut pool = ObjectPool::<String, DefaultObjectPoolIndex>::new();

        let _index0 = pool.create_object("item0".to_string());
        let _index1 = pool.create_object("item1".to_string());

        let drained: Vec<_> = pool.drain().collect();
        assert_eq!(drained.len(), 2);

        let index = pool.create_object("new item".to_string());

        assert_eq!(pool.len(), 1);
        assert_eq!(pool.get_ref(index).cloned(), Some("new item".to_string()));
        assert_eq!(
            index,
            DefaultObjectPoolIndex {
                index: 0,
                version: 1
            }
        );
    }
}
