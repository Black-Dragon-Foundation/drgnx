// this crate starts no log: its exit loses no line
pub fn quit() -> ! {
    std::process::exit(3)
}
