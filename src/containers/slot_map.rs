use std::{
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
    marker::PhantomData,
};

/// A map that stores each object in a slot and returns an index that refers to that object
/// only: once the object is removed, its index refers to nothing, even when the slot is reused.
///
/// # Indices
///
/// An insertion uses the free slot with the lowest index, and adds a slot only if none is free.
/// The indices therefore depend only on the sequence of operations: maps that get the same
/// operations return the same indices, whatever their implementation, object type, initial
/// capacity or other settings, and an index from one of them can be used with the others
/// (after a [`cast`](SlotMapIndex::cast), if their tags differ).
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
    /// The tag of the map's indices, see [`SlotMapIndex`].
    type Tag: ?Sized;

    fn with_capacity(capacity: usize) -> Self;

    fn insert(&mut self, value: Self::Value) -> SlotMapIndex<Self::Tag>;

    /// Inserts the object returned by `f` and returns its index and a reference to it.
    ///
    /// `f` gets the new object's index before the object is stored. If `f` returns an error or
    /// panics, nothing is inserted, and the index `f` got never refers to an object.
    fn insert_with_index<ErrorType>(
        &mut self,
        f: impl FnOnce(&SlotMapIndex<Self::Tag>) -> Result<Self::Value, ErrorType>,
    ) -> Result<(SlotMapIndex<Self::Tag>, &Self::Value), ErrorType>;

    /// Removes the object `index` points to and returns it, or `None` if `index` does not
    /// point to a live object.
    fn remove(&mut self, index: SlotMapIndex<Self::Tag>) -> Option<Self::Value>;

    fn get(&self, index: SlotMapIndex<Self::Tag>) -> Option<&Self::Value>;

    fn get_mut(&mut self, index: SlotMapIndex<Self::Tag>) -> Option<&mut Self::Value>;

    fn iter(&self) -> impl Iterator<Item = &Self::Value>;

    /// Iterates in the same order as [`iter`](Self::iter).
    fn iter_mut(&mut self) -> impl Iterator<Item = &mut Self::Value>;

    /// Iterates over the objects together with their indices, in the same order as
    /// [`iter`](Self::iter).
    fn iter_with_index(&self) -> impl Iterator<Item = (SlotMapIndex<Self::Tag>, &Self::Value)>;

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

