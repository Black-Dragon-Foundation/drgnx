//! What a stage's listing of its units says when its command ended (`docs/develop/sleipnir.md`, "The units round trip"): the
//! list, a failure of the stage's own (the detail [`LISTING`]), or a failure of the runner, which could not run it.

use forseti::classify::LISTING;

/// The code of podman itself when it could not start the container.
const PODMAN_FAILED: i32 = 125;
/// The most lines of the command's error output that a failed listing keeps.
const LINES: usize = 19;

/// The listing of a units command that ended with CODE (none: a signal) and wrote OUT and ERR.
pub(super) fn listed(code: Option<i32>, out: &[u8], err: &[u8]) -> villa::Result<String> {
    if code == Some(0) {
        return Ok(String::from_utf8_lossy(out).into_owned());
    }
    let err = String::from_utf8_lossy(err);
    let lines: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(LINES)..].join("\n");
    match code {
        Some(c) if c != PODMAN_FAILED => {
            Err(villa::Error::invalid(format!("exit {c}\n{tail}")).with_detail(LISTING))
        }
        Some(c) => Err(villa::Error::unavailable(format!(
            "the container of the units command did not start (exit {c}): {tail}"
        ))),
        None => Err(villa::Error::unavailable(format!(
            "a signal ended the units command: {tail}"
        ))),
    }
}

/// LISTED, the answer of the platform, for a stage that has a listing command: a list that names no unit is a failure of the
/// stage too, because an empty set is no evidence.
pub(super) fn some_unit(listed: villa::Result<String>) -> villa::Result<String> {
    match listed {
        Ok(text) if text.trim().is_empty() => {
            Err(villa::Error::invalid("it named no unit").with_detail(LISTING))
        }
        listed => listed,
    }
}

/// The lines of the red that E, a failure of the stage's listing, ends the attempt with; none: E is the runner's.
pub(super) fn red_lines(e: &villa::Error) -> Option<Vec<String>> {
    (e.detail() == Some(LISTING)).then(|| {
        format!("{LISTING}: {}", e.message())
            .lines()
            .map(str::to_string)
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure: a command that ran and failed is the stage's failure with its last words; podman that could not start the
    // container, and a signal, are the runner's
    #[test]
    fn a_listing_that_ran_and_failed_is_the_stages_fault_only() {
        assert_eq!(listed(Some(0), b"a a\n", b"warn").unwrap(), "a a\n");
        let e = listed(Some(101), b"", b"\nerror: no `Cargo.toml`\n").unwrap_err();
        assert_eq!(
            red_lines(&e).unwrap(),
            ["listing failed: exit 101", "error: no `Cargo.toml`"]
        );
        for code in [Some(125), None] {
            let e = listed(code, b"", b"no such image").unwrap_err();
            assert_eq!(red_lines(&e), None, "{code:?}");
            assert!(e.message().contains("no such image"));
        }
        let long: String = (0..50).map(|n| format!("line {n}\n")).collect();
        let e = listed(Some(1), b"", long.as_bytes()).unwrap_err();
        let lines = red_lines(&e).unwrap();
        assert_eq!((lines.len(), lines[19].as_str()), (20, "line 49"));
    }
}
