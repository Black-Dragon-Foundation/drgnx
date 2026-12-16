//! `cargo xtask crate-alone [-p PACKAGE]...`: every workspace crate type-checks alone.
//!
//! `cargo check --workspace` unifies features: a crate whose `test-hooks` feature forgets to turn on what its code or
//! tests need compiles there, because another crate turns it on. A single `-p` check (the laptop's light work, an agent's
//! loop) then fails. This task runs `cargo check --locked --all-targets --all-features -p CRATE` for each member alone
//! (or for the `-p` ones) and lists the crates that fail, each with its first compile errors. The fix is the crate's own
//! features and dev-dependencies, never a dependency on a crate that happens to turn the feature on.
//!
//! It costs one check per crate; run it on the desktop (a stage of its own: `xtask=crate-alone`), not in the gate.

use std::path::Path;
use std::process::ExitCode;

use annall::out_text;
use serde::Deserialize;
use stofn::proc::Command;

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
}

/// The arguments of the one-crate check.
fn check_args(package: &str) -> Vec<String> {
    [
        "check",
        "--locked",
        "--all-targets",
        "--all-features",
        "-p",
        package,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// The `-p` names of the command line, if there are any; an argument that is not `-p NAME` is an error.
fn selection(args: &[String]) -> villa::Result<Vec<String>> {
    let mut out = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match (a.as_str(), it.next()) {
            ("-p", Some(name)) => out.push(name.clone()),
            _ => {
                return Err(villa::Error::invalid(
                    "usage: cargo xtask crate-alone [-p PACKAGE]...",
                ));
            }
        }
    }
    Ok(out)
}

/// The report: each failed crate with the first lines of its errors, then the verdict.
fn report(total: usize, failed: &[(String, String)]) -> String {
    let mut s = String::new();
    for (name, errors) in failed {
        s.push_str(&format!(
            "crate-alone: {name} does not compile alone\n{errors}\n"
        ));
    }
    s.push_str(&format!(
        "crate-alone: {} of {total} crates compile alone\n",
        total - failed.len()
    ));
    s
}

/// The `error` lines of a compiler's output and the line after each (where), at most ten lines.
fn first_errors(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().collect();
    let mut out = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if l.starts_with("error") {
            out.push(*l);
            if let Some(next) = lines
                .get(i + 1)
                .filter(|n| n.trim_start().starts_with("-->"))
            {
                out.push(*next);
            }
        }
    }
    out.truncate(10);
    out.join("\n")
}

pub fn run(b: &saman::Blocking, args: Vec<String>) -> villa::Result<ExitCode> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut names = selection(&args)?;
    if names.is_empty() {
        let out = Command::new(&cargo)
            .args([
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--offline",
                "--manifest-path",
            ])
            .arg(root.join("Cargo.toml"))
            .output(b)
            .map_err(|e| villa::Error::io(format!("cargo metadata: {e}")))?;
        let meta: Metadata = serde_json::from_slice(&out.stdout)
            .map_err(|e| villa::Error::invalid(format!("cargo metadata: {e}")))?;
        names = meta.packages.into_iter().map(|p| p.name).collect();
        names.sort();
    }
    let mut failed = Vec::new();
    for name in &names {
        let run = Command::new(&cargo)
            .current_dir(&root)
            .args(check_args(name))
            .output(b)
            .map_err(|e| villa::Error::io(format!("cargo check -p {name}: {e}")))?;
        if !run.status.success() {
            failed.push((
                name.clone(),
                first_errors(&String::from_utf8_lossy(&run.stderr)),
            ));
        }
    }
    out_text(&report(names.len(), &failed));
    Ok(if failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// test-pattern: pure functions of the task, no cargo run
    #[test]
    fn one_crate_check_names_its_package_and_every_feature() {
        let a = check_args("einherjar");
        assert!(
            a.contains(&"--all-features".to_string()) && a.contains(&"--all-targets".to_string())
        );
        assert_eq!(
            a[a.len() - 2..],
            ["-p".to_string(), "einherjar".to_string()]
        );
    }

    #[test]
    fn selection_takes_only_package_flags() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            selection(&s(&["-p", "a", "-p", "b"])).unwrap(),
            s(&["a", "b"])
        );
        assert!(selection(&s(&["a"])).is_err());
        assert!(selection(&s(&["-p"])).is_err());
    }

    #[test]
    fn report_names_each_failed_crate_and_counts_the_rest() {
        let r = report(3, &[("kvedja".into(), "error[E0432]: x".into())]);
        assert!(r.contains("kvedja does not compile alone"), "{r}");
        assert!(r.contains("2 of 3 crates compile alone"), "{r}");
    }

    #[test]
    fn first_errors_keep_the_error_and_its_place() {
        let e = first_errors(
            "warning: w\nerror[E0425]: no f\n  --> a.rs:1:2\nerror: could not compile `x`\n",
        );
        assert_eq!(
            e,
            "error[E0425]: no f\n  --> a.rs:1:2\nerror: could not compile `x`"
        );
    }
}
