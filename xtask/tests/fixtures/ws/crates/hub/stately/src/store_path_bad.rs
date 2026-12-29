pub fn paths(dir: &std::path::Path, exec: &std::path::Path) -> Vec<std::path::PathBuf> {
    [
        exec.with_file_name("logs.db"),
        dir.join("hub/logs/one.seg"),
        dir.join(&crate::names::RUNTIME_DB),
        exec.with_file_name(crate::schema::SCHEMA.file),
        dir.join(crate::names::OTHER),
        dir.join("logs-of-the-day"),
        dir.join("runtime.db.txt"),
    ]
    .into()
}
pub fn log(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join(("runtime.db-wal"))
}
