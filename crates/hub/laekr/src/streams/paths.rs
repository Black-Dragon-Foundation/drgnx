//! The declared-path check (docs/develop/coordination.md, "Edit tools"): an agent's change to a file is allowed only when the
//! file is one its task's plan names.

use std::path::{Component, Path};

/// Whether `path` (relative to the stream's root) is named by one of the task's `declared` paths. A declared path is a
/// path or a glob in which `*` stands for any run of characters inside one name, and a path that ends in `/` names every
/// file below that folder. A declared path that is absolute, or that holds a `..`, names nothing.
pub fn allowed(declared: &[String], path: &Path) -> bool {
    if path.is_absolute()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return false;
    }
    let Some(path) = path.to_str() else {
        return false;
    };
    let names: Vec<&str> = path.split('/').collect();
    declared.iter().any(|d| names_path(d, &names))
}

/// Whether the declared path `d` names the file whose names are `file`.
fn names_path(d: &str, file: &[&str]) -> bool {
    if d.is_empty() || d.starts_with('/') || d.split('/').any(|n| n == "..") {
        return false;
    }
    let (folder, d) = match d.strip_suffix('/') {
        Some(rest) => (true, rest),
        None => (false, d),
    };
    let parts: Vec<&str> = d.split('/').collect();
    if folder {
        file.len() > parts.len() && parts.iter().zip(file).all(|(p, f)| glob(p, f))
    } else {
        file.len() == parts.len() && parts.iter().zip(file).all(|(p, f)| glob(p, f))
    }
}

/// Whether `name` matches `pat`, in which `*` stands for any run of characters.
fn glob(pat: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pat.chars().collect(), name.chars().collect());
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ni));
            pi += 1;
        } else if pi < p.len() && p[pi] == n[ni] {
            pi += 1;
            ni += 1;
        } else if let Some((sp, sn)) = star {
            pi = sp + 1;
            ni = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}
