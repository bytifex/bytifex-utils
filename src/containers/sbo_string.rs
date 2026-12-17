//! A small string (small buffer optimization, SBO): it stores up to `N` bytes of UTF-8 inline
//! and moves them to the heap beyond that.

use std::{
    borrow::{Borrow, BorrowMut, Cow},
    cmp::Ordering,
    convert::Infallible,
    error::Error,
    fmt,
    hash::{Hash, Hasher},
    iter::FusedIterator,
    mem::DropGuard,
    ops::{Add, AddAssign, Deref, DerefMut, RangeBounds},
    str::{self, FromStr, Utf8Error},
};

use super::sbo_vec::{SboVec, resolve_range};

/// A small string with the interface of [`String`]: it keeps up to `N` bytes inline, without a
/// heap allocation (small buffer optimization). Growing beyond `N` bytes moves them into a
/// `Vec` ("spills"); after that it behaves like a `String`, even if it gets shorter again.
///
/// `N` counts bytes of UTF-8, not `char`s: a non-ASCII `char` takes 2 to 4 of them. Its default,
/// 23, is the largest inline buffer that keeps the string at 32 bytes on 64-bit targets.
///
/// The string types convert into it with [`From`]/[`Into`]. Where the type is not written out,
/// name it so that the default `N` applies (`let name: SboString = ...`), because type inference
/// does not fall back to it.
///
/// It dereferences to a `str`, so string slice methods (`len`, `chars`, `find`, ...) work
/// directly.
///
/// ```
/// # use bytifex_utils::containers::sbo_string::SboString;
/// let greeting: SboString = "hello".into();
/// let owned: SboString = String::from("hello").into();
/// let borrowed: SboString = (&String::from("hello")).into();
/// assert_eq!(greeting, owned);
/// assert_eq!(owned, borrowed);
///
/// let mut name = SboString::<8>::from("abc");
/// name.push_str("def");
/// assert!(!name.spilled());
///
/// name.push_str("ghi");
/// assert!(name.spilled());
/// assert_eq!(name, "abcdefghi");
/// ```
#[derive(Default, Clone)]
pub struct SboString<const N: usize = 23> {
    /// Always valid UTF-8.
    bytes: SboVec<u8, N>,
}

impl<const N: usize> SboString<N> {
    /// Creates an empty string with its bytes stored inline.
    pub const fn new() -> Self {
        Self {
            bytes: SboVec::new(),
        }
    }

