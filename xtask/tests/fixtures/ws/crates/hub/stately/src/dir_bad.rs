pub fn bad(state: &std::path::Path) -> std::path::PathBuf {
    state.join("jobsdir")
}

pub fn fine(state: &std::path::Path) -> std::path::PathBuf {
    state.join("other")
}
