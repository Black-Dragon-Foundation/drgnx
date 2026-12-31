//! What the hub knows of files by their paths alone (docs/develop/hub.md, "Private files").

use super::{Method, invalid, method};
use crate::types::PathText;
use crate::wire::Error;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The most paths one call takes.
pub const PATHS_MAX: usize = 1000;

/// `files/private`: whether each file of PATHS is private, by its name and place alone: no file is read, and none has to
/// exist. Each path keeps every byte of its names ([`crate::path_text`]).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PrivateParams {
    pub paths: Vec<PathText>,
}

/// What is known of one file now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Privacy {
    /// The user's deny list keeps it out, or its name is one of a secret.
    Denied,
    /// Git ignores it.
    Ignored,
    Normal,
    /// The deny list or git gave no answer, and nothing else says that the file is private.
    NotKnown,
}

/// `files/private`'s answer: a word for each path of the call, in its order.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PrivateAnswer {
    /// As many as the call had paths, so at most [`PATHS_MAX`].
    #[schemars(length(max = 1000))]
    pub files: Vec<Privacy>,
}

fn check_private(p: &PrivateParams) -> Result<(), Error> {
    if p.paths.len() > PATHS_MAX {
        return Err(invalid("paths", "at most 1000 paths"));
    }
    Ok(())
}

pub(crate) fn methods() -> Vec<Method> {
    vec![method!(
        "files/private", FilesPrivate(PrivateParams) -> PrivateAnswer,
        size: Small,
        classes: [User], writes: false, program: Never,
        doc: "whether each path is private now: denied (the user's deny list, or a secret's name), ignored (git), normal, or not-known when the deny list or git gives no answer; asked fresh at each call, no file is read",
        check: check_private,
    )]
}

#[cfg(test)]
mod tests {
    use crate::registry::find;
    use serde_json::json;

    /// test-pattern: the registry's decode, which runs the method's check.
    #[test]
    fn the_question_takes_absolute_paths_and_a_bounded_number_of_them() {
        let decode = |p: serde_json::Value| (find("files/private").unwrap().decode)(&p).map(|_| ());
        assert!(decode(json!({"paths": []})).is_ok());
        assert!(decode(json!({"paths": ["/r/a", "/r/\u{0}E9"]})).is_ok());
        assert!(decode(json!({"paths": ["a"]})).is_err());
        assert!(decode(json!({"paths": vec!["/a"; 1000]})).is_ok());
        assert!(decode(json!({"paths": vec!["/a"; 1001]})).is_err());
    }
}
