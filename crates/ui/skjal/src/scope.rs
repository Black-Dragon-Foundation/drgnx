//! Settings scopes: which project, stream, language, document and pane a setting is read for, and the stream level that
//! comes from the stream itself.

use serde_json::{Value, json};
use skipan::{Kind, Level, Scope, Settings};
use skra::StreamId;

use crate::document::Document;

/// A pane of the workbench: the id its pane-level settings are kept under.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct PaneId(pub u64);

/// The settings key under which a stream's loaded settings version is kept (at its own stream level).
pub const STREAM_VERSION_KEY: &str = "stream.settings-version";

/// The scope of `doc` shown in `pane` of `project`: what `Settings::get_in` reads for it.
pub fn scope_of(doc: &Document, pane: PaneId, project: Option<&str>) -> Scope {
    Scope {
        project: project.map(str::to_string),
        stream: doc.stream.map(|s| s.0.to_string()),
        language: Some(doc.language.0.clone()),
        document: Some(doc.id.0.to_string()),
        pane: Some(pane.0.to_string()),
    }
}

/// Loads the settings of `stream` at `version` into skipan's in-memory stream level (write-through, on each `streams`
/// change). Never a local file. A version that is not newer than the one loaded is ignored, so an old answer never
/// overwrites a newer one. A key that the earlier version set and this one no longer lists is cleared, so the value falls
/// back to the levels below. The version is written last: a load that fails half way is tried again.
pub fn load_stream_level(
    b: &saman::Blocking,
    s: &Settings,
    stream: StreamId,
    values: &[(String, Value)],
    version: u64,
) -> villa::Result<()> {
    match s.define(STREAM_VERSION_KEY, Kind::Int, json!(0)) {
        Ok(()) => {}
        Err(e) if e.kind() == villa::Kind::Conflict => {}
        Err(e) => return Err(e),
    }
    let id = stream.0.to_string();
    let scope = Scope {
        stream: Some(id.clone()),
        ..Scope::default()
    };
    let have: i64 = s.snapshot().get_in(STREAM_VERSION_KEY, &scope)?;
    let new = i64::try_from(version)
        .map_err(|_| villa::Error::invalid("The stream's settings version is too large."))?;
    if new <= have {
        return Ok(());
    }
    for (key, value) in values {
        s.set_scoped(b, key, value.clone(), Level::Stream, &id)?;
    }
    for key in s.scoped_keys(Level::Stream, &id)? {
        if key != STREAM_VERSION_KEY && !values.iter().any(|(k, _)| *k == key) {
            s.clear_scoped(&key, Level::Stream, &id)?;
        }
    }
    s.set_scoped(b, STREAM_VERSION_KEY, json!(new), Level::Stream, &id)
}
