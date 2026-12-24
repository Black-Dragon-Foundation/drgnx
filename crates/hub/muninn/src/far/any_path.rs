//! A path as JSON, whatever its bytes are: text when it is UTF-8, else `{"bytes": BASE64}`. serde's own form refuses the
//! second kind, and a file name on Linux can be of it.

use super::shapes::Bytes;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Form {
    Text(String),
    Other { bytes: Bytes },
}

pub fn serialize<S: Serializer>(path: &Path, s: S) -> Result<S::Ok, S::Error> {
    match path.to_str() {
        Some(text) => Form::Text(text.to_owned()),
        None => Form::Other {
            bytes: Bytes(path.as_os_str().as_bytes().to_vec()),
        },
    }
    .serialize(s)
}

pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<PathBuf, D::Error> {
    Ok(match Form::deserialize(d)? {
        Form::Text(text) => PathBuf::from(text),
        Form::Other { bytes } => PathBuf::from(OsString::from_vec(bytes.0)),
    })
}

/// A path that is a whole question, or a part of one.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct AnyPath(#[serde(with = "crate::far::any_path")] pub PathBuf);

impl From<&Path> for AnyPath {
    fn from(path: &Path) -> AnyPath {
        AnyPath(path.to_owned())
    }
}
