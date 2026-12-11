//! A file read inside a store's `read` closure needs the `&saman::Blocking` token, and the closure cannot hold it: the
//! token is not `Send`, and the closure must outlive the call. The read goes before the store read.

fn reads(store: &urdr::Handle, b: &saman::Blocking) {
    drop(store.read(move |_c| {
        std::hint::black_box(eitri::read_string(
            b,
            std::path::Path::new("/etc/hostname"),
            64,
        ));
        Ok(())
    }));
}

fn main() {}
