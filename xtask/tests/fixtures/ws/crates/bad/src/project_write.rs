//! A module that writes files of a project (`[project_writes]`): a write that does not compare is a finding.

use std::path::Path;

use eitri::replace_file;

pub fn save(b: &saman::Blocking, path: &Path) {
    let _kept = eitri::safe::write(b, path);
    let _a = eitri::replace_file(b, path, b"x");
    let _b = replace_file(b, path, b"x");
    let _c = eitri::fs::write(b, path, b"x");
}

#[cfg(test)]
mod tests {
    pub fn set_up(b: &saman::Blocking, path: &std::path::Path) {
        let _a = eitri::fs::write(b, path, b"x");
    }
}
