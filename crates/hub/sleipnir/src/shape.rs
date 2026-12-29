//! The shape of what the runner keeps on disk and reads from the hub, as tests see it (audit A3, C4, C8; the outage of
//! 2026-12-17: a field that a later build added, with no default, made the new runner refuse every job on the old one's
//! files).
//!
//! test-pattern: pure (D): a value of the type is made by the test, turned to JSON, and read back with one field gone.
//!
//! Two facts per type, each pinned by a test next to the type:
//! - [`required`]: the fields the type cannot be read without. A new field has `#[serde(default)]`, so this list does not
//!   grow; a test that sees it grow says so.
//! - [`fields`]: all the fields. A file with a version number (`register.json`) keeps a table of its fields per version, so
//!   a field added without a new version number fails.

use serde::Serialize;
use serde::de::DeserializeOwned;

/// The top-level fields of SAMPLE's JSON, sorted.
pub(crate) fn fields<T: Serialize>(sample: &T) -> Vec<String> {
    let v = serde_json::to_value(sample).expect("the sample is JSON");
    let mut keys: Vec<String> = v
        .as_object()
        .expect("the sample is a JSON object")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

/// The top-level fields of SAMPLE's JSON that its type cannot be read without, sorted: a file that lacks one does not
/// parse.
pub(crate) fn required<T: Serialize + DeserializeOwned>(sample: &T) -> Vec<String> {
    let v = serde_json::to_value(sample).expect("the sample is JSON");
    let mut out: Vec<String> = fields(sample)
        .into_iter()
        .filter(|k| {
            let mut without = v.clone();
            without.as_object_mut().expect("an object").remove(k);
            serde_json::from_value::<T>(without).is_err()
        })
        .collect();
    out.sort();
    out
}

/// `TYPE.field` for each of FIELDS, for a table of fields per version.
pub(crate) fn dotted(ty: &str, fields: Vec<String>) -> Vec<String> {
    fields.into_iter().map(|f| format!("{ty}.{f}")).collect()
}
