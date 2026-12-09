mod saman {
    pub struct Blocking;
}

mod eitri {
    pub mod fs {
        pub fn write(_b: &crate::saman::Blocking, _path: &str, _text: &str) -> Option<u8> {
            Some(1)
        }
    }
}

// the arguments go on on the next line, and rustfmt cannot lay the chain out again (the path is too long): the token
// put first must leave no blank at the end of the line
pub fn put(b: &saman::Blocking) -> u8 {
    eitri::fs::write(
        "a/path/that/is/long/enough/that/the/call/does/not/fit/on/one/line/of/one/hundred/columns/at/all.txt",
        "text",
    )
    .unwrap()
}