    /// Creates an empty string that can hold at least `capacity` bytes without reallocating.
    /// It is stored inline if `capacity <= N`.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            bytes: SboVec::with_capacity(capacity),
        }
    }

    /// Converts `bytes` into a string if they are valid UTF-8, keeping their storage, inline or
    /// on the heap. Otherwise the error gives them back.
    ///
    /// ```
    /// # use bytifex_utils::{containers::sbo_string::SboString, sbo_vec};
    /// let text: SboString = SboString::from_utf8(sbo_vec![b'h', b'i']).unwrap();
    /// assert_eq!(text, "hi");
    ///
    /// let error = SboString::<23>::from_utf8(sbo_vec![b'h', 0xff]).unwrap_err();
    /// assert_eq!(error.utf8_error().valid_up_to(), 1);
    /// assert_eq!(error.into_bytes(), [b'h', 0xff]);
    /// ```
    pub fn from_utf8(bytes: SboVec<u8, N>) -> Result<Self, FromUtf8Error<N>> {
        match str::from_utf8(&bytes) {
            Ok(_) => Ok(Self { bytes }),
            Err(error) => Err(FromUtf8Error { bytes, error }),
        }
    }

    /// Converts `bytes` into a string without checking that they are valid UTF-8, keeping their
    /// storage, inline or on the heap.
    ///
    /// # Safety
    ///
    /// `bytes` must be valid UTF-8.
    pub unsafe fn from_utf8_unchecked(bytes: SboVec<u8, N>) -> Self {
        Self { bytes }
    }

    /// The number of bytes the string can hold without reallocating.
    pub fn capacity(&self) -> usize {
        self.bytes.capacity()
    }

    /// Whether the bytes have been moved to the heap.
    pub fn spilled(&self) -> bool {
        self.bytes.spilled()
    }

    pub fn as_str(&self) -> &str {
        // SAFETY: `bytes` is always valid UTF-8.
        unsafe { str::from_utf8_unchecked(&self.bytes) }
    }

    pub fn as_mut_str(&mut self) -> &mut str {
        // SAFETY: `bytes` is always valid UTF-8, and `&mut str` only allows changes that keep
        // it valid.
        unsafe { str::from_utf8_unchecked_mut(&mut self.bytes) }
    }

    /// Appends `ch` to the end, spilling to the heap if the inline buffer is too small.
    pub fn push(&mut self, ch: char) {
        self.push_str(ch.encode_utf8(&mut [0; 4]));
    }

    /// Appends `string` to the end, spilling to the heap if the inline buffer is too small.
    pub fn push_str(&mut self, string: &str) {
        self.bytes.extend_from_slice(string.as_bytes());
    }

    /// Removes the last `char` and returns it, or `None` if the string is empty.
    pub fn pop(&mut self) -> Option<char> {
        let ch = self.chars().next_back()?;
        self.bytes.truncate(self.len() - ch.len_utf8());
        Some(ch)
    }

    /// Reserves capacity for at least `additional` more bytes, spilling to the heap if the
    /// inline buffer is too small.
    ///
    /// # Panics
    ///
    /// Panics if the new capacity overflows `usize` or exceeds `isize::MAX` bytes.
    pub fn reserve(&mut self, additional: usize) {
        self.bytes.reserve(additional);
    }

    /// Shortens the string to `new_len` bytes. Does nothing if `new_len >= len`.
    ///
    /// # Panics
    ///
    /// Panics if `new_len` is not on a `char` boundary.
    pub fn truncate(&mut self, new_len: usize) {
        if new_len < self.len() {
            assert!(
                self.is_char_boundary(new_len),
                "new_len (is {new_len}) should be on a char boundary"
            );
            self.bytes.truncate(new_len);
        }
    }

    pub fn clear(&mut self) {
        self.bytes.clear();
    }

    /// Inserts `ch` at byte position `index`, moving the bytes after it to the right.
    ///
    /// # Panics
    ///
    /// Panics if `index > len` or `index` is not on a `char` boundary.
    pub fn insert(&mut self, index: usize, ch: char) {
        self.insert_str(index, ch.encode_utf8(&mut [0; 4]));
    }

    /// Inserts `string` at byte position `index`, moving the bytes after it to the right.
    ///
    /// # Panics
    ///
    /// Panics if `index > len` or `index` is not on a `char` boundary.
    pub fn insert_str(&mut self, index: usize, string: &str) {
        assert!(
            self.is_char_boundary(index),
            "index (is {index}) should be <= len (is {}) and on a char boundary",
            self.len()
        );
        // append, then rotate the inserted bytes into place
        self.bytes.extend_from_slice(string.as_bytes());
        self.bytes[index..].rotate_right(string.len());
    }

    /// Removes the `char` at byte position `index` and returns it.
    ///
    /// # Panics
    ///
    /// Panics if `index >= len` or `index` is not on a `char` boundary.
    pub fn remove(&mut self, index: usize) -> char {
        let ch = self[index..]
            .chars()
            .next()
            .expect("cannot remove a char from the end of a string");
        self.bytes.drain(index..index + ch.len_utf8());
        ch
    }

    /// Keeps only the `char`s for which `keep` returns `true`, in their order.
    ///
    /// If `keep` panics, the string keeps the `char`s kept so far and those not visited yet.
    pub fn retain(&mut self, mut keep: impl FnMut(char) -> bool) {
        let len = self.len();
        // `bytes[..written]` holds the kept chars and `bytes[read..]` the ones not visited yet,
        // both valid UTF-8; the gap between them is joined when the guard is dropped
        let mut state = DropGuard::new(
            (&mut self.bytes, 0, 0),
            move |(bytes, read, written): (&mut SboVec<u8, N>, usize, usize)| {
                bytes.copy_within(read.., written);
                bytes.truncate(written + (len - read));
            },
        );

        while state.1 < len {
            let (bytes, read, written) = &mut *state;
            // SAFETY: `bytes[read..]` has not been changed, so it is valid UTF-8, and `read` is
            // on a char boundary.
            let ch = unsafe { str::from_utf8_unchecked(&bytes[*read..]) }
                .chars()
                .next()
                .expect("read < len");
            let ch_len = ch.len_utf8();
            if keep(ch) {
                bytes.copy_within(*read..*read + ch_len, *written);
                *written += ch_len;
            }
            *read += ch_len;
        }
    }

    /// Removes the bytes in `range` and returns their `char`s as an iterator, like
    /// [`String::drain`].
    ///
    /// The range is removed when the iterator is dropped, also the `char`s it did not return.
    /// If the iterator is leaked (e.g. with [`mem::forget`](std::mem::forget)), the string
    /// stays unchanged.
    ///
    /// # Panics
    ///
    /// Panics if the start of `range` is after its end, its end is after `len`, or either is
    /// not on a `char` boundary.
    pub fn drain(&mut self, range: impl RangeBounds<usize>) -> Drain<'_, N> {
        let (start, end) = self.resolve_char_range(range);
        Drain {
            string: self,
            start,
            end,
            front: start,
            back: end,
        }
    }

    /// Replaces the bytes in `range` with `replace_with`.
    ///
    /// # Panics
    ///
    /// Panics if the start of `range` is after its end, its end is after `len`, or either is
    /// not on a `char` boundary.
    pub fn replace_range(&mut self, range: impl RangeBounds<usize>, replace_with: &str) {
        let (start, end) = self.resolve_char_range(range);
        self.bytes.drain(start..end);
        // append, then rotate the replacement into place
        self.bytes.extend_from_slice(replace_with.as_bytes());
        self.bytes[start..].rotate_right(replace_with.len());
    }

    /// Resolves `range` to `start..end` within the string, panicking if it is out of bounds or
    /// either end is not on a `char` boundary.
    fn resolve_char_range(&self, range: impl RangeBounds<usize>) -> (usize, usize) {
        let (start, end) = resolve_range(range, self.len());
        assert!(
            self.is_char_boundary(start),
            "range start (is {start}) should be on a char boundary"
        );
        assert!(
            self.is_char_boundary(end),
            "range end (is {end}) should be on a char boundary"
        );
        (start, end)
    }

    /// Splits off the bytes from `at` onwards and returns them. The returned string is stored
    /// inline if it has at most `N` bytes.
    ///
    /// # Panics
    ///
    /// Panics if `at > len` or `at` is not on a `char` boundary.
    pub fn split_off(&mut self, at: usize) -> Self {
        assert!(
            self.is_char_boundary(at),
            "`at` split index (is {at}) should be <= len (is {}) and on a char boundary",
            self.len()
        );
        Self {
            bytes: self.bytes.split_off(at),
        }
    }

    /// Converts into its bytes, keeping their storage, inline or on the heap.
    pub fn into_bytes(self) -> SboVec<u8, N> {
        self.bytes
    }

    /// Converts into a `String`. Inline bytes are moved into a new allocation.
    pub fn into_string(self) -> String {
        // SAFETY: `bytes` is always valid UTF-8.
        unsafe { String::from_utf8_unchecked(self.bytes.into_vec()) }
    }
}

