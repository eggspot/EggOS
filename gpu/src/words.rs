//! Small steps that every driver takes with words.

/// The low and the high word of an address.
pub(crate) const fn halves(value: u64) -> [u32; 2] {
    [value as u32, (value >> 32) as u32]
}

/// Writes words into an entry of a table.
pub(crate) fn put(words: &[u32], entry: &mut [u8]) {
    for (to, word) in entry.chunks_exact_mut(4).zip(words) {
        to.copy_from_slice(&word.to_le_bytes());
    }
}
