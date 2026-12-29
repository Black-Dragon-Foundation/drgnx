#[cfg(unix)]
pub fn in_a_platform_folder() -> bool {
    cfg!(target_os = "linux")
}
