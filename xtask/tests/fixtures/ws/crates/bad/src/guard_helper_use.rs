pub fn seeds(b: &saman::Blocking, s: &Space) {
    let g = s.numbers();
    wait(b);
    drop(g);
}
pub fn ends_first(b: &saman::Blocking, s: &Space) {
    let g = s.numbers();
    drop(g);
    wait(b);
}
