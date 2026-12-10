//! A read of the crate root called with no `&saman::Blocking` token does not compile: an async caller awaits the async
//! form.

fn main() {
    std::hint::black_box(eitri::read_string(std::path::Path::new("/etc/hostname"), 64));
}
