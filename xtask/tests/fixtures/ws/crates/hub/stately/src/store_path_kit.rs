//! Test code as a whole: the parent declares it under `#[cfg(test)]`.
pub fn file(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("logs/logs.db")
}
