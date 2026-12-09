pub fn live() {
    let foo = 1;
}

#[cfg(target_os = "macos")]
pub fn mac() {
    let foo = 2;
}
