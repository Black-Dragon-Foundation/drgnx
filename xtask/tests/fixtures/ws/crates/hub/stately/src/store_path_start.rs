use crate::paths::Places;
pub fn start(dir: &std::path::Path) -> Places {
    Places::at(dir)
}