/// Implements [`SlotMap`] for the map type `$map<T, Tag, FREE_CACHE_SIZE>` by calling its
/// inherent methods, which have the names and signatures of the trait's.
macro_rules! impl_slot_map {
    ($map:ident) => {
        // In every body, the call resolves to the inherent method: inherent methods take
        // precedence over trait methods of the same name.
        impl<T, Tag: ?Sized, const FREE_CACHE_SIZE: usize> $crate::containers::slot_map::SlotMap
            for $map<T, Tag, FREE_CACHE_SIZE>
        {
            type Value = T;
            type Tag = Tag;

            fn with_capacity(capacity: usize) -> Self {
                Self::with_capacity(capacity)
            }

            fn insert(&mut self, value: T) -> $crate::containers::slot_map::SlotMapIndex<Tag> {
                self.insert(value)
            }

            fn insert_with_index<ErrorType>(
                &mut self,
                f: impl FnOnce(&$crate::containers::slot_map::SlotMapIndex<Tag>) -> Result<T, ErrorType>,
            ) -> Result<($crate::containers::slot_map::SlotMapIndex<Tag>, &T), ErrorType> {
                self.insert_with_index(f)
            }

            fn remove(&mut self, index: $crate::containers::slot_map::SlotMapIndex<Tag>) -> Option<T> {
                self.remove(index)
            }

            fn get(&self, index: $crate::containers::slot_map::SlotMapIndex<Tag>) -> Option<&T> {
                self.get(index)
            }

            fn get_mut(&mut self, index: $crate::containers::slot_map::SlotMapIndex<Tag>) -> Option<&mut T> {
                self.get_mut(index)
            }

            fn iter(&self) -> impl Iterator<Item = &T> {
                self.iter()
            }

            fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> {
                self.iter_mut()
            }

            fn iter_with_index(&self) -> impl Iterator<Item = ($crate::containers::slot_map::SlotMapIndex<Tag>, &T)> {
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

/// The tag of a [`SlotMapIndex`] that is not tied to a type.
pub enum AnyType {}

/// Refers to one object in a slot map, or to nothing once that object has been removed.
///
/// `Tag` tells the indices of different maps apart at compile time: a map accepts only the
/// indices with its own tag. Any type can be a tag. It is never stored, and the index is
/// `Copy`, `Send`, `Sync`, comparable and hashable whatever the tag is.
///
/// ```
/// # use bytifex_utils::containers::{dense_slot_map::DenseSlotMap, slot_map::SlotMapIndex};
/// struct Transform(f32);
///
/// let mut transforms = DenseSlotMap::<Transform>::new();
/// let index: SlotMapIndex<Transform> = transforms.insert(Transform(1.5));
///
/// assert_eq!(transforms.get(index).map(|transform| transform.0), Some(1.5));
/// ```
///
/// # Serialization
///
/// With the `serde` feature the index is saved as its slot and version, e.g. as
/// `{"index":4,"version":7}` in JSON, and requires nothing of the tag. A loaded index is not
/// checked against a map: it refers to the object that has this slot and version in the map
/// it is used with. Loading fails if the version is even, which that of an index never is.
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct SlotMapIndex<Tag: ?Sized = AnyType> {
    pub(crate) index: usize,
    /// Odd, as the version of an occupied slot is. A map tells by the version alone that an
    /// index does not refer to a free slot, whose version is even.
    pub(crate) version: isize,
    /// A function pointer type, so that the index does not depend on the auto traits or the
    /// size of the tag.
    // Skipped: the tag is not saved, and a skipped field makes serde require nothing of it.
    #[cfg_attr(feature = "serde", serde(skip))]
    _tag: PhantomData<fn() -> Tag>,
}

impl<Tag: ?Sized> SlotMapIndex<Tag> {
    pub(crate) fn new(index: usize, version: isize) -> Self {
        Self {
            index,
            version,
            _tag: PhantomData,
        }
    }

    /// An index that never refers to an object.
    pub fn invalid() -> Self {
        Self::new(0, -1)
    }

    /// Replaces the index with an [invalid](Self::invalid) one and returns what it was.
    pub fn invalidate(&mut self) -> Self {
        std::mem::replace(self, Self::invalid())
    }

    /// Returns the same index with another tag, for a map that got the same operations as
    /// the one the index is from.
    ///
    /// ```
    /// # use bytifex_utils::containers::dense_slot_map::DenseSlotMap;
    /// let mut names = DenseSlotMap::<&str>::new();
    /// let mut ages = DenseSlotMap::<u32>::new();
    ///
    /// let index = names.insert("Ada");
    /// ages.insert(36);
    ///
    /// assert_eq!(ages.get(index.cast()), Some(&36));
    /// ```
    pub fn cast<Other: ?Sized>(self) -> SlotMapIndex<Other> {
        SlotMapIndex::new(self.index, self.version)
    }
}

/// A [`SlotMapIndex`] as it is saved.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
#[serde(rename = "SlotMapIndex")]
struct SavedSlotMapIndex {
    index: usize,
    version: isize,
}

#[cfg(feature = "serde")]
impl<'de, Tag: ?Sized> serde::Deserialize<'de> for SlotMapIndex<Tag> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let SavedSlotMapIndex { index, version } = serde::Deserialize::deserialize(deserializer)?;
        if version % 2 == 0 {
            return Err(serde::de::Error::custom(format_args!(
                "the version {version} of a slot map index is even"
            )));
        }

        Ok(Self::new(index, version))
    }
}

// The traits are implemented by hand, because deriving them would require them of the tag.

impl<Tag: ?Sized> Clone for SlotMapIndex<Tag> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Tag: ?Sized> Copy for SlotMapIndex<Tag> {}

impl<Tag: ?Sized> PartialEq for SlotMapIndex<Tag> {
    fn eq(&self, other: &Self) -> bool {
        (self.index, self.version) == (other.index, other.version)
    }
}

impl<Tag: ?Sized> Eq for SlotMapIndex<Tag> {}

impl<Tag: ?Sized> PartialOrd for SlotMapIndex<Tag> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<Tag: ?Sized> Ord for SlotMapIndex<Tag> {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.index, self.version).cmp(&(other.index, other.version))
    }
}

impl<Tag: ?Sized> Hash for SlotMapIndex<Tag> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.index.hash(state);
        self.version.hash(state);
    }
}

impl<Tag: ?Sized> fmt::Debug for SlotMapIndex<Tag> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlotMapIndex")
            .field("index", &self.index)
            .field("version", &self.version)
            .finish()
    }
}

/// The largest version a free slot may have and still be reused.
///
/// Live objects have odd versions, free slots even ones. Reusing a free slot issues
/// `version + 1` and releasing it again gives `version + 2`, which must not overflow: a wrapped
/// version would eventually repeat an old one, letting a stale handle match a recycled slot
/// (ABA). Slots past this limit are retired, i.e. never reused.
pub(crate) const MAX_REUSABLE_RELEASED_VERSION: isize = isize::MAX - 3;

#[cfg(test)]
mod tests {
    use std::{any::TypeId, collections::HashSet, rc::Rc};

    use crate::containers::{dense_slot_map::DenseSlotMap, sparse_slot_map::SparseSlotMap};

    use super::*;

    /// A tag that implements no trait.
    struct Opaque;

    fn tag_of<M>(_map: &M) -> TypeId
    where
        M: SlotMap,
        M::Tag: 'static,
    {
        TypeId::of::<M::Tag>()
    }

    #[test]
    fn tag_is_the_object_type_unless_another_is_given() {
        assert_eq!(
            tag_of(&DenseSlotMap::<String>::new()),
            TypeId::of::<String>()
        );
        assert_eq!(
            tag_of(&SparseSlotMap::<String>::new()),
            TypeId::of::<String>()
        );
        assert_eq!(
            tag_of(&DenseSlotMap::<String, Opaque>::new()),
            TypeId::of::<Opaque>()
        );
        assert_eq!(
            tag_of(&SparseSlotMap::<String, str, 2>::new()),
            TypeId::of::<str>()
        );

        assert_eq!(
            TypeId::of::<SlotMapIndex>(),
            TypeId::of::<SlotMapIndex<AnyType>>()
        );
    }

