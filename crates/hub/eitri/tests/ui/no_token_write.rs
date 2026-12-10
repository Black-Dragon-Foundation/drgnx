//! A write of the crate root called with no `&saman::Blocking` token does not compile: an async caller awaits the async
//! form.

fn main() {
    std::hint::black_box(eitri::replace_file(std::path::Path::new("/tmp/x"), b"x"));
}
