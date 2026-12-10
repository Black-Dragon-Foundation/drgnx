//! A remove of `eitri::fs` called with no `&saman::Blocking` token does not compile: an async caller awaits the async
//! form.

fn main() {
    std::hint::black_box(eitri::fs::remove_file(std::path::Path::new("/tmp/x")));
}
