/// A filter with no listener: the mode, an `ERRNO` answer and the plain allow answer.
pub fn plain() -> (u32, u32, u32) {
    (libc::SECCOMP_SET_MODE_FILTER, 0x0005_0001, 0x7fff_0000)
}
