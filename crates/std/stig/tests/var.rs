//! `stig::var`, `var_os` and `vars`: the one reader of the process environment (docs/develop/standards/paths.md).
//! The test process's own environment is the fixture: a test never changes it.

use std::ffi::OsString;

#[test]
fn a_set_variable_is_read_as_text_and_as_the_system_holds_it() {
    // PATH is set in every check and test environment
    let os = stig::var_os("PATH").expect("PATH is set");
    assert!(!os.is_empty());
    assert_eq!(stig::var("PATH").as_deref(), os.to_str());
}

#[test]
fn a_variable_that_is_not_set_is_none() {
    assert_eq!(stig::var("DRGNX_STIG_TEST_NO_SUCH_VARIABLE"), None);
    assert_eq!(stig::var_os("DRGNX_STIG_TEST_NO_SUCH_VARIABLE"), None);
}

#[test]
fn vars_lists_the_process_environment_and_agrees_with_var_os() {
    let all = stig::vars();
    assert!(!all.is_empty(), "the process has an environment");
    let path = all
        .iter()
        .find(|(k, _)| k == &OsString::from("PATH"))
        .expect("PATH is listed");
    assert_eq!(Some(path.1.clone()), stig::var_os("PATH"));
    for (k, v) in &all {
        if let Some(name) = k.to_str() {
            assert_eq!(stig::var_os(name).as_ref(), Some(v), "{name}");
        }
    }
}
