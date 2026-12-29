//! The account's one runner (docs/develop/sleipnir.md, "One runner for each account"): the images, the groups and the
//! memory that a runner works with are the account's, so two runners of one account would remove each other's images and
//! set each other's limits. A `serve` holds a lock in the account's own runtime folder for its life; the kernel ends it
//! with the process, so a crash leaves nothing. A `serve` of another runner folder does not start and does not wait.

use std::path::{Path, PathBuf};

/// The lock's name in the account's runtime folder.
pub const LOCK: &str = "drgnx-runner.lock";

/// The exit status of a `serve` that did not start since another runner has the account: a new start would end the same
/// way, so nothing starts it again by itself.
pub const TAKEN_RC: i32 = 3;

/// The lock file in DIR, the account's runtime folder; none where the OS has no such folder (DIR is none): no lock then.
/// A folder that is not there is an error: another place would be another lock, and two runners could each have one.
pub fn lock_in(b: &saman::Blocking, dir: Option<&Path>) -> villa::Result<Option<PathBuf>> {
    let Some(dir) = dir else {
        return Ok(None);
    };
    if !eitri::fs::is_dir(b, dir) {
        return Err(villa::Error::unavailable(format!(
            "this account has no runtime folder {}, where the lock of its one runner is: a login session makes it, and `loginctl enable-linger` keeps it",
            dir.display()
        )));
    }
    Ok(Some(dir.join(LOCK)))
}

/// Why runner NAME does not start: its account has the runner WHO (its folder, its hub, its process), and what to do.
pub fn taken_text(name: &str, who: &str) -> String {
    format!(
        "this account already has a drgnx runner ({who}), and an account has one: use another account for one of the two hubs, or end that runner, then run `drgnx runner resume {name}`"
    )
}

#[cfg(test)]
mod tests {
    //! test-pattern: [D] a temporary folder; no wait.
    use super::*;

    /// [D] The lock is never put in another place: without the account's runtime folder there is an error, which names the
    /// folder and says what makes it.
    #[test]
    fn an_account_without_a_runtime_folder_is_an_error_with_the_fix() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let none = d.path().join("none");
            let e = lock_in(b, Some(&none)).expect_err("no runtime folder");
            assert!(e.message().contains(&none.display().to_string()), "{e}");
            assert!(e.message().contains("loginctl enable-linger"), "{e}");
            assert_eq!(
                lock_in(b, Some(d.path())).unwrap(),
                Some(d.path().join(LOCK))
            );
            assert_eq!(lock_in(b, None).unwrap(), None, "an OS with no such folder");
        })
        .unwrap();
    }
}
