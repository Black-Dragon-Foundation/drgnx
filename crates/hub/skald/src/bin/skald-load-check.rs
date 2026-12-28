//! `skald-load-check packs load-check LIB NAME MIN_ABI [FILE=PATH]…` and `… packs build NAME TREE SRC OUT`: the child
//! program of the tests (feature `test-support`), what `ratatoskr packs load-check` and `packs build` do in the shipped
//! commands ([`skald::job::load_check_main`], [`skald::job::build_main`]).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(2).collect();
    let answer = match args.first().map(String::as_str) {
        Some("load-check") => load_check(&args[1..]),
        Some("build") => build(&args[1..]),
        _ => None,
    };
    let Some((line, code)) = answer else {
        annall::err_line("usage: skald-load-check packs (load-check|build) …");
        return ExitCode::from(64);
    };
    annall::out_line(&line);
    ExitCode::from(code as u8)
}

fn load_check(args: &[String]) -> Option<(String, i32)> {
    let [lib, name, min_abi, files @ ..] = args else {
        return None;
    };
    let min_abi = min_abi.parse::<u32>().ok()?;
    let queries: Vec<(String, PathBuf)> = files
        .iter()
        .filter_map(|f| f.split_once('='))
        .map(|(file, path)| (file.to_owned(), PathBuf::from(path)))
        .collect();
    Some(
        saman::entry(|b| skald::job::load_check_main(b, Path::new(lib), name, min_abi, &queries))
            .unwrap_or_else(|e| (format!("load {e}"), 4)),
    )
}

fn build(args: &[String]) -> Option<(String, i32)> {
    let [name, tree, src, out] = args else {
        return None;
    };
    Some(
        saman::entry(|b| skald::job::build_main(b, name, Path::new(tree), src, Path::new(out)))
            .unwrap_or_else(|e| (format!("build {e}"), 2)),
    )
}
