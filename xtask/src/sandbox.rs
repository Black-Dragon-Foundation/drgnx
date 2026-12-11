//! `cargo xtask test-sandbox [NEXTEST ARGS…]`: the sentinel-HOME run (docs/develop/standards/test-harness.md).
//! `cargo nextest run` with HOME set to a fresh, empty, read-only directory and the XDG variables unset; it fails if
//! the tests fail or if anything was made in that directory. With no arguments it runs the clean crates' tests
//! (standards.toml); arguments replace that selection (`--workspace`, `-E …`).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use annall::out_text;
use stig::Xdg;
use stofn::proc::Command;

pub fn run(b: &saman::Blocking, args: Vec<String>) -> villa::Result<ExitCode> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let selection = if args.is_empty() {
        clean_selection(b, &root)?
    } else {
        args
    };
    let sentinel = root
        .join("target")
        .join(format!("sentinel-home-{}", std::process::id()));
    eitri::fs::create_dir_all(b, &sentinel).map_err(|e| path_err(&sentinel, e))?;
    set_mode(b, &sentinel, 0o555)?;

    // cargo and rustup keep finding their own homes: only the tests' HOME changes
    let home = std::env::var_os(stig::HOME_VAR)
        .map(PathBuf::from)
        .unwrap_or_default();
    let cargo_home =
        std::env::var_os("CARGO_HOME").map_or_else(|| home.join(".cargo"), PathBuf::from);
    let rustup_home =
        std::env::var_os("RUSTUP_HOME").map_or_else(|| home.join(".rustup"), PathBuf::from);
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.current_dir(&root)
        .args(["nextest", "run", "--no-fail-fast"])
        .args(&selection)
        .env(stig::HOME_VAR, &sentinel)
        .env("CARGO_HOME", cargo_home)
        .env("RUSTUP_HOME", rustup_home);
    for var in [
        Xdg::Config.var(),
        Xdg::State.var(),
        Xdg::Cache.var(),
        Xdg::Data.var(),
        Xdg::Runtime.var(),
        "DRGNX_PROFILE",
    ] {
        cmd.env_remove(var);
    }
    let run = cmd
        .output(b)
        .map_err(|e| villa::Error::io(format!("cargo nextest: {e}")))?;
    // the run's own words, after it (the child's streams are kept, not shared)
    out_text(&String::from_utf8_lossy(&run.stdout));
    annall::err_line(String::from_utf8_lossy(&run.stderr).trim_end());
    let status = run.status;

    set_mode(b, &sentinel, 0o755)?;
    let mut made = Vec::new();
    list(b, &sentinel, &mut made);
    let mut report = String::new();
    for p in &made {
        report.push_str(&format!(
            "test-sandbox: a test wrote under the sentinel HOME: {}\n",
            p.strip_prefix(&sentinel).unwrap_or(p).display()
        ));
    }
    let clean = made.is_empty();
    if clean {
        eitri::fs::remove_dir(b, &sentinel).map_err(|e| path_err(&sentinel, e))?;
    }
    report.push_str(&format!(
        "test-sandbox: tests {}, sentinel HOME {}\n",
        if status.success() { "passed" } else { "failed" },
        if clean { "untouched" } else { "written" }
    ));
    out_text(&report);
    Ok(if status.success() && clean {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

/// `-E 'package(a) | package(b) …'` over the crates standards.toml marks clean.
fn clean_selection(b: &saman::Blocking, root: &Path) -> villa::Result<Vec<String>> {
    let text = eitri::fs::read_to_string(b, root.join("standards.toml"))?;
    let t: toml::Table = text
        .parse()
        .map_err(|e| villa::Error::invalid(format!("standards.toml: {e}")))?;
    let clean: Vec<String> = t
        .get("crates")
        .and_then(|c| c.as_table())
        .map(|c| {
            c.iter()
                .filter(|(_, m)| m.get("clean").and_then(|v| v.as_bool()) == Some(true))
                .map(|(k, _)| format!("package({k})"))
                .collect()
        })
        .unwrap_or_default();
    if clean.is_empty() {
        return Err(villa::Error::invalid("standards.toml marks no crate clean"));
    }
    Ok(vec!["--workspace".into(), "-E".into(), clean.join(" | ")])
}

fn path_err(p: &Path, e: std::io::Error) -> villa::Error {
    villa::Error::from(e).with_detail(p.display().to_string())
}

fn set_mode(b: &saman::Blocking, p: &Path, mode: u32) -> villa::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    eitri::fs::set_permissions(b, p, std::fs::Permissions::from_mode(mode))
        .map_err(|e| path_err(p, e))
}

fn list(b: &saman::Blocking, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        out.push(p.clone());
        if eitri::fs::is_dir(b, &p) {
            list(b, &p, out);
        }
    }
}
