//! Settings by name, for a part of the hub that can run in the hub's process or in one of its services
//! (docs/develop/hub.md, "Settings by name").
//!
//! - [`Reads`] is where the values come from: the hub's own [`Settings`], or what a service has of them.
//! - [`Setting`] is one runtime setting with its type. The name must be one of [`crate::RUNTIME`], or the crate that names
//!   it does not build, and the value is decoded by the one decoder ([`overrides::from_json`]). No default is here: a name
//!   that cannot be read is an error.
//! - [`crate::reads!`] writes the settings that a part reads, and the list of their names from the same lines. The service
//!   of that part declares this list, so the part cannot read a setting that its service does not get.

use serde_json::Value;

use crate::{RUNTIME_NAMES, RuntimeValues, Settings, View, overrides};

/// Where a part of the hub reads the settings.
pub trait Reads: Send + Sync {
    /// The value of the runtime setting NAME in effect for PROJECT (none: for no project), as JSON of its type, and whether
    /// PROJECT ever sent its settings (true for no project). An error when it cannot be read here: NAME is no runtime
    /// setting, or this service does not get it.
    fn read(&self, name: &str, project: Option<&str>) -> villa::Result<(Value, bool)>;

    /// As [`Reads::read`] for PROJECT, for a setting whose fallback could show what the user keeps out: an error too when a
    /// file of the project, or its entry of NAME, does not read ([`skipan::SettingsSnapshot::unread_in`]). A file of the
    /// user or of the machine keeps its last good value, for every project alike.
    fn read_strict(&self, name: &str, project: &str) -> villa::Result<Value>;

    /// The value of NAME in the set that a client sent for PROJECT; none when the set has none, or there is no set.
    fn read_sent(&self, name: &str, project: &str) -> villa::Result<Option<Value>>;
}

impl Reads for Settings {
    fn read(&self, name: &str, project: Option<&str>) -> villa::Result<(Value, bool)> {
        let read = match project {
            // the values in effect hold the last good one of a file that does not read
            None => overrides::to_json(name, &self.current().loaded.values).map(|v| (v, true)),
            Some(_) => self.effective(name, project),
        };
        read.ok_or_else(|| {
            villa::Error::internal(format!(
                "the setting `{name}` has no value that can be read"
            ))
        })
    }

    fn read_strict(&self, name: &str, project: &str) -> villa::Result<Value> {
        Ok(self.read(name, Some(project))?.0)
    }

    fn read_sent(&self, name: &str, project: &str) -> villa::Result<Option<Value>> {
        Ok(self.project_value(name, project))
    }
}

/// The settings that a service got from its hub.
impl Reads for View {
    fn read(&self, _name: &str, _project: Option<&str>) -> villa::Result<(Value, bool)> {
        Err(villa::Error::internal("STUB"))
    }

    fn read_strict(&self, _name: &str, _project: &str) -> villa::Result<Value> {
        Err(villa::Error::internal("STUB"))
    }

    fn read_sent(&self, _name: &str, _project: &str) -> villa::Result<Option<Value>> {
        Err(villa::Error::internal("STUB"))
    }
}

/// The runtime setting `name`, whose value is a T.
pub struct Setting<T> {
    name: &'static str,
    of: fn(RuntimeValues) -> T,
}

impl<T> Setting<T> {
    /// The setting NAME, the field that OF gives. As a `const`, a name that is no runtime setting stops the build.
    pub const fn new(name: &'static str, of: fn(RuntimeValues) -> T) -> Setting<T> {
        assert!(is_runtime(name), "it is no name of `RUNTIME`");
        Setting { name, of }
    }

    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// Its value in effect for no project.
    pub fn get(&self, from: &dyn Reads) -> villa::Result<T> {
        self.decoded(&from.read(self.name, None)?.0)
    }

    /// Its value in effect for PROJECT; none when PROJECT never sent its settings.
    pub fn get_for(&self, from: &dyn Reads, project: &str) -> villa::Result<Option<T>> {
        let (value, seen) = from.read(self.name, Some(project))?;
        seen.then(|| self.decoded(&value)).transpose()
    }

    /// Its value in effect for the project with NAMES ([`Settings::files_read`]), whoever set it: the last one that a client
    /// sent under one of the names, else what the files say. An error when a file of the project could say another value
    /// ([`Reads::read_strict`]).
    pub fn strict_for(&self, from: &dyn Reads, names: &[String]) -> villa::Result<T> {
        let Some(id) = names.first() else {
            return Err(villa::Error::internal("a project has no name"));
        };
        self.decoded(&from.read_strict(self.name, id)?)
    }

    fn decoded(&self, value: &Value) -> villa::Result<T> {
        let mut values = RuntimeValues::default();
        overrides::from_json(self.name, value, &mut values).map_err(|r| {
            villa::Error::internal(format!("the value of `{}`: {}", self.name, r.message))
        })?;
        Ok((self.of)(values))
    }
}

/// Whether NAME is one of [`RUNTIME_NAMES`].
const fn is_runtime(name: &str) -> bool {
    let mut i = 0;
    while i < RUNTIME_NAMES.len() {
        if same(RUNTIME_NAMES[i].as_bytes(), name.as_bytes()) {
            return true;
        }
        i += 1;
    }
    false
}

const fn same(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// The settings that a part of the hub reads, each a [`Setting`] constant, and `NAMES`, the names of them all:
/// `RERANK: bool = "search.rerank", search_rerank;` (the constant, its type, its name and its field of
/// [`crate::RuntimeValues`]).
#[macro_export]
macro_rules! reads {
    ($($(#[$doc:meta])* $key:ident: $ty:ty = $name:literal, $field:ident;)+) => {
        $(
            $(#[$doc])*
            pub const $key: $crate::reads::Setting<$ty> = $crate::reads::Setting::new($name, |v| v.$field);
        )+
        /// The name of each setting above: what the service of this part declares.
        pub const NAMES: &[&str] = &[$($name),+];
    };
}
