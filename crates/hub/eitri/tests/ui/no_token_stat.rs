//! A status call of the crate root called with no `&saman::Blocking` token does not compile: an async caller awaits the
//! async form.

use std::os::fd::AsFd;

fn main() {
    let root = std::fs::File::open("/").unwrap();
    std::hint::black_box(eitri::stat_in(root.as_fd(), std::path::Path::new("etc")));
}
