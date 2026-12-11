use saman::lock as take;
pub fn waits(b: &saman::Blocking, m: &std::sync::Mutex<u8>) -> u8 {
    let g = saman::lock(m);
    wait(b);
    *g
}
pub fn asks(b: &saman::Blocking, m: &std::sync::Mutex<u8>, x: &X) {
    let g = take(m);
    x.ask(b);
    drop(g);
}
pub fn in_a_closure(m: &std::sync::Mutex<u8>) {
    saman::entry(|b| {
        let g = saman::lock(m);
        wait(b);
        drop(g);
    })
    .unwrap();
}
pub fn after_the_drop(b: &saman::Blocking, m: &std::sync::Mutex<u8>) {
    let g = saman::lock(m);
    drop(g);
    wait(b);
}
pub fn in_an_inner_block(b: &saman::Blocking, m: &std::sync::Mutex<u8>) {
    {
        let _g = saman::lock(m);
    }
    wait(b);
}
pub fn holds_no_token(m: &std::sync::Mutex<u8>) -> u8 {
    let g = saman::lock(m);
    plain(&g)
}
pub fn retakes(b: &saman::Blocking, m: &std::sync::Mutex<Vec<u8>>) {
    let mut g = saman::lock(m);
    while g.is_empty() {
        drop(g);
        wait(b);
        g = saman::lock(m);
    }
}
pub fn drops_in_a_branch(b: &saman::Blocking, m: &std::sync::Mutex<u8>, c: bool) {
    let g = saman::lock(m);
    if c {
        drop(g);
    }
    wait(b);
}
pub fn temporary(b: &saman::Blocking, m: &std::sync::Mutex<Vec<u8>>) {
    saman::lock(m).fill(b);
}
pub fn temporary_ends_first(b: &saman::Blocking, m: &std::sync::Mutex<Vec<u8>>) {
    let n = saman::lock(m).len();
    wait(b);
}
