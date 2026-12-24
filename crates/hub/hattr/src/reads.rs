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
    /// The value of the runtime setting NAME in effect for no project, as JSON of its type. An error when it cannot be read
    /// here: NAME is no runtime setting, or this service does not get it.
    fn read(&self, name: &str) -> villa::Result<Value>;

    /// The value of NAME in effect for PROJECT, and whether it is the one of the repository's file, which the user did not
    /// write. For a setting whose fallback could show what the user keeps out: an error too when a file of the project, or
    /// its entry of NAME, does not read ([`skipan::SettingsSnapshot::unread_in`]). A file of the user or of the machine
    /// keeps its last good value, for every project alike.
    fn read_strict(&self, name: &str, project: &str) -> villa::Result<(Value, bool)>;

    /// The value of NAME in the set that a client sent for PROJECT; none when the set has none, or there is no set.
    fn read_sent(&self, name: &str, project: &str) -> villa::Result<Option<Value>>;

    /// A number that grows with each change of what the reads give. The hub and its services count the same changes, so a
    /// service that has a number of the hub's, or a higher one, reads what the hub read then, or something newer.
    fn generation(&self) -> u64;
}

impl Reads for Settings {
    fn read(&self, name: &str) -> villa::Result<Value> {
        // the values in effect hold the last good one of a file that does not read
        overrides::to_json(name, &self.current().loaded.values).ok_or_else(|| {
            villa::Error::internal(format!(
                "the setting `{name}` has no value that can be read"
            ))
        })
    }

    fn read_strict(&self, name: &str, project: &str) -> villa::Result<(Value, bool)> {
        self.strict(name, project)
    }

    fn read_sent(&self, name: &str, project: &str) -> villa::Result<Option<Value>> {
        Ok(self.project_value(name, project))
    }

    fn generation(&self) -> u64 {
        *self.view_changes().borrow()
    }
}

/// The settings that a service got from its hub.
impl Reads for View {
    fn read(&self, name: &str) -> villa::Result<Value> {
        Ok(self.effective(name, None)?.0)
    }

    fn read_strict(&self, name: &str, project: &str) -> villa::Result<(Value, bool)> {
        self.strict(name, project)
    }

    fn read_sent(&self, name: &str, project: &str) -> villa::Result<Option<Value>> {
        self.project_value(name, project)
    }

    fn generation(&self) -> u64 {
        View::generation(self)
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
        self.decoded(&from.read(self.name)?)
    }

    /// Its value in effect for the project with NAMES ([`Settings::files_read`]), whoever set it: the one that a client sent
    /// under the first of the names that has one, else what the files say. An error when a file of the project could say
    /// another value ([`Reads::read_strict`]).
    pub fn strict_for(&self, from: &dyn Reads, names: &[String]) -> villa::Result<T> {
        Ok(self.strict_from(from, names)?.0)
    }

    /// [`Setting::strict_for`], and whether the value is the one of the repository's file.
    pub fn strict_from(&self, from: &dyn Reads, names: &[String]) -> villa::Result<(T, bool)> {
        let Some(id) = names.first() else {
            return Err(villa::Error::internal("a project has no name"));
        };
        for name in names {
            if let Some(sent) = from.read_sent(self.name, name)? {
                return Ok((self.decoded(&sent)?, false));
            }
        }
        let (value, of_repository) = from.read_strict(self.name, id)?;
        Ok((self.decoded(&value)?, of_repository))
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
