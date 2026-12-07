//! Bytes held exactly: a file that is not UTF-8 is a document with one char for each byte (U+0000 to U+00FF).

/// The chars of a document held as bytes.
pub(crate) fn chars_of_bytes(bytes: &[u8]) -> Vec<char> {
    bytes.iter().map(|&b| char::from(b)).collect()
}

/// The chars of a file's text, or none when the file is not UTF-8.
pub(crate) fn chars_of_text(bytes: &[u8]) -> Option<Vec<char>> {
    std::str::from_utf8(bytes).ok().map(|s| s.chars().collect())
}
