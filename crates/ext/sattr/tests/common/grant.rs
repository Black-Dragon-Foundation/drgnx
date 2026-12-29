//! Rights and a place for the tests that are not about them: each extension of a test is granted what a user would
//! grant it, and its calls start in a window.

use std::sync::{Arc, Mutex};

use bod::Origin;
use mal::rights::{Granted, Projects, Right, RightSet};
use sattr::editor::Editor;
use sattr::ports::Rights;
use sattr::{Asked, Place, ProjectRef};

/// The project that the tests' calls are in.
pub const PROJECT: &str = "/p";

struct Held(Arc<RightSet>);

impl Rights for Held {
    fn now(&self) -> Arc<RightSet> {
        Arc::clone(&self.0)
    }
}

/// Grants EXTENSION every right in all projects and files, but not `agents-run`: the settings it names are the ones
/// that the tests use.
pub fn grant(api: &Arc<Mutex<Editor>>, extension: &str) {
    let granted = [
        Right::ReadStarted,
        Right::ReadProject,
        Right::Change,
        Right::SettingsRead,
        Right::SettingsSet,
        Right::Ask,
    ]
    .into_iter()
    .map(|right| Granted {
        right,
        projects: Projects::All,
        files: Vec::new(),
        names: vec!["editor.theme".to_string(), "nope".to_string()],
    })
    .collect();
    saman::lock(api).set_rights(extension, Arc::new(Held(Arc::new(RightSet { granted }))));
}

pub fn place() -> Place {
    Place {
        window: 1,
        tile: 1,
        view: 0,
        document: 0,
        project: Some(ProjectRef {
            number: 1,
            root: PROJECT.into(),
        }),
    }
}

/// A call by ORIGIN from the tests' place.
pub fn at_place(origin: Origin) -> Asked {
    Asked {
        place: Some(place()),
        ..Asked::from(origin)
    }
}
