#[cfg(unix)]
pub fn a() {}

#[cfg(all(target_os = "macos", not(windows)))]
pub fn b() {}

#[cfg_attr(target_family = "unix", derive(Debug))]
pub struct C;

pub fn d() -> bool {
    cfg!(target_vendor = "apple")
}

#[cfg(feature = "x")]
pub fn not_an_os_condition() {}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    #[test]
    fn a_test_has_no_exception() {}
}

#[cfg(windows)]
mod picked_elsewhere;
