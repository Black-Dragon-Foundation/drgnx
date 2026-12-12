//! `skald-load-check packs load-check LIB NAME MIN_ABI [FILE=PATH]…`: the check program of the tests (feature
//! `test-support`), what `ratatoskr packs load-check` does in the shipped commands ([`skald::job::load_check_main`]).

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(3).collect();
    let [lib, name, min_abi, files @ ..] = args.as_slice() else {
        annall::err_line("usage: skald-load-check packs load-check LIB NAME MIN_ABI [FILE=PATH]…");
        return ExitCode::from(64);
    };
    let Ok(min_abi) = min_abi.parse::<u32>() else {
        annall::err_line("MIN_ABI is a number");
        return ExitCode::from(64);
    };
    let queries: Vec<(String, PathBuf)> = files
        .iter()
        .filter_map(|f| f.split_once('='))
        .map(|(file, path)| (file.to_owned(), PathBuf::from(path)))
        .collect();
    let (line, code) = saman::entry(|b| {
        skald::job::load_check_main(b, std::path::Path::new(lib), name, min_abi, &queries)
    })
    .unwrap_or_else(|e| (format!("load {e}"), 4));
    annall::out_line(&line);
    ExitCode::from(code as u8)
}