/// The iterator of [`SboString::drain`]: it returns the `char`s of the drained range and removes
/// the range when it is dropped.
pub struct Drain<'a, const N: usize = 23> {
    string: &'a mut SboString<N>,
    /// The range to remove.
    start: usize,
    end: usize,
    /// `front..back` holds the `char`s not returned yet.
    front: usize,
    back: usize,
}

impl<const N: usize> Drain<'_, N> {
    /// The `char`s not returned yet.
    pub fn as_str(&self) -> &str {
        &self.string[self.front..self.back]
    }
}

impl<const N: usize> fmt::Debug for Drain<'_, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Drain").field(&self.as_str()).finish()
    }
}

impl<const N: usize> Iterator for Drain<'_, N> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        let ch = self.as_str().chars().next()?;
        self.front += ch.len_utf8();
        Some(ch)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let bytes = self.back - self.front;
        (bytes.div_ceil(4), Some(bytes))
    }
}

impl<const N: usize> DoubleEndedIterator for Drain<'_, N> {
    fn next_back(&mut self) -> Option<char> {
        let ch = self.as_str().chars().next_back()?;
        self.back -= ch.len_utf8();
        Some(ch)
    }
}

impl<const N: usize> FusedIterator for Drain<'_, N> {}

impl<const N: usize> Drop for Drain<'_, N> {
    fn drop(&mut self) {
        self.string.bytes.drain(self.start..self.end);
    }
}

/// The error of [`SboString::from_utf8`]: the bytes are not valid UTF-8. It gives them back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FromUtf8Error<const N: usize = 23> {
    bytes: SboVec<u8, N>,
    error: Utf8Error,
}

