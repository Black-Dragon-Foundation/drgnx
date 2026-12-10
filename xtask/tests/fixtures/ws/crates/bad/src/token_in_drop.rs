use saman::entry as enter;
pub struct Entry;
impl Drop for Entry {
    fn drop(&mut self) {
        let _n = saman::entry(|_| 1);
    }
}
pub struct Made;
impl Drop for Made {
    fn drop(&mut self) {
        let _b = saman::Blocking::new();
        let _n = saman::block_on_current(async { 1 });
    }
}
pub struct Aliased;
impl Drop for Aliased {
    fn drop(&mut self) {
        let _n = enter(|_| 2);
    }
}
pub struct Cleans;
impl Drop for Cleans {
    fn drop(&mut self) {
        let _done = saman::unwinding(|b| clean(b));
    }
}
fn clean(_b: &saman::Blocking) {}
pub fn outside_a_drop() -> u8 {
    saman::entry(|_| 3).unwrap()
}
