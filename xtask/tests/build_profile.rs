//! test-pattern: pure (D): what the dev profile and the linker give a test program of the workspace, read from this
//! program itself (docs/develop/testing.md, "Debug information and the linker").
//!
//! - The workspace's own crates carry line tables only (`[profile.dev] debug = "line-tables-only"`): a backtrace still
//!   names the function, the file and the line.
//! - On x86_64 Linux (glibc), rustc links with its own LLD (`rust-lld`, the default since Rust 1.90): the linker writes
//!   its name into the `.comment` section.

/// [D] (the user, 2026-12-20: line tables only, "so a panic still shows file:line and backtraces still name functions
/// and lines") A backtrace taken in this file names this function, this file and the line of the capture. The panic
/// message's own `file:line` is the `Location` the compiler puts in the program, so it never depends on debug information;
/// the backtrace does.
#[test]
fn a_backtrace_names_its_function_file_and_line() {
    let (text, line) = capture_here();
    assert!(text.contains("capture_here"), "no function name:\n{text}");
    assert!(
        text.contains(&format!("build_profile.rs:{line}:")),
        "no build_profile.rs:{line}: in the backtrace:\n{text}"
    );
}

#[inline(never)]
fn capture_here() -> (String, u32) {
    let line = line!() + 1;
    let bt = std::backtrace::Backtrace::force_capture();
    (bt.to_string(), line)
}

/// [D] (the user, 2026-12-20: "use lld, we are already on the latest Rust") This test program was linked by LLD: its
/// `.comment` section holds `Linker: LLD`. Nothing in the workspace names a linker; this is rustc's default for the
/// target, and the `--compress-debug-sections=zlib` link argument of `.cargo/config.toml` goes to it.
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
#[test]
fn the_test_program_is_linked_by_lld() {
    saman::entry(|b| {
        let exe = std::env::current_exe().unwrap();
        let elf = eitri::fs::read_capped(b, &exe, 8 << 30).unwrap();
        let comment = section(&elf, ".comment").expect("a .comment section");
        let text = String::from_utf8_lossy(comment);
        assert!(
            text.contains("Linker: LLD"),
            "the linker named in .comment: {text:?}"
        );
    })
    .unwrap();
}

/// The bytes of the section NAME of the 64-bit little-endian ELF file ELF.
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn section<'a>(elf: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let u16_at = |at: usize| u16::from_le_bytes(elf[at..at + 2].try_into().unwrap()) as usize;
    let u32_at = |at: usize| u32::from_le_bytes(elf[at..at + 4].try_into().unwrap()) as usize;
    let u64_at = |at: usize| u64::from_le_bytes(elf[at..at + 8].try_into().unwrap()) as usize;
    assert_eq!(&elf[..4], b"\x7fELF", "not an ELF file");
    let (shoff, shentsize, shnum, shstrndx) =
        (u64_at(0x28), u16_at(0x3a), u16_at(0x3c), u16_at(0x3e));
    let header = |i: usize| shoff + i * shentsize;
    let strtab = u64_at(header(shstrndx) + 0x18);
    (0..shnum).find_map(|i| {
        let h = header(i);
        let at = strtab + u32_at(h);
        let end = at + elf[at..].iter().position(|&c| c == 0)?;
        (&elf[at..end] == name.as_bytes()).then(|| {
            let (off, size) = (u64_at(h + 0x18), u64_at(h + 0x20));
            &elf[off..off + size]
        })
    })
}