impl<const N: usize> FromUtf8Error<N> {
    /// The bytes that were not valid UTF-8.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Converts into the bytes that were not valid UTF-8.
    pub fn into_bytes(self) -> SboVec<u8, N> {
        self.bytes
    }

    /// Where and why the bytes are not valid UTF-8.
    pub fn utf8_error(&self) -> Utf8Error {
        self.error
    }
}

impl<const N: usize> fmt::Display for FromUtf8Error<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.error, f)
    }
}

impl<const N: usize> Error for FromUtf8Error<N> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.error)
    }
}

impl<const N: usize> Deref for SboString<N> {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl<const N: usize> DerefMut for SboString<N> {
    fn deref_mut(&mut self) -> &mut str {
        self.as_mut_str()
    }
}

impl<const N: usize> AsRef<str> for SboString<N> {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl<const N: usize> AsMut<str> for SboString<N> {
    fn as_mut(&mut self) -> &mut str {
        self.as_mut_str()
    }
}

impl<const N: usize> AsRef<[u8]> for SboString<N> {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl<const N: usize> Borrow<str> for SboString<N> {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl<const N: usize> BorrowMut<str> for SboString<N> {
    fn borrow_mut(&mut self) -> &mut str {
        self.as_mut_str()
    }
}

impl<const N: usize> fmt::Debug for SboString<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl<const N: usize> fmt::Display for SboString<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.as_str(), f)
    }
}

impl<const N: usize> fmt::Write for SboString<N> {
    fn write_str(&mut self, string: &str) -> fmt::Result {
        self.push_str(string);
        Ok(())
    }

    fn write_char(&mut self, ch: char) -> fmt::Result {
        self.push(ch);
        Ok(())
    }
}

impl<const N: usize> From<&str> for SboString<N> {
    fn from(string: &str) -> Self {
        let mut result = Self::with_capacity(string.len());
        result.push_str(string);
        result
    }
}

impl<const N: usize> From<&String> for SboString<N> {
    fn from(string: &String) -> Self {
        Self::from(string.as_str())
    }
}

impl<const N: usize> From<&mut str> for SboString<N> {
    fn from(string: &mut str) -> Self {
        Self::from(&*string)
    }
}

impl<const N: usize> From<char> for SboString<N> {
    fn from(ch: char) -> Self {
        Self::from(&*ch.encode_utf8(&mut [0; 4]))
    }
}

impl<const N: usize> From<String> for SboString<N> {
    /// Takes over the `String` and its allocation, so the result is spilled even if it is
    /// short.
    fn from(string: String) -> Self {
        Self {
            bytes: SboVec::from(string.into_bytes()),
        }
    }
}

impl<const N: usize> From<Box<str>> for SboString<N> {
    /// Takes over the allocation, so the result is spilled even if it is short.
    fn from(string: Box<str>) -> Self {
        Self::from(String::from(string))
    }
}

impl<const N: usize> From<Cow<'_, str>> for SboString<N> {
    /// Takes over the allocation of an owned `Cow`, so the result is spilled even if it is
    /// short.
    fn from(string: Cow<'_, str>) -> Self {
        match string {
            Cow::Borrowed(string) => Self::from(string),
            Cow::Owned(string) => Self::from(string),
        }
    }
}

impl<const N: usize> FromStr for SboString<N> {
    type Err = Infallible;

    fn from_str(string: &str) -> Result<Self, Infallible> {
        Ok(Self::from(string))
    }
}

impl<const N: usize> From<SboString<N>> for String {
    fn from(string: SboString<N>) -> Self {
        string.into_string()
    }
}

impl<const N: usize> Add<&str> for SboString<N> {
    type Output = Self;

    /// Appends `other`, like [`push_str`](SboString::push_str).
    fn add(mut self, other: &str) -> Self {
        self.push_str(other);
        self
    }
}

impl<const N: usize> AddAssign<&str> for SboString<N> {
    /// Appends `other`, like [`push_str`](SboString::push_str).
    fn add_assign(&mut self, other: &str) {
        self.push_str(other);
    }
}

impl<const N: usize> Extend<char> for SboString<N> {
    fn extend<I: IntoIterator<Item = char>>(&mut self, iter: I) {
        let iter = iter.into_iter();
        self.reserve(iter.size_hint().0);
        for ch in iter {
            self.push(ch);
        }
    }
}

