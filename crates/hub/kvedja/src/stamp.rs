//! The stamp: what the binary says it was built from (its commit, its build id, its checkout), kept in one fixed block of
//! bytes in the binary and written AFTER the build, never compiled in. A compiled-in commit changed the big crates that
//! read it (`kvedja`, `ratatoskr`) at every commit, so no release folder and no compiler cache could be reused. The block
//! is `static STAMP`: a marker, then three fields of fixed length, each padded with NUL.
//!
//! - `ratatoskr version --stamp SRC --out DST --commit C --build-id N [--checkout P]` ([`run`]) copies SRC to DST with
//!   the three fields written. The install stage does it before the sha256s of the manifest and before any signing step,
//!   so a signature covers the stamp. The copy in the build folder is never changed.
//! - [`patch`] refuses unless the marker occurs exactly once, the block is whole and every value fits its field; it
//!   changes nothing then, and the stage fails. It never writes a part of a stamp.
//! - A binary nobody stamped (a development build) says commit `unknown` and no build id: the caller's compile-time id
//!   stands, as it did before.

use std::path::Path;
use std::sync::OnceLock;

/// The two halves of the marker. They are compared one after the other and never joined, so no code or table holds the
/// whole marker: the one place it occurs in a binary is [`STAMP`].
const HEAD: [u8; 8] = *b"DRGNX-ST";
const TAIL: [u8; 8] = *b"AMP-v1\0\0";
const MARKER_LEN: usize = 16;

/// The length of each field, in bytes (a git object id of 64 hex digits is the longest commit).
pub const COMMIT_LEN: usize = 64;
pub const BUILD_ID_LEN: usize = 24;
pub const CHECKOUT_LEN: usize = 256;
/// The whole block.
pub const TOTAL: usize = MARKER_LEN + COMMIT_LEN + BUILD_ID_LEN + CHECKOUT_LEN;

/// The most a program that is stamped may hold: 1 GiB. It is not the limit of a text file ([`eitri::fs::MAX_TEXT`],
/// 256 MiB): the hub's program grew past that one, and the install build then failed at its last step.
pub const PROGRAM_MAX: u64 = 1 << 30;

/// The block of a binary that was not stamped: the marker and empty fields.
const fn blank() -> [u8; TOTAL] {
    let mut b = [0u8; TOTAL];
    let mut i = 0;
    while i < 8 {
        b[i] = HEAD[i];
        b[8 + i] = TAIL[i];
        i += 1;
    }
    b
}

static STAMP: [u8; TOTAL] = blank();

/// Why a stamp was not written. The image is unchanged in every case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StampError {
    /// No marker in the image: it is no build of this program, or it is another version of the block.
    NoMarker,
    /// The marker occurs N times: the stamp's place is not known.
    ManyMarkers(usize),
    /// The image ends inside the block.
    Truncated,
    /// A value is longer than its field.
    TooLong {
        field: &'static str,
        len: usize,
        max: usize,
    },
}

impl std::fmt::Display for StampError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StampError::NoMarker => write!(f, "the stamp's marker is not in the file"),
            StampError::ManyMarkers(n) => {
                write!(f, "the stamp's marker is in the file {n} times, not once")
            }
            StampError::Truncated => write!(f, "the file ends inside the stamp"),
            StampError::TooLong { field, len, max } => {
                write!(f, "the {field} is {len} bytes: its field holds {max}")
            }
        }
    }
}

/// The three fields of a block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fields {
    /// None: the binary was not stamped.
    pub commit: Option<String>,
    /// None: the binary was not stamped.
    pub build_id: Option<String>,
    /// Empty: not stamped, or built where no checkout was named.
    pub checkout: String,
}

/// Where the marker is in IMAGE: each place at which both halves follow each other.
fn places(image: &[u8]) -> Vec<usize> {
    image
        .windows(MARKER_LEN)
        .enumerate()
        .filter(|(_, w)| w[..8] == HEAD && w[8..] == TAIL)
        .map(|(at, _)| at)
        .collect()
}

