//! `use_profile`: the command line's profile wins over `DRGNX_PROFILE`, and only before a folder is read. Its own test
//! binary: the folders are chosen once a process.

#[test]
fn the_profile_is_chosen_before_any_folder_is_read() {
    assert!(stig::use_profile("staging").is_err(), "not a profile");
    stig::use_profile("dev").unwrap();
    assert_eq!(stig::profile(), stig::Profile::Dev);
    assert!(stig::state().ends_with("drgnx/dev"));
    let again = stig::use_profile("test").unwrap_err();
    assert_eq!(again.kind(), villa::Kind::Conflict);
}
