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
