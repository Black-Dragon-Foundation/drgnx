pub fn seeds(b: &saman::Blocking, s: &Space) {
    let g = s.numbers();
    wait(b);
    drop(g);
}
pub fn reads_stdin(b: &saman::Blocking) {
    let input = std::io::stdin().lock();
    wait(b);
    drop(input);
}
pub fn ends_first(b: &saman::Blocking, s: &Space) {
    let g = s.numbers();
    drop(g);
    wait(b);
}
