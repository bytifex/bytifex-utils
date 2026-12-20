const WORD_BITS: usize = u64::BITS as usize;

// `SetBits`, `MaybeOccupiedSlots` and `maybe_occupied_in_word` are not generic, so their functions
// would stay function calls in their generic callers, which are compiled in the crates that use
// them. Hence the `#[inline]`s.

/// Iterates over the set bits of `bits`, lowest first, and yields `first_index` plus the
/// position of each.
#[derive(Default)]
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

/// The set of the free slots that may be reused.
///
/// Up to `CACHE_SIZE` of its lowest slots are kept in a cache, where adding a slot and taking
/// the lowest one take a few steps. The other slots have a bit each in a bitmap. Summary levels
/// above the bits make finding the lowest slot of the bitmap take at most one step per level,
/// however many slots there are.
pub(crate) struct FreeSlots<const CACHE_SIZE: usize> {
    /// Bit `i` of a level is bit `i % 64` of its word `i / 64`. Bit `i` of `levels[0]` is set
    /// if slot `i` is in the bitmap, and bit `i` of `levels[n + 1]` is set if word `i` of
    /// `levels[n]` is not zero. The last level has one word.
    levels: Vec<Vec<u64>>,
    /// No word of `levels[0]` before this one has a set bit. The lowest slot of the bitmap is
    /// in this word most of the time, and then finding it does not walk the levels.
    first_word: usize,
    /// The slots are `0..slot_count`; the bits past them are not set.
    slot_count: usize,
    /// The cached slots are `cache[..cache_len]`, highest first. Each of them is lower than
    /// every slot in the bitmap.
    cache: [usize; CACHE_SIZE],
    cache_len: usize,
}

impl<const CACHE_SIZE: usize> FreeSlots<CACHE_SIZE> {
    pub(crate) fn with_capacity(slot_count: usize) -> Self {
        let mut free_slots = FreeSlots {
            levels: Vec::new(),
            first_word: 0,
            slot_count: 0,
            cache: [0; CACHE_SIZE],
            cache_len: 0,
        };
        free_slots.cover(slot_count);

        free_slots
    }

    /// Adds a slot after the last one. It is not in the set.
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

    /// Adds the slot `index`, which must not be in the set.
    pub(crate) fn insert(&mut self, index: usize) {
        if CACHE_SIZE == 0 {
            return self.insert_into_bitmap(index);
        }

        if self.cache_len == 0 {
            // the cache needs a slot to compare `index` with: the lowest one of the bitmap
            let Some(lowest) = self.take_lowest_from_bitmap() else {
                self.cache[0] = index;
                self.cache_len = 1;
                return;
            };
            self.cache[0] = lowest;
            self.cache_len = 1;
        }

        let highest = self.cache[0];
        if index < highest {
            if self.cache_len == CACHE_SIZE {
                // the highest cached slot makes room; it is lower than every slot in the bitmap
                self.insert_into_bitmap(highest);
                self.cache.copy_within(1.., 0);
                self.cache_len -= 1;
            }

            // keeps the cache sorted; a slot lower than every cached one moves none of them
            let mut position = self.cache_len;
            while position > 0 && self.cache[position - 1] < index {
                self.cache[position] = self.cache[position - 1];
                position -= 1;
            }
            self.cache[position] = index;
            self.cache_len += 1;
        } else if self.cache_len < CACHE_SIZE && self.bitmap_is_empty() {
            // higher than every cached slot, and the bitmap has no slot that could be lower
            self.cache.copy_within(..self.cache_len, 1);
            self.cache[0] = index;
            self.cache_len += 1;
        } else {
            self.insert_into_bitmap(index);
        }
    }

    /// Returns the lowest slot of the set.
    pub(crate) fn lowest(&self) -> Option<usize> {
        match self.cache_len.checked_sub(1) {
            Some(last) => Some(self.cache[last]),
            None => self.lowest_in_bitmap(),
        }
    }

    /// Removes the lowest slot of the set and returns it.
    pub(crate) fn take_lowest(&mut self) -> Option<usize> {
        if let Some(last) = self.cache_len.checked_sub(1) {
            self.cache_len = last;
            return Some(self.cache[last]);
        }

        self.take_lowest_from_bitmap()
    }

