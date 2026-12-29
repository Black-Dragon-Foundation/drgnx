//! The memory of a server: what it needs, its limit, and the scope that enforces the limit (docs/develop/hub.md,
//! "Language servers").

use std::ffi::OsString;
use std::path::PathBuf;

/// What a server needs, in MiB: the user's word, else the peak that this hub saw since it started, else the pack's word,
/// else a quarter of the RAM.
pub fn need(user: Option<u64>, seen: Option<u64>, pack: Option<u64>, ram: u64) -> u64 {
    user.or(seen).or(pack).unwrap_or(ram / 4)
}

/// The hard limit of a server that needs NEED: a fifth more, and at most two fifths of the RAM.
pub fn limit(need: u64, ram: u64) -> u64 {
    (need + need / 5).min(ram * 2 / 5)
}

/// The program that runs SPEC in a scope of its own, UNIT, which the kernel holds at LIMIT MiB with no swap. The scope's
/// program is SPEC's process itself, so its group, its streams and its descriptors stay.
pub fn scoped(mut spec: draugr::Spec, runner: PathBuf, unit: &str, limit: u64) -> draugr::Spec {
    let mut args: Vec<OsString> = [
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        "--unit",
        unit,
        "-p",
    ]
    .iter()
    .map(Into::into)
    .collect();
    args.push(format!("MemoryMax={limit}M").into());
    args.extend(["-p", "MemorySwapMax=0", "--"].map(OsString::from));
    args.push(spec.program.into_os_string());
    args.append(&mut spec.args);
    spec.program = runner;
    spec.args = args;
    spec
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_need_of_this_run_goes_over_the_need_of_the_pack() {
        assert_eq!(need(None, None, Some(1024), 32_000), 1024);
        assert_eq!(need(None, Some(3000), Some(1024), 32_000), 3000);
        assert_eq!(need(Some(500), Some(3000), Some(1024), 32_000), 500);
        assert_eq!(need(None, None, None, 32_000), 8000);
    }

    #[test]
    fn the_limit_is_a_fifth_more_and_at_most_two_fifths_of_the_ram() {
        assert_eq!(limit(1000, 32_000), 1200);
        assert_eq!(limit(30_000, 32_000), 12_800);
    }

    #[test]
    fn a_server_runs_in_a_scope_with_a_hard_limit_and_no_swap() {
        let spec = draugr::Spec {
            program: "/usr/bin/bwrap".into(),
            args: vec!["--ro-bind".into()],
            env: Vec::new(),
            cwd: None,
            stdin_null: false,
            pass_fds: Vec::new(),
            new_session: false,
        };
        let run = scoped(spec, "/usr/bin/systemd-run".into(), "drgnx-server-1", 1200);
        let args: Vec<_> = run.args.iter().map(|a| a.to_string_lossy()).collect();
        assert_eq!(
            args.join(" "),
            "--user --scope --quiet --collect --unit drgnx-server-1 -p MemoryMax=1200M -p MemorySwapMax=0 -- \
             /usr/bin/bwrap --ro-bind"
        );
        assert_eq!(run.program, PathBuf::from("/usr/bin/systemd-run"));
    }
}