impl<'a, const N: usize> Extend<&'a str> for SboString<N> {
    fn extend<I: IntoIterator<Item = &'a str>>(&mut self, iter: I) {
        for string in iter {
            self.push_str(string);
        }
    }
}

impl<const N: usize> FromIterator<char> for SboString<N> {
    fn from_iter<I: IntoIterator<Item = char>>(iter: I) -> Self {
        let mut string = Self::new();
        string.extend(iter);
        string
    }
}

impl<'a, const N: usize> FromIterator<&'a str> for SboString<N> {
    fn from_iter<I: IntoIterator<Item = &'a str>>(iter: I) -> Self {
        let mut string = Self::new();
        string.extend(iter);
        string
    }
}

impl<const N: usize, const M: usize> PartialEq<SboString<M>> for SboString<N> {
    fn eq(&self, other: &SboString<M>) -> bool {
        self.as_str() == other.as_str()
    }
}

impl<const N: usize> PartialEq<str> for SboString<N> {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl<const N: usize> PartialEq<&str> for SboString<N> {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl<const N: usize> PartialEq<String> for SboString<N> {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other
    }
}

impl<const N: usize> PartialEq<SboString<N>> for str {
    fn eq(&self, other: &SboString<N>) -> bool {
        self == other.as_str()
    }
}

impl<const N: usize> PartialEq<SboString<N>> for &str {
    fn eq(&self, other: &SboString<N>) -> bool {
        *self == other.as_str()
    }
}

impl<const N: usize> PartialEq<SboString<N>> for String {
    fn eq(&self, other: &SboString<N>) -> bool {
        self == other.as_str()
    }
}

impl<const N: usize> Eq for SboString<N> {}

impl<const N: usize> PartialOrd for SboString<N> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<const N: usize> Ord for SboString<N> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl<const N: usize> Hash for SboString<N> {
    /// Hashes like the `str`, as `Borrow<str>` requires.
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        fmt::Write,
        panic::{AssertUnwindSafe, catch_unwind},
    };

    use super::*;

    #[test]
    fn new_is_empty_and_inline() {
        let string = SboString::<4>::new();

        assert!(string.is_empty());
        assert_eq!(string.capacity(), 4);
        assert!(!string.spilled());
        assert_eq!(string, "");
    }

    #[test]
    fn push_str_stays_inline_up_to_n_bytes_then_spills() {
        let mut string = SboString::<4>::new();
        string.push_str("ab");
        string.push('é');
        assert!(!string.spilled());
        assert_eq!(string.len(), 4);

        string.push('x');
        assert!(string.spilled());
        assert_eq!(string, "abéx");
    }

    #[test]
    fn with_capacity_above_n_spills() {
        assert!(!SboString::<4>::with_capacity(4).spilled());
        assert!(SboString::<4>::with_capacity(5).spilled());
    }

    #[test]
    fn pop_returns_whole_chars() {
        let mut string = SboString::<8>::from("aé😀");

        assert_eq!(string.pop(), Some('😀'));
        assert_eq!(string.pop(), Some('é'));
        assert_eq!(string.pop(), Some('a'));
        assert_eq!(string.pop(), None);
    }

    #[test]
    fn truncate_and_clear() {
        let mut string = SboString::<8>::from("aéb");
        string.truncate(10);
        assert_eq!(string, "aéb");

        string.truncate(3);
        assert_eq!(string, "aé");

        string.clear();
        assert!(string.is_empty());
    }

    #[test]
    #[should_panic(expected = "char boundary")]
    fn truncate_inside_a_char_panics() {
        SboString::<8>::from("é").truncate(1);
    }

    #[test]
    fn insert_and_insert_str() {
        let mut string = SboString::<4>::from("ac");
        string.insert(1, 'b');
        string.insert(0, 'é');
        string.insert_str(string.len(), "de");

        assert!(string.spilled());
        assert_eq!(string, "éabcde");
    }

    #[test]
    #[should_panic(expected = "char boundary")]
    fn insert_inside_a_char_panics() {
        SboString::<8>::from("é").insert(1, 'x');
    }

    #[test]
    #[should_panic(expected = "char boundary")]
    fn insert_after_the_end_panics() {
        SboString::<8>::from("a").insert(2, 'x');
    }

    #[test]
    fn remove_returns_the_char() {
        let mut string = SboString::<8>::from("aéb");

        assert_eq!(string.remove(1), 'é');
        assert_eq!(string, "ab");
        assert_eq!(string.remove(1), 'b');
        assert_eq!(string, "a");
    }

