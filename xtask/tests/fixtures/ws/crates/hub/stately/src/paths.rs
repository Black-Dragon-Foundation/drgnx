pub fn file(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("runtime.db")
}
pub fn folder(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("logs")
}
