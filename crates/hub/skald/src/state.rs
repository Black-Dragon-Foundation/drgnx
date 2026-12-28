//! The states of one pack and the one function that changes them, [`transition`]. It does nothing itself: the state's one
//! owner calls it with each event, keeps the answer, and then does what the new state says.
//!
//! ```text
//! Absent | Installed | Removed | Failed --Add--> Working(fetch) --Fetched--> Asked --Yes--> Working(build) --Built--> Installed
//!                      Installed | Failed --Remove--> Working(release) --Released--> Absent | Removed
//! ```
//!
//! Each `Working` carries the number of its operation, and an answer with another number changes nothing. A pack that is
//! installed stays so while another version of it is fetched, asked about or built: `had` is that version, and every way
//! out but success goes back to it.

/// A version of a pack: its tree hash.
pub type Version = String;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Absent,
    /// The source is here; the user was asked whether this tree is built.
    Asked {
        op: u64,
        commit: Option<String>,
        tree: Version,
        had: Option<Version>,
    },
    Working {
        op: u64,
        step: Step,
        had: Option<Version>,
    },
    Installed {
        version: Version,
    },
    /// The last operation failed. What was installed before it is still installed.
    Failed {
        why: Reason,
        had: Option<Version>,
    },
    /// A shipped pack that the user removed (the lock's `removed_packs`).
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Fetch,
    /// The tree that the user said yes to: what is built is compared with it.
    Build {
        tree: Version,
    },
    /// Whoever runs the pack's programs is letting go of its files.
    Release {
        shipped: bool,
    },
}

/// Why an operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// drgnx stopped before the operation ended.
    Interrupted,
    Fetch(String),
    Build(String),
    /// The source is not the tree that the user said yes to.
    Changed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The user asked for the pack. OP is a number that no operation had before.
    Add {
        op: u64,
    },
    /// The source came.
    Fetched {
        op: u64,
        commit: Option<String>,
        tree: Version,
    },
    /// The user's yes for the tree that was shown. OP is the number of the build that follows.
    Yes {
        op: u64,
        tree: Version,
    },
    /// The user's no, or a stop of the operation under way.
    Cancel,
    /// The new version's record is written.
    Built {
        op: u64,
    },
    Failed {
        op: u64,
        why: Reason,
    },
    /// The user removed the pack.
    Remove {
        op: u64,
        shipped: bool,
    },
    /// The pack's files are free.
    Released {
        op: u64,
    },
    /// drgnx started again: an operation cannot go on.
    Restart,
}

impl State {
    /// The version that is installed now, whatever is under way.
    pub fn installed(&self) -> Option<&Version> {
        match self {
            State::Installed { version } => Some(version),
            State::Asked { had, .. } | State::Working { had, .. } | State::Failed { had, .. } => {
                had.as_ref()
            }
            State::Absent | State::Removed => None,
        }
    }

    /// Whether nothing is under way or waits on the user.
    pub fn at_rest(&self) -> bool {
        !matches!(self, State::Asked { .. } | State::Working { .. })
    }
}

/// What STATE becomes at EVENT. An event that does not fit the state, or with the number of another operation, changes
/// nothing.
pub fn transition(state: &State, event: Event) -> State {
    let had = state.installed().cloned();
    let back = |had: Option<Version>| match had {
        Some(version) => State::Installed { version },
        None => State::Absent,
    };
    match (state, event) {
        (_, Event::Add { op }) if state.at_rest() => State::Working {
            op,
            step: Step::Fetch,
            had,
        },
        (
            State::Working {
                op,
                step: Step::Fetch,
                ..
            },
            Event::Fetched {
                op: of,
                commit,
                tree,
            },
        ) if *op == of => State::Asked {
            op: of,
            commit,
            tree,
            had,
        },
        // the yes carries the tree that was shown: one for another tree is not a yes to this one
        (State::Asked { tree, .. }, Event::Yes { op, tree: said }) if *tree == said => {
            State::Working {
                op,
                step: Step::Build { tree: said },
                had,
            }
        }
        (
            State::Working {
                op,
                step: Step::Build { tree },
                ..
            },
            Event::Built { op: of },
        ) if *op == of => State::Installed {
            version: tree.clone(),
        },
        (State::Working { op, .. }, Event::Failed { op: of, why }) if *op == of => {
            State::Failed { why, had }
        }
        (State::Installed { .. } | State::Failed { .. }, Event::Remove { op, shipped }) => {
            State::Working {
                op,
                step: Step::Release { shipped },
                had,
            }
        }
        (
            State::Working {
                op,
                step: Step::Release { shipped },
                ..
            },
            Event::Released { op: of },
        ) if *op == of => {
            if *shipped {
                State::Removed
            } else {
                State::Absent
            }
        }
        (State::Asked { .. } | State::Working { .. }, Event::Cancel) => back(had),
        (State::Asked { .. } | State::Working { .. }, Event::Restart) => State::Failed {
            why: Reason::Interrupted,
            had,
        },
        (state, _) => state.clone(),
    }
}
