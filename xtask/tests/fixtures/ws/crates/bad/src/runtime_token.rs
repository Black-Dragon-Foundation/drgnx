pub fn step(b: &saman::Blocking) -> u8 {
    saman::block_on_current(async { 1 })
}
pub fn other(_b: &saman::Blocking) -> u8 {
    saman::Executor::new(1).unwrap().block_on(async { 2 })
}
pub fn fine(b: &saman::Blocking) -> u8 {
    saman::apart(b, "fine", async { 3 }).unwrap()
}
pub fn no_token() -> u8 {
    saman::block_on_current(async { 4 })
}