    fn insert_into_bitmap(&mut self, mut index: usize) {
        self.first_word = self.first_word.min(index / WORD_BITS);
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

    fn take_lowest_from_bitmap(&mut self) -> Option<usize> {
        let lowest = self.lowest_in_bitmap()?;
        // the words before the one of the lowest slot are zero
        self.first_word = lowest / WORD_BITS;

        let mut index = lowest;
        for words in &mut self.levels {
            let word = &mut words[index / WORD_BITS];
            *word &= !(1 << (index % WORD_BITS));
            if *word != 0 {
                // the summary bit of this word stays set
                break;
            }
            index /= WORD_BITS;
        }

        Some(lowest)
    }

    fn lowest_in_bitmap(&self) -> Option<usize> {
        if let Some(&word) = self.words().get(self.first_word)
            && word != 0
        {
            return Some(self.first_word * WORD_BITS + word.trailing_zeros() as usize);
        }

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

    fn bitmap_is_empty(&self) -> bool {
        self.levels.last().is_none_or(|top| top[0] == 0)
    }

    /// One bit per slot, set if the slot is in the bitmap.
    fn words(&self) -> &[u64] {
        self.levels.first().map_or(&[], |words| words)
    }

    /// The number of words that have a bit of a slot.
    pub(crate) fn word_count(&self) -> usize {
        self.slot_count.div_ceil(WORD_BITS)
    }

    /// Returns the slots of word `word_index` that may be occupied, lowest first: every slot
    /// that is not in the set, and the cached ones.
    ///
    /// `word_index` must be less than [`word_count`](Self::word_count).
    pub(crate) fn maybe_occupied_in_word(&self, word_index: usize) -> SetBits {
        maybe_occupied_in_word(self.words()[word_index], word_index, self.slot_count)
    }

    /// Returns the slots that may be occupied, lowest first: every slot that is not in the
    /// set, and the cached ones.
    pub(crate) fn maybe_occupied(&self) -> MaybeOccupiedSlots<'_> {
        MaybeOccupiedSlots {
            words: self.words()[..self.word_count()].iter().enumerate(),
            slot_count: self.slot_count,
            current_word: SetBits {
                bits: 0,
                first_index: 0,
            },
        }
    }
}

/// Returns the slots of a word of [`FreeSlots::words`] that are not in the bitmap, lowest
/// first. `in_bitmap` is the word, which must have a bit of a slot, and `slot_count` the number
/// of slots.
#[inline]
fn maybe_occupied_in_word(in_bitmap: u64, word_index: usize, slot_count: usize) -> SetBits {
    let first_index = word_index * WORD_BITS;
    // 1..=64, as the word has a bit of a slot
    let slots_in_word = (slot_count - first_index).min(WORD_BITS);
    let slots = u64::MAX >> (WORD_BITS - slots_in_word);

    SetBits {
        bits: !in_bitmap & slots,
        first_index,
    }
}

pub(crate) struct MaybeOccupiedSlots<'a> {
    /// The words after the current one.
    words: std::iter::Enumerate<std::slice::Iter<'a, u64>>,
    slot_count: usize,
    current_word: SetBits,
}

impl Iterator for MaybeOccupiedSlots<'_> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        loop {
            if let Some(index) = self.current_word.next() {
                return Some(index);
            }

            let (word_index, &in_bitmap) = self.words.next()?;
            self.current_word = maybe_occupied_in_word(in_bitmap, word_index, self.slot_count);
        }
    }
}

/// The slots of one bitmap word that may be occupied.
pub(crate) enum MaybeOccupiedWord {
    /// All 64 slots of the word.
    Whole(std::ops::Range<usize>),
    /// Some of the slots of the word, lowest first.
    Part(SetBits),
}

