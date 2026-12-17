//! The wire shape and the protocol number go together (audit A10, 2026-12-18: `Facts.share` became a required field with
//! no new number, so an older runner failed at `probe-result` and not at `hello`). The sources that define the frames and
//! their bodies are read as text, with comments, blank lines, white space and each file's own tests left out, and hashed.
//! A change of a shape changes the hash; the table below must then name the hash of the new shape under a new
//! [`PROTO_VERSION`]. A change that only moves code or words does not change the hash.
//!
//! test-pattern: source scan (S); no clock, no files outside this crate's sources.

use super::PROTO_VERSION;

/// The sources of the wire: the frames, the codec, and the bodies of the net, telemetry and test-progress frames.
const SOURCES: &[(&str, &str)] = &[
    ("frame.rs", include_str!("frame.rs")),
    ("codec.rs", include_str!("codec.rs")),
    ("net.rs", include_str!("net.rs")),
    ("telemetry.rs", include_str!("telemetry.rs")),
    ("testprogress.rs", include_str!("testprogress.rs")),
];

/// The shape hash of each protocol number that was released (FNV-1a over the normalized sources). A new number gets a
/// new row; a row of an old number is never changed.
const SHAPES: &[(u32, u64)] = &[(9, 0x72c8_0dd7_4786_ccb5)];

/// FNV-1a, 64 bit: fixed by its definition, so the table reads the same on every toolchain.
fn fnv(bytes: impl Iterator<Item = u8>) -> u64 {
    bytes.fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The code of one source: no comment lines, no blank lines, no white space, and nothing from its test module on.
fn normalized(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let t = line.trim();
        if t == "#[cfg(test)]" {
            break;
        }
        if t.is_empty() || t.starts_with("//") {
            continue;
        }
        out.extend(t.chars().filter(|c| !c.is_whitespace()));
        out.push('\n');
    }
    out
}

fn shape_now() -> u64 {
    fnv(SOURCES
        .iter()
        .flat_map(|(name, text)| name.bytes().chain(normalized(text).into_bytes())))
}

#[test]
fn frame_shape_matches_proto_version() {
    let now = shape_now();
    let Some((_, released)) = SHAPES.iter().find(|(v, _)| *v == PROTO_VERSION) else {
        panic!(
            "PROTO_VERSION {PROTO_VERSION} has no row in SHAPES: add `({PROTO_VERSION}, {now:#x})`"
        );
    };
    assert_eq!(
        *released, now,
        "the wire's shape changed under PROTO_VERSION {PROTO_VERSION}: raise the number (and say what changed in its doc), \
         then add `(NEW, {now:#x})` to SHAPES"
    );
}

#[test]
fn the_shape_table_has_one_row_per_number_and_none_ahead_of_the_number() {
    let mut last = 0;
    for (v, _) in SHAPES {
        assert!(
            *v > last,
            "SHAPES is in ascending order, one row per number: {v}"
        );
        assert!(
            *v <= PROTO_VERSION,
            "a row for {v} is ahead of PROTO_VERSION {PROTO_VERSION}"
        );
        last = *v;
    }
}
