mod saman {
    pub struct Blocking;
}

mod eitri {
    pub fn replace_file(_path: &str, _bytes: &[u8]) {}

    pub mod fs {
        pub fn write(_b: &crate::saman::Blocking, _path: &str, _text: &str) {}
    }
}

pub fn active(b: &saman::Blocking) {
    eitri::fs::write(b, "a", "x");
    eitri::replace_file("a", b"x");
}

// code this target does not compile: only the calls that lack the token are sites
#[cfg(target_os = "macos")]
pub fn mac(b: &saman::Blocking, svc: &Service) {
    // a helper that takes no token yet
    eitri::replace_file("m", b"x");
    // the token given, on the same line or the next
    eitri::fs::write(b, "m", "x");
    eitri::fs::write(
        b,
        "a path long enough that rustfmt puts each argument of the call on a line of its own",
        "x",
    );
    draugr::run(b, spec());
    svc.call_sync(b, |_b, st| st.len());
    // an async form
    eitri::fs::write_async("m", "x");
    // no token: the sites
    eitri::fs::write("m", "x");
    draugr::run(spec());
    std::process::Command::new("true").output();
}
