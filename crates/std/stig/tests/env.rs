//! `Env`: an environment as a value, read by name, never from this process unless asked.

use stig::{Env, Xdg};

#[test]
fn a_variable_is_read_by_name_and_an_unset_one_is_nothing() {
    let env = Env::new(&[("A", "x"), ("EMPTY", "")], 7);
    assert_eq!(env.get("A"), Some("x"));
    assert_eq!(env.get("EMPTY"), Some(""));
    assert_eq!(env.get("B"), None);
    assert_eq!(env.uid, 7);
}

#[test]
fn only_an_absolute_value_counts() {
    let env = Env::new(
        &[
            ("ABS", "/a/b"),
            ("REL", "a/b"),
            ("TILDE", "~/x"),
            ("EMPTY", ""),
        ],
        0,
    );
    assert_eq!(env.absolute("ABS"), Some("/a/b"));
    assert_eq!(env.absolute("REL"), None);
    assert_eq!(env.absolute("TILDE"), None);
    assert_eq!(env.absolute("EMPTY"), None);
    assert_eq!(env.absolute("NONE"), None);
}

#[test]
fn home_is_read_as_set_and_xdg_only_when_absolute() {
    let env = Env::new(
        &[
            ("HOME", "/h"),
            ("XDG_DATA_HOME", "/xd"),
            ("XDG_CONFIG_HOME", "rel"),
            ("XDG_RUNTIME_DIR", "/run/user/1"),
        ],
        0,
    );
    assert_eq!(env.home(), Some("/h"));
    assert_eq!(env.xdg(Xdg::Data), Some("/xd"));
    assert_eq!(env.xdg(Xdg::Config), None);
    assert_eq!(env.xdg(Xdg::State), None);
    assert_eq!(env.xdg(Xdg::Runtime), Some("/run/user/1"));
    assert_eq!(Env::default().home(), None);
}

#[test]
fn each_xdg_directory_names_its_own_variable() {
    assert_eq!(Xdg::Data.var(), "XDG_DATA_HOME");
    assert_eq!(Xdg::Config.var(), "XDG_CONFIG_HOME");
    assert_eq!(Xdg::State.var(), "XDG_STATE_HOME");
    assert_eq!(Xdg::Cache.var(), "XDG_CACHE_HOME");
    assert_eq!(Xdg::Runtime.var(), "XDG_RUNTIME_DIR");
}

/// [D] A login without a PAM session (Tailscale's SSH) gives no runtime folder and no bus: the user's systemd ones fill
/// in where they exist, and what is set stays.
#[test]
fn a_login_without_a_session_gets_the_users_systemd_runtime_and_bus() {
    let there = |p: &std::path::Path| p.starts_with("/run/user/1000") || p.starts_with("/x");
    let bare = Env::new(&[("HOME", "/h")], 1000);
    assert_eq!(
        bare.user_session(there),
        vec![
            ("XDG_RUNTIME_DIR", "/run/user/1000".to_string()),
            (
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/run/user/1000/bus".to_string()
            ),
        ]
    );
    // the runtime folder set: the bus is looked for there, and the folder is kept
    let rt = Env::new(&[("XDG_RUNTIME_DIR", "/x")], 1000);
    assert_eq!(
        rt.user_session(there),
        vec![("DBUS_SESSION_BUS_ADDRESS", "unix:path=/x/bus".to_string())]
    );
    let both = Env::new(
        &[("XDG_RUNTIME_DIR", "/x"), ("DBUS_SESSION_BUS_ADDRESS", "b")],
        1000,
    );
    assert!(both.user_session(there).is_empty());
    // another uid's folder isn't there: nothing is made up
    assert!(Env::new(&[], 1001).user_session(there).is_empty());
}

#[test]
fn the_process_environment_carries_this_process_uid() {
    let env = Env::process();
    assert_eq!(env.uid, rustix::process::geteuid().as_raw());
    assert!(!env.vars.is_empty());
}
