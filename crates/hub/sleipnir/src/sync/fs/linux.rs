//! Where Linux says what is mounted: `/proc/self/mountinfo`.

use super::{Mount, Roots, parse_mountinfo};

/// The mounts of this machine; none, and said once, when the file cannot be read.
pub(super) fn mounts(
    b: &saman::Blocking,
    rt: &Roots,
    _tool: &dyn Fn(&str, &[&str]) -> Option<String>,
) -> Vec<Mount> {
    // `/proc/self` is a link, which only the kernel-file reader follows
    match eitri::fs::read_sys_to_string(b, &rt.proc, rt.proc.join("self/mountinfo")) {
        Ok(text) => parse_mountinfo(&text),
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                annall::eline!(
                    "sleipnir: /proc/self/mountinfo: {e}: the runner's file systems are not read"
                );
            });
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::machine_readings;

    /// A real folder of this machine gives one reading, and a folder behind a link is read where it really is: a
    /// read-only root with `/home` as a link must not read as a read-only runner folder.
    #[test]
    fn a_real_folder_gives_one_reading_and_a_link_is_followed() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let got = machine_readings(b, &[d.path().to_path_buf()]);
            assert_eq!(got.len(), 1, "{got:?}");
            assert!(got[0].total > 0, "{got:?}");
            let link = d.path().join("link");
            eitri::fs::symlink(b, "/proc", &link).unwrap();
            let got = machine_readings(b, &[link]);
            let mounts: Vec<&str> = got.iter().map(|r| r.mount.as_str()).collect();
            assert_eq!(mounts, ["/proc"]);
        })
        .unwrap();
    }
}