    #[test]
    #[should_panic(expected = "end of a string")]
    fn remove_at_the_end_panics() {
        SboString::<8>::from("a").remove(1);
    }

    #[test]
    fn retain_keeps_matching_chars_in_order() {
        let mut inline = SboString::<16>::from("aéb😀cd");
        inline.retain(|ch| ch != 'é' && ch != 'c');
        assert_eq!(inline, "ab😀d");

        let mut spilled = SboString::<2>::from("aéb😀cd");
        spilled.retain(|ch| !ch.is_ascii());
        assert_eq!(spilled, "é😀");
    }

    #[test]
    fn retain_keeps_valid_utf8_if_keep_panics() {
        let mut string = SboString::<16>::from("aébé😀");
        let mut visited = 0;

        let result = catch_unwind(AssertUnwindSafe(|| {
            string.retain(|ch| {
                visited += 1;
                assert!(visited < 4, "keep panicked");
                ch != 'é'
            })
        }));

        assert!(result.is_err());
        // "a" and "b" kept, the panic on the second 'é' leaves it and the rest unvisited
        assert_eq!(string, "abé😀");
    }

    #[test]
    fn drain_returns_the_chars_and_removes_the_range() {
        let mut string = SboString::<4>::from("aébé😀c");
        assert!(string.spilled());

        let drained: String = string.drain(1..10).collect();
        assert_eq!(drained, "ébé😀");
        assert_eq!(string, "ac");
    }

