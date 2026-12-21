//! The inline bytes of the types that keep a value of an erased type inside themselves.

use std::{cell::UnsafeCell, mem::MaybeUninit};

/// `N` bytes that hold one value of any type that fits, without recording the type.
///
/// The buffer never drops its value: whoever knows the type has to, through
/// [`as_mut_ptr`](Self::as_mut_ptr).
// The alignment is fixed, because it cannot depend on the value. The bytes are in a cell,
// because a value with interior mutability changes them through a shared reference.
#[repr(align(8))]
pub(crate) struct InlineBuffer<const N: usize>(UnsafeCell<[MaybeUninit<u8>; N]>);

impl<const N: usize> InlineBuffer<N> {
    /// Whether a `T` can be stored: it takes at most `N` bytes and needs an alignment of at
    /// most 8 bytes.
    pub(crate) const fn fits<T>() -> bool {
        size_of::<T>() <= N && align_of::<T>() <= align_of::<Self>()
    }

    /// Returns a buffer that holds `value`, or gives `value` back if it does not
    /// [fit](Self::fits).
    pub(crate) fn try_new<T>(value: T) -> Result<Self, T> {
        if !Self::fits::<T>() {
            return Err(value);
        }
        let mut buffer = Self(UnsafeCell::new([MaybeUninit::uninit(); N]));
        // SAFETY: the buffer is large enough and aligned for a `T`, as just checked.
        unsafe { buffer.as_mut_ptr().cast::<T>().write(value) };

        Ok(buffer)
    }

    /// The address of the value, for shared access to it. It is aligned for every type that
    /// [fits](Self::fits).
    pub(crate) fn as_ptr(&self) -> *const u8 {
        self.0.get().cast_const().cast()
    }

    /// The address of the value, for exclusive access to it. It is aligned for every type
    /// that [fits](Self::fits).
    pub(crate) fn as_mut_ptr(&mut self) -> *mut u8 {
        self.0.get_mut().as_mut_ptr().cast()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Buffer = InlineBuffer<16>;

    #[repr(align(16))]
    #[derive(Debug, PartialEq)]
    struct OverAligned(u64);

    #[test]
    fn fits_up_to_the_size_and_alignment_of_the_buffer() {
        assert!(Buffer::fits::<()>());
        assert!(Buffer::fits::<u64>());
        assert!(Buffer::fits::<[u8; 16]>());
        assert!(!Buffer::fits::<[u8; 17]>());
        assert!(!Buffer::fits::<OverAligned>());

        // the bytes that pad the buffer to its alignment do not count
        assert!(InlineBuffer::<12>::fits::<[u8; 12]>());
        assert!(!InlineBuffer::<12>::fits::<[u8; 13]>());
    }

    #[test]
    fn holds_a_value_that_fits() {
        let Ok(mut buffer) = InlineBuffer::<32>::try_new("text".to_string()) else {
            panic!("a String fits in 32 bytes");
        };
        // moves the buffer
        let mut buffers = vec![buffer];
        buffer = buffers.pop().unwrap();

        // SAFETY: the buffer holds a `String`.
        assert_eq!(unsafe { &*buffer.as_ptr().cast::<String>() }, "text");
        // SAFETY: the buffer holds a `String`, which is not used through the buffer again.
        let text = unsafe { buffer.as_mut_ptr().cast::<String>().read() };
        assert_eq!(text, "text");
    }

    #[test]
    fn gives_back_a_value_that_does_not_fit() {
        assert_eq!(Buffer::try_new([7u8; 17]).err(), Some([7u8; 17]));
        assert_eq!(Buffer::try_new(OverAligned(7)).err(), Some(OverAligned(7)));
        assert_eq!(
            InlineBuffer::<8>::try_new("text".to_string()).err(),
            Some("text".to_string())
        );
    }
}
