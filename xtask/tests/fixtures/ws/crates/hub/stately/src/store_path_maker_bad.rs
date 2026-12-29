use crate::paths::Places as Where;
pub fn guessed(dir: &std::path::Path) -> Where {
    Where::at(dir)
}
pub fn written(dir: &std::path::Path) -> crate::paths::Places {
    crate::paths::Places::at(dir)
}
pub fn given(dir: Option<&std::path::Path>) -> Option<Where> {
    dir.map(Where::at)
}
#[cfg(test)]
fn in_a_test(dir: &std::path::Path) -> Where {
    Where::at(dir)
}
