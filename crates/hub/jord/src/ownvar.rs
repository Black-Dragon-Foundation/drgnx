//! The variables that the runner itself sets for an attempt (`docs/develop/sleipnir.md`, "The runner's own variables"): one
//! typed list, so that no frame of the hub and no pack can add a name to it. A pack's own variables ride in the job's spec and
//! never start with `DRGNX_`; a networked job's proxy variables are the container command's.

/// The variable that names the machine's timing island to the job that runs on it.
pub const ISLAND: &str = "DRGNX_PERF_ISLAND";

/// One variable that the runner sets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnVar {
    /// The CPUs of the timing island, for the job that has it: its harness checks its CPUs by this before it measures.
    Island(String),
    /// The preset's hook that puts the view's wrapper in front of each test process (output keys): off until after v1, so
    /// each platform refuses it ([`carried`]).
    ViewHook { name: String, wrapper: String },
    /// The job starts from its build's result and may not compile: the preset's script stops the tool at the first unit that
    /// is not fresh, and its last line says which one.
    NoCompile,
}

/// The variable of [`OwnVar::NoCompile`].
pub const NO_COMPILE: &str = "DRGNX_NO_COMPILE";

impl OwnVar {
    /// Its name and its value.
    pub fn pair(&self) -> (&str, &str) {
        match self {
            OwnVar::Island(cpus) => (ISLAND, cpus),
            OwnVar::ViewHook { name, wrapper } => (name, wrapper),
            OwnVar::NoCompile => (NO_COMPILE, "1"),
        }
    }
}

/// The CPUs of the island that OWN names; none: the job does not run on one.
pub fn island(own: &[OwnVar]) -> Option<&str> {
    own.iter().find_map(|v| match v {
        OwnVar::Island(cpus) => Some(cpus.as_str()),
        OwnVar::ViewHook { .. } | OwnVar::NoCompile => None,
    })
}

/// Whether a launch carries OWN: the one rule of every platform, the fake of the tests too.
pub fn carried(own: &[OwnVar]) -> villa::Result<()> {
    match own.iter().find(|v| matches!(v, OwnVar::ViewHook { .. })) {
        None => Ok(()),
        Some(v) => Err(villa::Error::unavailable(format!(
            "the view hook {} is not carried to the container: output keys are off until after v1",
            v.pair().0
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure: the island is carried; the view hook is refused by name, with what to read, because output keys are off
    #[test]
    fn the_island_is_carried_and_the_view_hook_is_refused() {
        let on = OwnVar::Island("0-5".into());
        assert_eq!(on.pair(), ("DRGNX_PERF_ISLAND", "0-5"));
        assert_eq!(island(std::slice::from_ref(&on)), Some("0-5"));
        assert!(carried(&[on.clone(), OwnVar::NoCompile]).is_ok());
        assert_eq!(OwnVar::NoCompile.pair(), ("DRGNX_NO_COMPILE", "1"));
        let hook = OwnVar::ViewHook {
            name: "HOOK".into(),
            wrapper: "/w".into(),
        };
        assert_eq!(island(std::slice::from_ref(&hook)), None);
        let e = carried(&[on, hook]).err().map(|e| e.to_string());
        assert!(
            e.as_deref()
                .is_some_and(|e| e.contains("HOOK") && e.contains("off until after v1")),
            "{e:?}"
        );
    }
}