impl MaybeOccupiedSlots<'_> {
    /// Returns the slots that [`next`](Iterator::next) would yield from one word: those left
    /// of the word it is in, or else those of the following word.
    #[inline]
    pub(crate) fn next_word(&mut self) -> Option<MaybeOccupiedWord> {
        if self.current_word.bits != 0 {
            let left = std::mem::replace(
                &mut self.current_word,
                SetBits {
                    bits: 0,
                    first_index: 0,
                },
            );
            return Some(MaybeOccupiedWord::Part(left));
        }

        let (word_index, &in_bitmap) = self.words.next()?;
        let first_index = word_index * WORD_BITS;
        if in_bitmap == 0 && self.slot_count - first_index >= WORD_BITS {
            let slots = first_index..first_index + WORD_BITS;
            return Some(MaybeOccupiedWord::Whole(slots));
        }

        let slots = maybe_occupied_in_word(in_bitmap, word_index, self.slot_count);
        Some(MaybeOccupiedWord::Part(slots))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// Applies random operations to a set with the given cache size and to a model of it.
    fn check_against_a_model<const CACHE_SIZE: usize>() {
        let mut rng = fastrand::Rng::with_seed(0xf5ee);
        let mut free_slots = FreeSlots::<CACHE_SIZE>::with_capacity(0);
        let mut model = BTreeSet::new();
        assert_eq!(free_slots.lowest(), None);
        assert_eq!(free_slots.take_lowest(), None);
        assert_eq!(free_slots.maybe_occupied().next(), None);

        // more than 64 * 64 slots need three levels
        for step in 0..30_000 {
            match rng.u16(0..1000) {
                0..200 => free_slots.add_slot(),
                200..650 if free_slots.slot_count > 0 => {
                    let index = rng.usize(..free_slots.slot_count);
                    if model.insert(index) {
                        free_slots.insert(index);
                    }
                }
                650..950 => assert_eq!(free_slots.take_lowest(), model.pop_first()),
                950..955 => {
                    // empties the cache, and the bitmap from its low end
                    for _ in 0..rng.usize(..400) {
                        assert_eq!(free_slots.take_lowest(), model.pop_first());
                    }
                }
                _ => {}
            }

            assert_eq!(free_slots.lowest(), model.first().copied());
            assert!(free_slots.cache_len <= CACHE_SIZE);
            let words_before_first = &free_slots.words()[..free_slots.first_word];
            assert!(words_before_first.iter().all(|&word| word == 0));
            if step % 500 == 0 {
                check_maybe_occupied(&free_slots, &model);
            }
        }
        check_maybe_occupied(&free_slots, &model);
        assert_eq!(free_slots.levels.len(), 3);
    }

    fn check_maybe_occupied<const CACHE_SIZE: usize>(
        free_slots: &FreeSlots<CACHE_SIZE>,
        model: &BTreeSet<usize>,
    ) {
        // the slots that are not free, and the cached ones, which are the lowest free ones
        let mut expected: Vec<usize> = (0..free_slots.slot_count)
            .filter(|index| !model.contains(index))
            .chain(model.iter().copied().take(free_slots.cache_len))
            .collect();
        expected.sort_unstable();

        assert!(free_slots.maybe_occupied().eq(expected.iter().copied()));

        // word by word, after `next` has yielded some of the slots
        for yielded in [0, 1, 63, 64, 100] {
            let mut maybe_occupied = free_slots.maybe_occupied();
            let mut slots: Vec<usize> = maybe_occupied.by_ref().take(yielded).collect();
            while let Some(word) = maybe_occupied.next_word() {
                match word {
                    MaybeOccupiedWord::Whole(word) => {
                        assert_eq!((word.start % WORD_BITS, word.len()), (0, WORD_BITS));
                        slots.extend(word);
                    }
                    MaybeOccupiedWord::Part(word) => slots.extend(word),
                }
            }
            assert_eq!(slots, expected);
            assert_eq!(maybe_occupied.next(), None);
        }
        let by_word = (0..free_slots.word_count())
            .flat_map(|word_index| free_slots.maybe_occupied_in_word(word_index));
        assert!(by_word.eq(expected.iter().copied()));
    }

    #[test]
    fn free_slots_match_a_model_with_every_cache_size() {
        check_against_a_model::<0>();
        check_against_a_model::<1>();
        check_against_a_model::<2>();
        check_against_a_model::<3>();
        check_against_a_model::<16>();
    }

    #[test]
    fn capacity_does_not_add_slots() {
        let mut free_slots = FreeSlots::<0>::with_capacity(1000);
        assert_eq!(free_slots.lowest(), None);
        assert_eq!(free_slots.maybe_occupied().next(), None);

        free_slots.add_slot();
        assert_eq!(free_slots.maybe_occupied().collect::<Vec<_>>(), vec![0]);
        free_slots.insert(0);
        assert_eq!(free_slots.lowest(), Some(0));
        assert_eq!(free_slots.maybe_occupied().next(), None);
    }

    #[test]
    fn first_word_follows_the_lowest_slot_of_the_bitmap() {
        let mut free_slots = FreeSlots::<0>::with_capacity(0);
        for _ in 0..300 {
            free_slots.add_slot();
        }

        for index in [200, 250, 70] {
            free_slots.insert(index);
        }
        // words 0 and 2 have no slot, so 70 and 200 are found through the levels
        assert_eq!(free_slots.first_word, 0);
        assert_eq!(free_slots.take_lowest(), Some(70));
        assert_eq!(free_slots.first_word, 1);
        assert_eq!(free_slots.lowest(), Some(200));
        assert_eq!(free_slots.take_lowest(), Some(200));
        assert_eq!(free_slots.first_word, 3);
        // 250 is in the first word
        assert_eq!(free_slots.lowest(), Some(250));
        assert_eq!(free_slots.take_lowest(), Some(250));
        assert_eq!(free_slots.first_word, 3);
        assert_eq!(free_slots.take_lowest(), None);

        // a slot before the first word moves it back
        free_slots.insert(5);
        assert_eq!(free_slots.first_word, 0);
        assert_eq!(free_slots.take_lowest(), Some(5));
    }

    #[test]
    fn cache_takes_the_lowest_slots() {
        let mut free_slots = FreeSlots::<2>::with_capacity(0);
        for _ in 0..10 {
            free_slots.add_slot();
        }

        // 5 and 7 are cached; 3 pushes 7 out, and 9 is higher than the cached ones
        for index in [5, 7, 3, 9] {
            free_slots.insert(index);
        }
        assert_eq!(free_slots.cache[..free_slots.cache_len], [5, 3]);
        // the cached slots count as slots that may be occupied
        let maybe_occupied: Vec<_> = free_slots.maybe_occupied().collect();
        assert_eq!(maybe_occupied, vec![0, 1, 2, 3, 4, 5, 6, 8]);

        for lowest in [3, 5, 7, 9] {
            assert_eq!(free_slots.take_lowest(), Some(lowest));
        }
        assert_eq!(free_slots.take_lowest(), None);
    }
}
