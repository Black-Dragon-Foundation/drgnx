//! A folder call of `eitri::fs` called with no `&saman::Blocking` token does not compile: an async caller awaits the
//! async form.

fn main() {
    std::hint::black_box(eitri::fs::create_dir_all(std::path::Path::new("/tmp/x")));
}
