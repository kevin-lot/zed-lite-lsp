//! The conversion between `usize` and the `u32` offsets and ids of the index.

/// An offset or an id as the index keeps it. A value that does not fit names no place.
#[must_use]
pub fn to_u32(value: usize) -> u32 {
    return u32::try_from(value).unwrap_or(u32::MAX);
}

/// An offset or an id of the index, to read a text or a list.
/// A value that does not fit is outside of each text and each list.
#[must_use]
pub fn to_usize(value: u32) -> usize {
    return usize::try_from(value).unwrap_or(usize::MAX);
}
