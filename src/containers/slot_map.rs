/// A map that stores each object in a slot and returns an index that refers to that object
/// only: once the object is removed, its index refers to nothing, even when the slot is reused.
///
/// # Indices
///
/// An insertion uses the free slot with the lowest index, and adds a slot only if none is free.
/// The indices therefore depend only on the sequence of operations: maps that get the same
/// operations return the same indices, whatever their implementation, object type, initial
/// capacity or other settings, and an index from one of them can be used with the others.
///
/// "The same operations" means the same calls in the same order, with the same indices, and
/// the same outcomes where the caller decides them: whether an
/// [`insert_with_index`](Self::insert_with_index) callback succeeds, fails or panics, and
/// which objects [`retain`](Self::retain) keeps.
///
/// The iteration order is up to the implementation.
pub trait SlotMap: Default {
    /// The type of the stored objects.
    type Value;
    type Index: SlotMapIndex;

    fn with_capacity(capacity: usize) -> Self;

    fn insert(&mut self, value: Self::Value) -> Self::Index;

    /// Inserts the object returned by `f` and returns its index and a reference to it.
    ///
    /// `f` gets the new object's index before the object is stored. If `f` returns an error or
    /// panics, nothing is inserted, and the index `f` got never refers to an object.
    fn insert_with_index<ErrorType>(
        &mut self,
        f: impl FnOnce(&Self::Index) -> Result<Self::Value, ErrorType>,
    ) -> Result<(Self::Index, &Self::Value), ErrorType>;

    /// Removes the object `index` points to and returns it, or `None` if `index` does not
    /// point to a live object.
    fn remove(&mut self, index: Self::Index) -> Option<Self::Value>;

    fn get(&self, index: Self::Index) -> Option<&Self::Value>;

    fn get_mut(&mut self, index: Self::Index) -> Option<&mut Self::Value>;

    fn iter(&self) -> impl Iterator<Item = &Self::Value>;

    /// Iterates in the same order as [`iter`](Self::iter).
    fn iter_mut(&mut self) -> impl Iterator<Item = &mut Self::Value>;

    /// Iterates over the objects together with their indices, in the same order as
    /// [`iter`](Self::iter).
    fn iter_with_index(&self) -> impl Iterator<Item = (Self::Index, &Self::Value)>;

    /// Keeps only the objects for which `keep` returns `true` and removes the others. `keep`
    /// is called exactly once for each object, in iteration order.
    fn retain(&mut self, keep: impl FnMut(&Self::Value) -> bool);

    /// Removes all objects and returns them as an iterator. Indices from before the drain no
    /// longer refer to an object, as after [`remove`](Self::remove).
    ///
    /// A map may remove each object only when the iterator yields it. The map is empty once
    /// the iterator has been dropped.
    fn drain(&mut self) -> impl Iterator<Item = Self::Value>;

    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Implements [`SlotMap`] for the map type `$map<T, IndexType, FREE_CACHE_SIZE>` by calling its
/// inherent methods, which have the names and signatures of the trait's.
macro_rules! impl_slot_map {
    ($map:ident) => {
        // In every body, the call resolves to the inherent method: inherent methods take
        // precedence over trait methods of the same name.
        impl<T, IndexType, const FREE_CACHE_SIZE: usize> $crate::containers::slot_map::SlotMap
            for $map<T, IndexType, FREE_CACHE_SIZE>
        where
            IndexType: $crate::containers::slot_map::SlotMapIndex,
        {
            type Value = T;
            type Index = IndexType;

            fn with_capacity(capacity: usize) -> Self {
                Self::with_capacity(capacity)
            }

            fn insert(&mut self, value: T) -> IndexType {
                self.insert(value)
            }

            fn insert_with_index<ErrorType>(
                &mut self,
                f: impl FnOnce(&IndexType) -> Result<T, ErrorType>,
            ) -> Result<(IndexType, &T), ErrorType> {
                self.insert_with_index(f)
            }

            fn remove(&mut self, index: IndexType) -> Option<T> {
                self.remove(index)
            }

            fn get(&self, index: IndexType) -> Option<&T> {
                self.get(index)
            }

            fn get_mut(&mut self, index: IndexType) -> Option<&mut T> {
                self.get_mut(index)
            }

            fn iter(&self) -> impl Iterator<Item = &T> {
                self.iter()
            }

            fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> {
                self.iter_mut()
            }

            fn iter_with_index(&self) -> impl Iterator<Item = (IndexType, &T)> {
                self.iter_with_index()
            }

            fn retain(&mut self, keep: impl FnMut(&T) -> bool) {
                self.retain(keep)
            }

            fn drain(&mut self) -> impl Iterator<Item = T> {
                self.drain()
            }

            fn len(&self) -> usize {
                self.len()
            }

            fn is_empty(&self) -> bool {
                self.is_empty()
            }
        }
    };
}
pub(crate) use impl_slot_map;

pub trait SlotMapIndex: Sized + Into<DefaultSlotMapIndex> + From<DefaultSlotMapIndex> {
    fn invalid() -> Self;
    fn invalidate(&mut self) -> Self;
}

impl<IndexType> SlotMapIndex for IndexType
where
    IndexType: From<DefaultSlotMapIndex> + Into<DefaultSlotMapIndex>,
{
    fn invalid() -> Self {
        DefaultSlotMapIndex::invalid().into()
    }

    fn invalidate(&mut self) -> Self {
        let mut id = Self::invalid();
        std::mem::swap(&mut id, self);

        id
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct DefaultSlotMapIndex {
    pub(crate) index: usize,
    pub(crate) version: isize,
}

/// Declares a newtype wrapping [`DefaultSlotMapIndex`] with the `From`/`Into` impls
/// required by [`SlotMapIndex`].
///
/// Usable both inside and outside this crate, e.g.:
/// ```
/// bytifex_utils::slot_map_index!(struct MyIndex);
/// bytifex_utils::slot_map_index!(pub struct MyPublicIndex);
/// ```
#[macro_export]
macro_rules! slot_map_index {
    ($(#[$meta:meta])* $vis:vis struct $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash)]
        $vis struct $name($crate::containers::slot_map::DefaultSlotMapIndex);

        impl ::std::convert::From<$name> for $crate::containers::slot_map::DefaultSlotMapIndex {
            fn from(index: $name) -> $crate::containers::slot_map::DefaultSlotMapIndex {
                index.0
            }
        }

        impl ::std::convert::From<$crate::containers::slot_map::DefaultSlotMapIndex> for $name {
            fn from(index: $crate::containers::slot_map::DefaultSlotMapIndex) -> Self {
                Self(index)
            }
        }
    };
}

impl DefaultSlotMapIndex {
    pub fn invalid() -> Self {
        Self {
            index: 0,
            version: -1,
        }
    }

    pub fn invalidate(&mut self) -> Self {
        let mut id = Self::invalid();
        std::mem::swap(&mut id, self);

        id
    }
}

/// The largest version a free slot may have and still be reused.
///
/// Live objects have odd versions, free slots even ones. Reusing a free slot issues
/// `version + 1` and releasing it again gives `version + 2`, which must not overflow: a wrapped
/// version would eventually repeat an old one, letting a stale handle match a recycled slot
/// (ABA). Slots past this limit are retired, i.e. never reused.
pub(crate) const MAX_REUSABLE_RELEASED_VERSION: isize = isize::MAX - 3;
