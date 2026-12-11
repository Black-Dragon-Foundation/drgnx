//! `gleipnir-trace CMD`: run CMD with `bash -c`, its opens offered to the supervisor at `$GLEIPNIR_TRACE_SOCK` first
//! (docs/develop/sandbox.md, "Seeing the files a shell step opens"). Inside the sandbox the same wrapper is the inner
//! helper started by this name ([`gleipnir::TRACE_INSIDE`]); this binary is the stand-alone form.

fn main() {
    saman::entry(|b| {
        std::process::exit(gleipnir::trace::wrapper_main(
            b,
            std::env::args_os().collect(),
        ));
    })
    .unwrap_or_else(|e| panic!("{e}"));
}