    #[test]
    fn drain_from_both_ends() {
        let mut string = SboString::<16>::from("aé😀b");
        let mut drain = string.drain(..);

        assert_eq!(drain.size_hint(), (2, Some(8)));
        assert_eq!(drain.next_back(), Some('b'));
        assert_eq!(drain.next(), Some('a'));
        assert_eq!(drain.as_str(), "é😀");
        assert_eq!(format!("{drain:?}"), r#"Drain("é😀")"#);
        assert_eq!(drain.next_back(), Some('😀'));
        assert_eq!(drain.next(), Some('é'));
        assert_eq!(drain.next(), None);
        assert_eq!(drain.next_back(), None);
        drop(drain);

        assert!(string.is_empty());
    }

    #[test]
    fn drain_removes_unreturned_chars_when_dropped() {
        let mut string = SboString::<16>::from("abcdef");
        let mut drain = string.drain(1..=3);
        assert_eq!(drain.next(), Some('b'));
        drop(drain);

        assert_eq!(string, "aef");
    }

    #[test]
    fn leaked_drain_leaves_the_string_unchanged() {
        let mut string = SboString::<16>::from("abc");
        std::mem::forget(string.drain(1..));

        assert_eq!(string, "abc");
    }

    #[test]
    #[should_panic(expected = "char boundary")]
    fn drain_inside_a_char_panics() {
        SboString::<8>::from("aé").drain(2..);
    }

    #[test]
    #[should_panic(expected = "out of range")]
    fn drain_after_the_end_panics() {
        SboString::<8>::from("a").drain(..2);
    }

    #[test]
    fn replace_range_with_shorter_longer_and_empty() {
        let mut string = SboString::<8>::from("aébc");
        string.replace_range(1..3, "x");
        assert_eq!(string, "axbc");

        string.replace_range(2.., "😀😀");
        assert!(string.spilled());
        assert_eq!(string, "ax😀😀");

        string.replace_range(..2, "");
        assert_eq!(string, "😀😀");

        string.replace_range(4..4, "é");
        assert_eq!(string, "😀é😀");
    }

    #[test]
    #[should_panic(expected = "char boundary")]
    fn replace_range_inside_a_char_panics() {
        SboString::<8>::from("é").replace_range(..1, "x");
    }

    #[test]
    fn split_off_returns_the_tail() {
        let mut string = SboString::<4>::from("abécd");
        assert!(string.spilled());

        let tail = string.split_off(2);
        assert_eq!(string, "ab");
        assert_eq!(tail, "écd");
        assert!(!tail.spilled());
    }

    #[test]
    #[should_panic(expected = "char boundary")]
    fn split_off_inside_a_char_panics() {
        SboString::<8>::from("é").split_off(1);
    }

    #[test]
    fn conversions_with_string() {
        let from_string = SboString::<16>::from("short".to_string());
        assert!(from_string.spilled());
        assert_eq!(from_string, "short");

        assert_eq!(SboString::<4>::from("inline").into_string(), "inline");
        assert_eq!(String::from(SboString::<16>::from('é')), "é");
    }

    #[test]
    fn string_types_convert_into_the_default_size() {
        let from_str: SboString = "text".into();
        let from_string: SboString = String::from("text").into();
        let from_string_ref: SboString = (&String::from("text")).into();
        let from_mut_str: SboString = String::from("text").as_mut_str().into();
        let from_box: SboString = Box::<str>::from("text").into();
        let from_borrowed_cow: SboString = Cow::Borrowed("text").into();
        let from_owned_cow: SboString = Cow::<str>::Owned("text".to_string()).into();
        let parsed: SboString = "text".parse().unwrap();

        for string in [
            &from_str,
            &from_string,
            &from_string_ref,
            &from_mut_str,
            &from_box,
            &from_borrowed_cow,
            &from_owned_cow,
            &parsed,
        ] {
            assert_eq!(string, "text");
        }
        assert!(!from_str.spilled());
        assert!(!from_borrowed_cow.spilled());
        assert!(from_owned_cow.spilled());
        assert_eq!(from_str.capacity(), 23);
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn default_size_is_32_bytes_on_64_bit() {
        assert_eq!(size_of::<SboString>(), 32);
        assert_eq!(size_of::<SboString<24>>(), 40);
    }

    #[test]
    fn from_utf8_keeps_the_storage() {
        let inline = SboString::<4>::from_utf8(SboVec::from_iter(*b"ab")).unwrap();
        assert_eq!(inline, "ab");
        assert!(!inline.spilled());

        let spilled = SboString::<4>::from_utf8(SboVec::from(b"ab".to_vec())).unwrap();
        assert_eq!(spilled, "ab");
        assert!(spilled.spilled());
    }

    #[test]
    fn from_utf8_error_gives_the_bytes_back() {
        let bytes = SboVec::<u8, 8>::from_iter([b'a', 0xc3, b'b']);
        let error = SboString::from_utf8(bytes.clone()).unwrap_err();

        assert_eq!(error.as_bytes(), &bytes[..]);
        assert_eq!(error.utf8_error().valid_up_to(), 1);
        assert_eq!(error.to_string(), error.utf8_error().to_string());
        assert!(error.source().is_some());
        assert_eq!(error.into_bytes(), bytes);
    }

    #[test]
    fn from_utf8_unchecked_and_into_bytes() {
        let bytes = SboVec::<u8, 8>::from_iter("é".bytes());
        // SAFETY: the bytes come from a `str`.
        let string = unsafe { SboString::from_utf8_unchecked(bytes) };
        assert_eq!(string, "é");

        let bytes = string.into_bytes();
        assert!(!bytes.spilled());
        assert_eq!(bytes, "é".as_bytes());
    }

    #[test]
    fn add_and_add_assign_append() {
        let mut string = SboString::<4>::from("ab") + "cd";
        assert!(!string.spilled());

        string += "e";
        assert!(string.spilled());
        assert_eq!(string, "abcde");
    }

    #[test]
    fn collect_extend_and_write() {
        let mut string: SboString<4> = "ab".chars().collect();
        string.extend(["c", "d"]);
        string.extend(['e']);
        write!(string, "{}", 12).unwrap();

        assert_eq!(string, "abcde12");
        assert_eq!(["x", "y"].into_iter().collect::<SboString<4>>(), "xy");
    }

    #[test]
    fn deref_mut_changes_in_place() {
        let mut string = SboString::<8>::from("abc");
        string.make_ascii_uppercase();

        assert_eq!(string, "ABC");
    }

    #[test]
    fn compares_and_hashes_like_str() {
        let small = SboString::<2>::from("abc");
        let large = SboString::<8>::from("abc");

        assert_eq!(small, large);
        assert_eq!("abc", large);
        assert_eq!("abc".to_string(), large);
        let greater = SboString::<8>::from("abd");
        assert!(large < greater);
        assert_eq!(large.cmp(&greater), Ordering::Less);

        let set: HashSet<SboString<8>> = [large].into_iter().collect();
        assert!(set.contains("abc"));
    }

    #[test]
    fn formats_like_str() {
        let string = SboString::<8>::from("a\"b");

        assert_eq!(format!("{string}"), "a\"b");
        assert_eq!(format!("{string:?}"), "\"a\\\"b\"");
    }
}
