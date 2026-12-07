//! Bytes held exactly: a file that is not UTF-8 is a document with one char for each byte (U+0000 to U+00FF).

/// The chars of a document held as bytes.
pub(crate) fn chars_of_bytes(_bytes: &[u8]) -> Vec<char> {
    Vec::new()
}
