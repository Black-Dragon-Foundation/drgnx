pub fn start(b: &saman::Blocking) {
    let _log = annall::init(b, annall::LogConfig::default());
}

pub fn quit() -> ! {
    std::process::exit(3)
}

pub fn through_a_name() -> ! {
    use std::process as p;
    p::exit(4)
}
