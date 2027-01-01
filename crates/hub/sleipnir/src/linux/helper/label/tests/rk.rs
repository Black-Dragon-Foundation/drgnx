//! The label of the helper's socket: set just around the `bind`, reset after, and a refused write never stops the bind.

use std::path::Path;

use super::super::with_socket_label;

/// The label is in the attribute while F runs, and the attribute is empty after.
#[test]
fn the_label_is_set_while_the_socket_is_made_and_reset_after() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let attr = d.path().join("sockcreate");
        eitri::replace_file(b, &attr, b"").unwrap();
        let (seen, err) = with_socket_label(b, &attr, "system_u:system_r:container_t:s0", || {
            eitri::read_string(b, &attr, eitri::SMALL_FILE).unwrap()
        });
        assert_eq!(seen, "system_u:system_r:container_t:s0");
        assert!(err.is_none(), "{err:?}");
        // a newline is what clears the attribute (the kernel takes it as no label)
        assert_eq!(
            eitri::read_string(b, &attr, eitri::SMALL_FILE).unwrap(),
            "\n"
        );
    })
    .unwrap();
}

/// A machine without SELinux (no attribute file) still makes the socket: F runs, and the refusal is returned.
#[test]
fn a_refused_label_still_runs_the_bind_and_is_returned() {
    saman::entry(|b| {
        let (ran, err) = with_socket_label(b, Path::new("/nonexistent/sockcreate"), "x", || 7);
        assert_eq!(ran, 7);
        assert!(err.is_some());
    })
    .unwrap();
}
