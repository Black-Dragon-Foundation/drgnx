//! A path or a file name as text, byte for byte (docs/develop/hub.md, "The Explorer's listing"). A JSON string holds
//! only Unicode, and a name on disk may hold any byte: what is UTF-8 is written as it is, and each byte that is not
//! part of UTF-8 as NUL and two upper-case hex digits. No name on disk holds a NUL, so no real name is read as such a
//! byte, and text that is used as a path without [`decode`] names nothing: the OS refuses a NUL.

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// NAME, a path or a part of one, as text.
pub fn encode(name: impl AsRef<OsStr>) -> String {
    let mut out = String::new();
    for chunk in name.as_ref().as_bytes().utf8_chunks() {
        out.push_str(chunk.valid());
        for &byte in chunk.invalid() {
            out.push('\0');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0xf)]));
        }
    }
    out
}

/// The byte that the two characters after a NUL write: only one that is never UTF-8 by itself (0x80 and above), so
/// no escape stands for a `/` or a NUL.
pub(crate) fn escaped(digits: &[u8]) -> Option<u8> {
    let digit = |d: u8| HEX.iter().position(|&h| h == d);
    let (high, low) = (digit(*digits.first()?)?, digit(*digits.get(1)?)?);
    u8::try_from(high * 16 + low).ok().filter(|b| *b >= 0x80)
}

/// The bytes that TEXT writes. A NUL that is no escape stays, and the OS refuses it.
pub fn decode(text: &str) -> OsString {
    let mut rest = text.as_bytes();
    let mut out = Vec::with_capacity(rest.len());
    while let Some((&first, after)) = rest.split_first() {
        match escaped(after).filter(|_| first == 0) {
            Some(byte) => {
                out.push(byte);
                rest = &after[2..];
            }
            None => {
                out.push(first);
                rest = after;
            }
        }
    }
    OsString::from_vec(out)
}

/// TEXT as it is shown: each byte that is not part of UTF-8 as U+FFFD.
pub fn shown(text: &str) -> Cow<'_, str> {
    if text.contains('\0') {
        Cow::Owned(decode(text).to_string_lossy().into_owned())
    } else {
        Cow::Borrowed(text)
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure.
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn a_name_that_is_not_utf8_keeps_its_bytes() {
        let name = OsStr::from_bytes(b"caf\xe9 \xc3\xa9");
        let text = encode(name);
        assert_eq!(text, "caf\u{0}E9 \u{e9}");
        assert_eq!(decode(&text), name);
        assert_eq!(shown(&text), "caf\u{FFFD} \u{e9}");
        // an escape of a byte that UTF-8 holds by itself is none
        assert_eq!(decode("a\u{0}2Fb"), OsStr::from_bytes(b"a\x002Fb"));
    }

    proptest! {
        /// Every name with no NUL, whatever its bytes, comes back as it was.
        #[test]
        fn any_name_comes_back(bytes in proptest::collection::vec(1u8..=255, 0..40)) {
            let name = OsString::from_vec(bytes);
            prop_assert_eq!(decode(&encode(&name)), name);
        }
    }
}
