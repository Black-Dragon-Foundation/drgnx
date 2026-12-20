#[cfg(not(feature = "a"))]
pub fn one() {}
#[cfg_attr(not(feature = "a"), allow(dead_code))]
pub fn two() {}
#[cfg(all(unix, not(feature = "a")))]
pub fn three() {}
pub fn four() -> bool {
    cfg!(any(windows, not(feature = "a")))
}
#[cfg(feature = "a")]
pub fn five() {}
#[cfg(not(unix))]
pub fn six() {}
#[cfg_attr(feature = "a", derive(Clone))]
pub struct Seven;