/// A field's text: its bytes up to the first NUL; none when empty.
fn text(field: &[u8]) -> Option<String> {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    (end > 0).then(|| String::from_utf8_lossy(&field[..end]).into_owned())
}

/// The fields of the block in IMAGE (a whole binary, or the block alone).
pub fn read(image: &[u8]) -> Result<Fields, StampError> {
    let at = only_place(image)?;
    let block = &image[at + MARKER_LEN..at + TOTAL];
    Ok(Fields {
        commit: text(&block[..COMMIT_LEN]),
        build_id: text(&block[COMMIT_LEN..COMMIT_LEN + BUILD_ID_LEN]),
        checkout: text(&block[COMMIT_LEN + BUILD_ID_LEN..]).unwrap_or_default(),
    })
}

/// The one place of the marker, when the block there is whole.
fn only_place(image: &[u8]) -> Result<usize, StampError> {
    let found = places(image);
    match found.as_slice() {
        [] => Err(StampError::NoMarker),
        [at] if at + TOTAL > image.len() => Err(StampError::Truncated),
        [at] => Ok(*at),
        many => Err(StampError::ManyMarkers(many.len())),
    }
}

/// Writes COMMIT, BUILD_ID and CHECKOUT into the block of IMAGE. The values are checked first: on an error nothing is
/// written.
pub fn patch(
    image: &mut [u8],
    commit: &str,
    build_id: &str,
    checkout: &str,
) -> Result<(), StampError> {
    let at = only_place(image)?;
    for (field, value, max) in [
        ("commit", commit, COMMIT_LEN),
        ("build id", build_id, BUILD_ID_LEN),
        ("checkout", checkout, CHECKOUT_LEN),
    ] {
        if value.len() > max {
            return Err(StampError::TooLong {
                field,
                len: value.len(),
                max,
            });
        }
    }
    let block = &mut image[at + MARKER_LEN..at + TOTAL];
    block.fill(0);
    block[..commit.len()].copy_from_slice(commit.as_bytes());
    block[COMMIT_LEN..COMMIT_LEN + build_id.len()].copy_from_slice(build_id.as_bytes());
    let from = COMMIT_LEN + BUILD_ID_LEN;
    block[from..from + checkout.len()].copy_from_slice(checkout.as_bytes());
    Ok(())
}

/// This binary's own fields, read from its block (never const-folded: the block is patched after the build).
fn live() -> &'static Fields {
    static LIVE: OnceLock<Fields> = OnceLock::new();
    LIVE.get_or_init(|| read(std::hint::black_box(&STAMP)).unwrap_or_default())
}

/// The commit this binary was built from; `unknown` for a binary nobody stamped.
pub fn commit() -> &'static str {
    live().commit.as_deref().unwrap_or("unknown")
}

/// The checkout it was built in; empty when not said.
pub fn checkout() -> &'static str {
    &live().checkout
}

/// The build id the stamp gave; none for a binary nobody stamped.
pub fn build_id() -> Option<&'static str> {
    live().build_id.as_deref()
}

/// `version --stamp SRC --out DST --commit C --build-id N [--checkout P]`: DST is SRC with the stamp written. The exit
/// code: 0 written, 1 refused (the reason on stderr, DST not written).
pub fn run(
    b: &saman::Blocking,
    src: &Path,
    dst: &Path,
    commit: &str,
    build_id: &str,
    checkout: &str,
) -> i32 {
    let done = eitri::read_file(b, src, PROGRAM_MAX)
        .map_err(|e| format!("{}: {e}", src.display()))
        .and_then(|mut image| {
            patch(&mut image, commit, build_id, checkout)
                .map_err(|e| format!("{}: {e}", src.display()))?;
            eitri::replace_file_mode(b, dst, &image, 0o755)
                .map_err(|e| format!("{}: {e}", dst.display()))
        });
    match done {
        Ok(()) => 0,
        Err(e) => {
            annall::err_line(&format!("drgnx version --stamp: {e}"));
            1
        }
    }
}

#[cfg(test)]
mod tests;
