use std::os::unix::fs::MetadataExt;

pub fn size(p: &std::path::Path) -> u64 {
    std::fs::symlink_metadata(p)
        .map(|m| m.blocks() * 512)
        .unwrap_or(0)
}