    #[test]
    fn index_requires_no_trait_of_its_tag() {
        fn assert_traits<T: Copy + Ord + Hash + fmt::Debug + Send + Sync>() {}

        assert_traits::<SlotMapIndex<Opaque>>();
        // neither `Send` nor `Sync`
        assert_traits::<SlotMapIndex<Rc<()>>>();
        // unsized
        assert_traits::<SlotMapIndex<str>>();
        assert_traits::<SlotMapIndex<dyn Fn()>>();
    }

    #[test]
    fn maps_require_no_trait_of_their_tag() {
        fn assert_send_and_sync<T: Send + Sync>() {}

        assert_send_and_sync::<DenseSlotMap<u32, Rc<()>>>();
        assert_send_and_sync::<SparseSlotMap<u32, Rc<()>>>();
    }

    #[test]
    fn indices_compare_by_slot_and_then_by_version() {
        let index = SlotMapIndex::<Opaque>::new;

        assert_eq!(index(1, 3), index(1, 3));
        assert_ne!(index(1, 3), index(1, 5));
        assert_ne!(index(1, 3), index(2, 3));
        assert!(index(1, 3) < index(1, 5));
        assert!(index(1, 5) < index(2, 1));

        let distinct: HashSet<_> = [index(1, 3), index(1, 3), index(1, 5)].into();
        assert_eq!(distinct.len(), 2);
    }

    #[test]
    fn debug_shows_the_slot_and_the_version() {
        assert_eq!(
            format!("{:?}", SlotMapIndex::<Opaque>::new(4, 7)),
            "SlotMapIndex { index: 4, version: 7 }"
        );
    }

    #[test]
    fn cast_index_refers_to_the_same_slot_of_another_map() {
        let mut names = DenseSlotMap::<&str>::new();
        let mut ages = SparseSlotMap::<u32>::new();
        names.insert("Ada");
        ages.insert(36);
        let name = names.insert("Grace");
        let age = ages.insert(45);

        assert_eq!(ages.get(name.cast()), Some(&45));
        assert_eq!(names.get(age.cast()), Some(&"Grace"));
        assert_eq!(name.cast(), age);
        assert_eq!(name.cast::<u32>().cast(), name);
    }

    #[test]
    fn invalidate_returns_the_index_and_leaves_an_invalid_one() {
        let mut map = DenseSlotMap::<u32>::new();
        let original = map.insert(7);
        let mut index = original;

        assert_eq!(index.invalidate(), original);
        assert_eq!(index, SlotMapIndex::invalid());
        assert_eq!(map.get(index), None);
        assert_eq!(map.get(original), Some(&7));
    }

    #[cfg(feature = "serde")]
    mod serialization {
        use super::*;

        #[test]
        fn index_is_saved_as_its_slot_and_version() {
            let json = serde_json::to_string(&SlotMapIndex::<Opaque>::new(4, 7)).unwrap();
            assert_eq!(json, r#"{"index":4,"version":7}"#);

            let loaded: SlotMapIndex<Opaque> = serde_json::from_str(&json).unwrap();
            assert_eq!(loaded, SlotMapIndex::new(4, 7));
        }

        #[test]
        fn invalid_index_stays_invalid() {
            let json = serde_json::to_string(&SlotMapIndex::<Opaque>::invalid()).unwrap();
            let loaded: SlotMapIndex<Opaque> = serde_json::from_str(&json).unwrap();

            assert_eq!(loaded, SlotMapIndex::invalid());
        }

        #[test]
        fn loaded_index_refers_to_the_same_object() {
            let mut map = DenseSlotMap::<&str>::new();
            map.insert("Ada");
            let removed = map.insert("Alan");
            let kept = map.insert("Grace");
            map.remove(removed);

            let json = serde_json::to_string(&[kept, removed]).unwrap();
            let [kept, removed]: [SlotMapIndex<&str>; 2] = serde_json::from_str(&json).unwrap();

            assert_eq!(map.get(kept), Some(&"Grace"));
            assert_eq!(map.get(removed), None);
        }

        #[test]
        fn index_with_an_even_version_is_not_loaded() {
            // 2 is the version of a slot whose first object was removed
            for version in [2, 0, -2] {
                let json = format!(r#"{{"index":0,"version":{version}}}"#);
                let error = serde_json::from_str::<SlotMapIndex<Opaque>>(&json).unwrap_err();

                assert!(error.to_string().contains("is even"), "{error}");
            }
        }

        #[test]
        fn serialization_requires_no_trait_of_the_tag() {
            fn assert_traits<T: serde::Serialize + serde::de::DeserializeOwned>() {}

            assert_traits::<SlotMapIndex<Opaque>>();
            // unsized
            assert_traits::<SlotMapIndex<str>>();
            assert_traits::<SlotMapIndex<dyn Fn()>>();
        }
    }
}
