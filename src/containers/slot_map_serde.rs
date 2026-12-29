//! The saved form of a slot map: the version of every slot, and the occupied slots with their
//! objects. In JSON, a map of three slots, the second of which is free:
//!
//! ```json
//! {"versions":[1,2,1],"objects":[[0,"a"],[2,"c"]]}
//! ```
//!
//! Which slots are free follows from the versions, so the set of free slots is not saved.

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize, Serializer};

use crate::containers::{free_slots::FreeSlots, slot_map::MAX_REUSABLE_RELEASED_VERSION};

/// The largest version a slot can have, which is that of a retired slot.
const MAX_VERSION: u64 = MAX_REUSABLE_RELEASED_VERSION + 2;

/// Writes the iterator that the function returns as a sequence.
struct Sequence<F>(F);

impl<F, I> Serialize for Sequence<F>
where
    F: Fn() -> I,
    I: Iterator<Item: Serialize>,
{
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq((self.0)())
    }
}

#[derive(Serialize)]
#[serde(rename = "SlotMap")]
struct SavedSlotMap<Versions, Objects> {
    versions: Versions,
    objects: Objects,
}

/// Saves a slot map. `versions` returns the version of every slot, in slot order, and `objects`
/// the occupied slots with their objects, in iteration order.
pub(crate) fn serialize<'a, T, S, Versions, Objects>(
    serializer: S,
    versions: impl Fn() -> Versions,
    objects: impl Fn() -> Objects,
) -> Result<S::Ok, S::Error>
where
    T: Serialize + 'a,
    S: Serializer,
    Versions: Iterator<Item = NonZeroU64>,
    Objects: Iterator<Item = (usize, &'a T)>,
{
    SavedSlotMap {
        versions: Sequence(versions),
        objects: Sequence(objects),
    }
    .serialize(serializer)
}

#[derive(Deserialize)]
#[serde(rename = "SlotMap")]
struct UncheckedSlotMapData<T> {
    versions: Vec<NonZeroU64>,
    objects: Vec<(usize, T)>,
}

/// A slot map as it was saved. Loading it checks that a map can be in this state:
///
/// - every version is at most [`MAX_VERSION`],
/// - every slot with an odd version has exactly one object,
/// - and no other slot has an object.
#[derive(Deserialize)]
#[serde(try_from = "UncheckedSlotMapData<T>")]
pub(crate) struct SlotMapData<T> {
    versions: Vec<NonZeroU64>,
    objects: Vec<(usize, T)>,
}

impl<T> TryFrom<UncheckedSlotMapData<T>> for SlotMapData<T> {
    type Error = String;

    fn try_from(data: UncheckedSlotMapData<T>) -> Result<Self, String> {
        let UncheckedSlotMapData { versions, objects } = data;

        let mut has_object = vec![false; versions.len()];
        for (slot, _) in &objects {
            let Some(has_object) = has_object.get_mut(*slot) else {
                let slot_count = versions.len();
                return Err(format!(
                    "an object is in slot {slot}, but there are {slot_count} slots"
                ));
            };
            if std::mem::replace(has_object, true) {
                return Err(format!("slot {slot} has more than one object"));
            }
        }

        for (slot, (&version, has_object)) in versions.iter().zip(has_object).enumerate() {
            if version.get() > MAX_VERSION {
                return Err(format!(
                    "slot {slot} has the version {version}, which is larger than {MAX_VERSION}"
                ));
            }

            let is_occupied = version.get() % 2 == 1;
            if is_occupied && !has_object {
                return Err(format!(
                    "slot {slot} is occupied (its version {version} is odd), but has no object"
                ));
            }
            if !is_occupied && has_object {
                return Err(format!(
                    "slot {slot} is free (its version {version} is even), but has an object"
                ));
            }
        }

        Ok(SlotMapData { versions, objects })
    }
}

impl<T> SlotMapData<T> {
    /// Returns the free slots that may be reused.
    pub(crate) fn free_slots<const CACHE_SIZE: usize>(&self) -> FreeSlots<CACHE_SIZE> {
        let mut free_slots = FreeSlots::with_capacity(self.versions.len());
        for (slot, &version) in self.versions.iter().enumerate() {
            free_slots.add_slot();
            if version.get() % 2 == 0 && version.get() <= MAX_REUSABLE_RELEASED_VERSION {
                free_slots.insert(slot);
            }
        }

        free_slots
    }

    /// Returns the version of every slot, in slot order, and the occupied slots with their
    /// objects, in the order they were saved in.
    pub(crate) fn into_parts(self) -> (Vec<NonZeroU64>, Vec<(usize, T)>) {
        (self.versions, self.objects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(json: &str) -> Result<SlotMapData<String>, String> {
        serde_json::from_str(json).map_err(|error| error.to_string())
    }

    #[test]
    fn consistent_data_is_loaded_as_it_was_saved() {
        let data = load(r#"{"versions":[1,2,3,4],"objects":[[2,"c"],[0,"a"]]}"#).unwrap();

        let (versions, objects) = data.into_parts();
        assert_eq!(
            versions,
            [1, 2, 3, 4].map(|version| NonZeroU64::new(version).unwrap())
        );
        assert_eq!(objects, vec![(2, "c".to_string()), (0, "a".to_string())]);

        let (versions, objects) = load(r#"{"versions":[],"objects":[]}"#)
            .unwrap()
            .into_parts();
        assert!(versions.is_empty());
        assert!(objects.is_empty());
    }

    #[test]
    fn inconsistent_data_is_rejected() {
        let cases = [
            (
                r#"{"versions":[1],"objects":[[0,"a"],[1,"b"]]}"#,
                "an object is in slot 1, but there are 1 slots",
            ),
            (
                r#"{"versions":[1],"objects":[[0,"a"],[0,"b"]]}"#,
                "slot 0 has more than one object",
            ),
            (
                r#"{"versions":[1,3],"objects":[[0,"a"]]}"#,
                "slot 1 is occupied (its version 3 is odd), but has no object",
            ),
            (
                r#"{"versions":[1,2],"objects":[[0,"a"],[1,"b"]]}"#,
                "slot 1 is free (its version 2 is even), but has an object",
            ),
            (r#"{"versions":[0],"objects":[]}"#, "expected a nonzero u64"),
            (
                r#"{"versions":[-1],"objects":[[0,"a"]]}"#,
                "expected a nonzero u64",
            ),
            (r#"{"versions":[1]}"#, "missing field `objects`"),
        ];

        for (json, expected) in cases {
            let error = load(json).err().unwrap();
            assert!(error.contains(expected), "{json}: {error}");
        }
    }

    #[test]
    fn version_that_would_overflow_is_rejected() {
        let retired = format!(r#"{{"versions":[{MAX_VERSION}],"objects":[]}}"#);
        assert!(load(&retired).is_ok());

        // the version of an invalid index, which is odd: the slot would be occupied, and
        // removing its object would overflow
        let too_large = format!(r#"{{"versions":[{}],"objects":[[0,"a"]]}}"#, u64::MAX);
        let error = load(&too_large).err().unwrap();
        assert!(error.contains("which is larger than"), "{error}");
    }

    fn free_slots<const CACHE_SIZE: usize>(data: &SlotMapData<String>) -> Vec<usize> {
        let mut free_slots = data.free_slots::<CACHE_SIZE>();
        std::iter::from_fn(|| free_slots.take_lowest()).collect()
    }

    #[test]
    fn free_slots_are_the_reusable_ones() {
        // slot 0 is occupied, and slot 2 is retired
        let json = format!(r#"{{"versions":[1,2,{MAX_VERSION},4],"objects":[[0,"a"]]}}"#);
        let data = load(&json).unwrap();

        assert_eq!(free_slots::<0>(&data), vec![1, 3]);
        assert_eq!(free_slots::<2>(&data), vec![1, 3]);
    }
}
