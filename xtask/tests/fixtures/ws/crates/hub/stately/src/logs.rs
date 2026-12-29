pub fn file(given: &std::path::Path) -> std::path::PathBuf {
    given.join("logs.db")
}
pub fn folder(hub: &std::path::Path) -> std::path::PathBuf {
    hub.join("logs")
}
