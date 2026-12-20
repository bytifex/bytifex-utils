const WORD_BITS: usize = u64::BITS as usize;

/// Iterates over the set bits of `bits`, lowest first, and yields `first_index` plus the
/// position of each.
pub(crate) struct SetBits {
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
pub(crate) struct FreeSlots {
    /// Bit `i` of a level is bit `i % 64` of its word `i / 64`. Bit `i` of `levels[0]` is set
    /// if slot `i` is in the set, and bit `i` of `levels[n + 1]` is set if word `i` of
    /// `levels[n]` is not zero. The last level has one word.
    levels: Vec<Vec<u64>>,
    /// The slots are `0..slot_count`; the bits past them are not set.
    slot_count: usize,
}

// The functions on the path of an insertion, a removal or an iteration step are `#[inline]`:
// they are not generic, so they would otherwise stay function calls in their generic callers,
// which are compiled in the crates that use them.
impl FreeSlots {
    pub(crate) fn with_capacity(slot_count: usize) -> Self {
        let mut free_slots = Self::default();
        free_slots.cover(slot_count);

        free_slots
    }

    /// Adds a slot after the last one. It is not in the set.
    #[inline]
    pub(crate) fn add_slot(&mut self) {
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
    pub(crate) fn insert(&mut self, mut index: usize) {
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
    pub(crate) fn remove(&mut self, mut index: usize) {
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
    pub(crate) fn lowest(&self) -> Option<usize> {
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
    pub(crate) fn word_count(&self) -> usize {
        self.slot_count.div_ceil(WORD_BITS)
    }

    /// Returns the slots of word `word_index` that are not in the set, lowest first.
    ///
    /// `word_index` must be less than [`word_count`](Self::word_count).
    #[inline]
    pub(crate) fn not_free_in_word(&self, word_index: usize) -> SetBits {
        not_free_in_word(self.words()[word_index], word_index, self.slot_count)
    }

    /// Returns the slots that are not in the set, lowest first.
    #[inline]
    pub(crate) fn not_free(&self) -> NotFreeSlots<'_> {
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

pub(crate) struct NotFreeSlots<'a> {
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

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
}
