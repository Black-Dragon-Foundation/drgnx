//! A status call of the crate root called with no `&saman::Blocking` token does not compile: an async caller awaits the
//! async form.

fn main() {
    std::hint::black_box(eitri::tree_blocks(std::path::Path::new("/tmp"), &|| false));
}
