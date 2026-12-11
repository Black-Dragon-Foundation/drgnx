use std::sync::MutexGuard;
pub struct Space {
    n: std::sync::Mutex<u8>,
}
impl Space {
    pub fn numbers(&self) -> MutexGuard<'_, u8> {
        saman::lock(&self.n)
    }
    pub fn lock(&self) -> MutexGuard<'_, u8> {
        saman::lock(&self.n)
    }
}
