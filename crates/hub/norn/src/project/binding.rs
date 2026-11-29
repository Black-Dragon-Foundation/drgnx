//! The state of a project's identity, pure: what a checkout showed ([`Seen`]), what the project table holds ([`Row`],
//! [`Binding`]) and the one function that moves the table ([`apply`]). Nothing here runs git or touches a store: the
//! callers read the evidence and persist the rows, so every order of events can be tried against this alone (the
//! property test below).
//!
//! - **The id is minted** (`p` and 12 hex, by the caller of [`apply`]) and never derived. What git shows is *evidence*:
//!   the root commits (which may grow: an orphan branch adds one) and the normalised origin. A checkout maps to a project
//!   when it shares a root and its origin agrees; a fork with another origin is another project. Ids are never merged.
//! - **`Provisional` to `Bound`.** A folder that is not a repository, a repository with no commit, a shallow clone (its
//!   graft point looks like a root) and a git that could not answer have an id too, keyed by what they are (the path,
//!   the git dir, the origin), with the reason they are not bound. The first full look at their key binds them in
//!   place: the id is kept.
//! - **Refused:** a checkout that matches two projects (the ids are named), and a shallow clone is never matched.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Why a project is not bound to a history yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Why {
    /// Not a git repository: keyed by its path (nothing is written into the folder).
    NoGit,
    /// A repository with no commit yet: keyed by its git dir.
    NoCommit,
    /// A shallow clone: its graft point would count as a root. Keyed by its origin (its git dir without one).
    Shallow,
    /// Git could not answer (not trusted, cannot start, over its time): keyed by the folder.
    GitUnavailable,
}

impl Why {
    pub fn words(self) -> &'static str {
        match self {
            Why::NoGit => "it is not a git repository",
            Why::NoCommit => "it has no commit yet",
            Why::Shallow => "it is a shallow clone: `git fetch --unshallow` there, and it binds",
            Why::GitUnavailable => "git could not answer",
        }
    }
}

/// A project's state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Binding {
    /// Not bound to a history: the key its checkouts are found by, and why.
    Provisional { key: String, why: Why },
    /// Bound: every root commit known (it only grows) and the origins seen.
    Bound {
        roots: BTreeSet<String>,
        origins: BTreeSet<String>,
    },
}

/// One row of the project table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Minted: `p` and 12 hex.
    pub id: String,
    pub binding: Binding,
    /// The git dirs and folders seen for this project (the checkout map).
    pub checkouts: BTreeSet<String>,
}

impl Row {
    /// The row as the project entity's `data` (what a restart reads back).
    pub fn to_data(&self) -> Value {
        let (state, key, why, roots, origins) = match &self.binding {
            Binding::Provisional { key, why } => (
                "provisional",
                Some(key.clone()),
                Some(*why),
                Vec::new(),
                Vec::new(),
            ),
            Binding::Bound { roots, origins } => (
                "bound",
                None,
                None,
                roots.iter().cloned().collect(),
                origins.iter().cloned().collect(),
            ),
        };
        json!({
            "state": state,
            "key": key,
            "reason": why,
            "roots": roots,
            "origins": origins,
            "checkouts": self.checkouts.iter().cloned().collect::<Vec<_>>(),
        })
    }

    /// The row of project ID from its entity's `data`; none when the data is not a project's.
    pub fn from_data(id: &str, data: &Value) -> Option<Row> {
        let strings = |k: &str| -> BTreeSet<String> {
            data.get(k)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        let binding = match data.get("state")?.as_str()? {
            "provisional" => Binding::Provisional {
                key: data.get("key")?.as_str()?.to_owned(),
                why: serde_json::from_value(data.get("reason")?.clone()).ok()?,
            },
            "bound" => Binding::Bound {
                roots: strings("roots"),
                origins: strings("origins"),
            },
            _ => return None,
        };
        Some(Row {
            id: id.to_owned(),
            binding,
            checkouts: strings("checkouts"),
        })
    }
}

/// What a checkout's git showed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    /// The repository's git dir (absolute): one per clone, whatever worktree of it asks.
    pub key: String,
    /// The checkout's own top-level folder.
    pub top: String,
    /// The normalised origin URL, if the repository has one.
    pub origin: Option<String>,
    /// Every root commit of the heads, remotes and tags (read without replace objects).
    pub roots: BTreeSet<String>,
    pub shallow: bool,
}

impl Look {
    /// Why this look does not bind, if it does not.
    pub fn why(&self) -> Option<Why> {
        if self.shallow {
            Some(Why::Shallow)
        } else if self.roots.is_empty() {
            Some(Why::NoCommit)
        } else {
            None
        }
    }
}

/// What was seen at a place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seen {
    /// A folder that is not a repository.
    Folder {
        path: String,
    },
    /// A folder git could not answer for.
    Unavailable {
        path: String,
    },
    Repo(Look),
}

/// Why a checkout was not placed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// It matches these projects (their ids): the user removes the one it is not.
    Ambiguous(Vec<String>),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Ambiguous(ids) => write!(
                f,
                "this checkout matches the projects {}: they share a root commit and an origin",
                ids.join(" and ")
            ),
        }
    }
}

/// Whether a project with ORIGINS may take a checkout whose origin is ORIGIN: both have none, or one is shared. A fork
/// has another origin, so it is another project.
fn compatible(origins: &BTreeSet<String>, origin: &Option<String>) -> bool {
    match origin {
        None => origins.is_empty(),
        Some(o) => origins.contains(o),
    }
}

/// The index of the project in ROWS that is bound and has LOOK's key among its checkouts and a shared root (the same
/// clone again, or one whose origin changed: re-checked against the roots, so a folder replaced by another repository
/// is not taken).
fn same_clone(rows: &[Row], look: &Look) -> Option<usize> {
    rows.iter().position(|r| {
        r.checkouts.contains(&look.key)
            && matches!(&r.binding, Binding::Bound { roots, .. } if !roots.is_disjoint(&look.roots))
    })
}

/// The bound projects LOOK maps to by evidence: a shared root and an agreeing origin.
fn matches(rows: &[Row], look: &Look) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, r)| {
            matches!(&r.binding, Binding::Bound { roots, origins }
                if !roots.is_disjoint(&look.roots) && compatible(origins, &look.origin))
        })
        .map(|(i, _)| i)
        .collect()
}

/// The provisional project that is this checkout: its key is the git dir, the folder or the origin.
fn provisional_of(rows: &[Row], look: &Look) -> Option<usize> {
    rows.iter().position(|r| {
        matches!(&r.binding, Binding::Provisional { key, .. }
            if *key == look.key || *key == look.top || look.origin.as_ref() == Some(key))
    })
}

fn push(rows: &mut Vec<Row>, id: String, binding: Binding, seen: &[&str]) -> usize {
    rows.push(Row {
        id,
        binding,
        checkouts: seen.iter().map(|s| (*s).to_owned()).collect(),
    });
    rows.len() - 1
}

/// The one transition of the project table: SEEN moves ROWS and the index of the project it is in comes back. A new
/// project takes the id MINT makes. Total and idempotent: the same look again changes nothing. Rows are never removed,
/// an id never changes, a bound project never becomes provisional, and its roots only grow.
pub fn apply(
    rows: &mut Vec<Row>,
    seen: &Seen,
    mint: &mut dyn FnMut() -> String,
) -> Result<usize, Refused> {
    match seen {
        Seen::Folder { path } => {
            if let Some(i) = rows
                .iter()
                .position(|r| matches!(&r.binding, Binding::Provisional { key, .. } if key == path))
            {
                rows[i].binding = Binding::Provisional {
                    key: path.clone(),
                    why: Why::NoGit,
                };
                return Ok(i);
            }
            Ok(push(
                rows,
                mint(),
                Binding::Provisional {
                    key: path.clone(),
                    why: Why::NoGit,
                },
                &[path],
            ))
        }
        Seen::Unavailable { path } => {
            // a place already known stays what it is: git being slow changes nothing
            if let Some(i) = rows.iter().position(|r| {
                r.checkouts.contains(path)
                    || matches!(&r.binding, Binding::Provisional { key, .. } if key == path)
            }) {
                return Ok(i);
            }
            Ok(push(
                rows,
                mint(),
                Binding::Provisional {
                    key: path.clone(),
                    why: Why::GitUnavailable,
                },
                &[path],
            ))
        }
        Seen::Repo(look) => {
            let places = [look.key.as_str(), look.top.as_str()];
            if let Some(why) = look.why() {
                let key = match (why, &look.origin) {
                    (Why::Shallow, Some(o)) => o.clone(),
                    _ => look.key.clone(),
                };
                let i = match provisional_of(rows, look) {
                    Some(i) => i,
                    None => push(
                        rows,
                        mint(),
                        Binding::Provisional {
                            key: key.clone(),
                            why,
                        },
                        &places,
                    ),
                };
                if let Binding::Provisional { why: w, .. } = &mut rows[i].binding {
                    *w = why;
                }
                rows[i]
                    .checkouts
                    .extend(places.iter().map(|p| (*p).to_owned()));
                return Ok(i);
            }
            let i = if let Some(i) = same_clone(rows, look) {
                i
            } else {
                match matches(rows, look).as_slice() {
                    [i] => *i,
                    [] => match provisional_of(rows, look) {
                        // the first full look at a provisional project binds it in place: its id is kept
                        Some(i) => {
                            rows[i].binding = Binding::Bound {
                                roots: BTreeSet::new(),
                                origins: BTreeSet::new(),
                            };
                            i
                        }
                        None => push(
                            rows,
                            mint(),
                            Binding::Bound {
                                roots: BTreeSet::new(),
                                origins: BTreeSet::new(),
                            },
                            &places,
                        ),
                    },
                    many => {
                        return Err(Refused::Ambiguous(
                            many.iter().map(|i| rows[*i].id.clone()).collect(),
                        ));
                    }
                }
            };
            if let Binding::Bound { roots, origins } = &mut rows[i].binding {
                roots.extend(look.roots.iter().cloned());
                origins.extend(look.origin.iter().cloned());
            }
            // a checkout is in one project: a place another row held from an earlier guess (a shallow clone put with its
            // origin's project, whose history then proved to be another) is that row's no more
            for (j, other) in rows.iter_mut().enumerate() {
                if j != i && matches!(other.binding, Binding::Bound { .. }) {
                    other.checkouts.retain(|c| !places.contains(&c.as_str()));
                }
            }
            // and a provisional project that just bound, at another place, keeps only the places no bound project holds
            let held: BTreeSet<String> = rows
                .iter()
                .enumerate()
                .filter(|(j, r)| *j != i && matches!(r.binding, Binding::Bound { .. }))
                .flat_map(|(_, r)| r.checkouts.iter().cloned())
                .collect();
            rows[i].checkouts.retain(|c| !held.contains(c));
            rows[i]
                .checkouts
                .extend(places.iter().map(|p| (*p).to_owned()));
            Ok(i)
        }
    }
}

/// The row [`apply`] would answer for SEEN, without changing ROWS: what a reader asks. None when SEEN is in no project
/// yet, or is refused.
pub fn find(rows: &[Row], seen: &Seen) -> Option<usize> {
    let mut copy = rows.to_vec();
    let before = copy.len();
    let mut never = || "-".to_owned();
    match apply(&mut copy, seen, &mut never) {
        Ok(i) if i < before => Some(i),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn look(key: &str, top: &str, origin: Option<&str>, roots: &[&str], shallow: bool) -> Seen {
        Seen::Repo(Look {
            key: key.into(),
            top: top.into(),
            origin: origin.map(String::from),
            roots: roots.iter().map(|r| (*r).to_owned()).collect(),
            shallow,
        })
    }

    fn minter() -> impl FnMut() -> String {
        let mut n = 0u32;
        move || {
            n += 1;
            format!("p{n:012x}")
        }
    }

    #[test]
    fn a_moved_checkout_keeps_its_project() {
        let mut rows = Vec::new();
        let mut mint = minter();
        let at = look("/a/.git", "/a", Some("x/r"), &["r1"], false);
        let i = apply(&mut rows, &at, &mut mint).unwrap();
        let moved = look("/b/.git", "/b", Some("x/r"), &["r1"], false);
        assert_eq!(apply(&mut rows, &moved, &mut mint), Ok(i));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].checkouts.len(), 4, "both places are the project's");
    }

    #[test]
    fn two_clones_of_one_origin_share_a_project_and_a_fork_is_another() {
        let mut rows = Vec::new();
        let mut mint = minter();
        let one = apply(
            &mut rows,
            &look("/1/.git", "/1", Some("x/r"), &["r1"], false),
            &mut mint,
        );
        let two = apply(
            &mut rows,
            &look("/2/.git", "/2", Some("x/r"), &["r1"], false),
            &mut mint,
        );
        assert_eq!(one, two);
        let fork = apply(
            &mut rows,
            &look("/3/.git", "/3", Some("y/fork"), &["r1"], false),
            &mut mint,
        )
        .unwrap();
        assert_ne!(
            Ok(fork),
            one,
            "a fork with another origin is another project"
        );
        assert_eq!(rows.len(), 2);
        // never merged: the fork stays itself when seen again
        assert_eq!(
            apply(
                &mut rows,
                &look("/3/.git", "/3", Some("y/fork"), &["r1"], false),
                &mut mint
            ),
            Ok(fork)
        );
    }

    #[test]
    fn an_orphan_branch_adds_a_root_and_keeps_the_id() {
        let mut rows = Vec::new();
        let mut mint = minter();
        let i = apply(
            &mut rows,
            &look("/a/.git", "/a", None, &["r1"], false),
            &mut mint,
        )
        .unwrap();
        let grown = look("/a/.git", "/a", None, &["r1", "r2"], false);
        assert_eq!(apply(&mut rows, &grown, &mut mint), Ok(i));
        let Binding::Bound { roots, .. } = &rows[i].binding else {
            panic!("bound")
        };
        assert_eq!(roots.len(), 2);
        // a clone that has only the new root still maps to it
        let other = look("/b/.git", "/b", None, &["r2"], false);
        assert_eq!(apply(&mut rows, &other, &mut mint), Ok(i));
    }

    #[test]
    fn a_shallow_clone_is_provisional_with_its_reason_and_binds_in_place_once_whole() {
        let mut rows = Vec::new();
        let mut mint = minter();
        let full = apply(
            &mut rows,
            &look("/f/.git", "/f", Some("x/r"), &["r1"], false),
            &mut mint,
        )
        .unwrap();
        let s = look("/s/.git", "/s", Some("x/r"), &["g1"], true);
        let i = apply(&mut rows, &s, &mut mint).unwrap();
        assert_ne!(i, full, "a graft point is never matched");
        assert!(matches!(
            rows[i].binding,
            Binding::Provisional {
                why: Why::Shallow,
                ..
            }
        ));
        let id = rows[i].id.clone();
        // unshallowed: its roots are the history's, it maps to the bound project, and the provisional stays as it was
        let whole = look("/s/.git", "/s", Some("x/r"), &["r1"], false);
        assert_eq!(apply(&mut rows, &whole, &mut mint), Ok(full));
        assert_eq!(rows[i].id, id);
    }

    #[test]
    fn a_checkout_with_no_commit_binds_in_place_at_its_first_one() {
        let mut rows = Vec::new();
        let mut mint = minter();
        let empty = look("/n/.git", "/n", None, &[], false);
        let i = apply(&mut rows, &empty, &mut mint).unwrap();
        assert!(matches!(
            rows[i].binding,
            Binding::Provisional {
                why: Why::NoCommit,
                ..
            }
        ));
        let id = rows[i].id.clone();
        let first = look("/n/.git", "/n", None, &["r9"], false);
        assert_eq!(apply(&mut rows, &first, &mut mint), Ok(i));
        assert_eq!(rows[i].id, id);
        assert!(matches!(rows[i].binding, Binding::Bound { .. }));
    }

    #[test]
    fn a_folder_that_is_not_a_repository_is_keyed_by_its_path() {
        let mut rows = Vec::new();
        let mut mint = minter();
        let a = apply(
            &mut rows,
            &Seen::Folder {
                path: "/p/a".into(),
            },
            &mut mint,
        )
        .unwrap();
        let b = apply(
            &mut rows,
            &Seen::Folder {
                path: "/p/b".into(),
            },
            &mut mint,
        )
        .unwrap();
        assert_ne!(a, b);
        assert_eq!(
            apply(
                &mut rows,
                &Seen::Folder {
                    path: "/p/a".into()
                },
                &mut mint
            ),
            Ok(a)
        );
        assert!(matches!(
            rows[a].binding,
            Binding::Provisional {
                why: Why::NoGit,
                ..
            }
        ));
    }

    #[test]
    fn two_matches_are_refused_and_name_both() {
        let mut rows = Vec::new();
        let mut mint = minter();
        apply(
            &mut rows,
            &look("/1/.git", "/1", Some("x"), &["r1"], false),
            &mut mint,
        )
        .unwrap();
        apply(
            &mut rows,
            &look("/2/.git", "/2", Some("x"), &["r2"], false),
            &mut mint,
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        // a history that joins both roots, seen at a place neither knows
        let both = look("/3/.git", "/3", Some("x"), &["r1", "r2"], false);
        let Err(Refused::Ambiguous(ids)) = apply(&mut rows, &both, &mut mint) else {
            panic!("ambiguous");
        };
        assert_eq!(ids.len(), 2);
        assert_eq!(rows.len(), 2, "nothing is merged and nothing is made");
    }

    #[test]
    fn find_reads_without_writing() {
        let mut rows = Vec::new();
        let mut mint = minter();
        let seen = look("/a/.git", "/a", None, &["r1"], false);
        assert_eq!(find(&rows, &seen), None);
        let i = apply(&mut rows, &seen, &mut mint).unwrap();
        let before = rows.clone();
        assert_eq!(find(&rows, &seen), Some(i));
        assert_eq!(rows, before);
    }

    fn is_transient(s: &Seen) -> bool {
        match s {
            Seen::Unavailable { .. } => true,
            Seen::Repo(l) => l.why().is_some(),
            Seen::Folder { .. } => false,
        }
    }

    #[derive(Clone, Debug)]
    enum Event {
        Folder(u8),
        Unavailable(u8),
        /// A clone at git dir `key`. Its history has the root `key`, and (`joined`) the next key's too: neighbouring
        /// clones share a root, and a clone's own history only grows, as a real one does.
        Repo {
            key: u8,
            origin: Option<u8>,
            joined: bool,
            empty: bool,
            shallow: bool,
        },
        /// The hub restarts: the table is read back from its entities' data.
        Restart,
    }

    fn event() -> impl Strategy<Value = Event> {
        prop_oneof![
            1 => (0u8..3).prop_map(Event::Folder),
            1 => (0u8..4).prop_map(Event::Unavailable),
            1 => Just(Event::Restart),
            7 => (
                0u8..4,
                proptest::option::of(0u8..2),
                proptest::bool::ANY,
                proptest::bool::weighted(0.1),
                proptest::bool::weighted(0.15),
            )
                .prop_map(|(key, origin, joined, empty, shallow)| Event::Repo { key, origin, joined, empty, shallow }),
        ]
    }

    fn seen_of(e: &Event) -> Option<Seen> {
        Some(match e {
            Event::Folder(n) => Seen::Folder {
                path: format!("/f{n}"),
            },
            Event::Unavailable(n) => Seen::Unavailable {
                path: format!("/t{n}"),
            },
            Event::Repo {
                key,
                origin,
                joined,
                empty,
                shallow,
            } => Seen::Repo(Look {
                key: format!("/k{key}/.git"),
                top: format!("/t{key}"),
                origin: origin.map(|o| format!("origin{o}")),
                roots: match (*empty, *shallow) {
                    (true, _) => BTreeSet::new(),
                    // a graft point: it looks like a root and is not one
                    (false, true) => BTreeSet::from([format!("graft{key}")]),
                    (false, false) => {
                        let mut roots = BTreeSet::from([format!("root{key}")]);
                        if *joined {
                            roots.insert(format!("root{}", key + 1));
                        }
                        roots
                    }
                },
                shallow: *shallow,
            }),
            Event::Restart => return None,
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(200))]

        /// Random looks, restarts included, against the table: every provisional project has a reason, an id never
        /// changes and is never reused, a bound project stays bound and its roots only grow, the same look again
        /// changes nothing, a restart reads the same table back, and a look that mapped to a project later maps to it or
        /// is refused as ambiguous with it named, never to another.
        #[test]
        fn project_table_property(events in proptest::collection::vec(event(), 1..40)) {
            let mut rows: Vec<Row> = Vec::new();
            let mut mint = minter();
            let mut placed: Vec<(Seen, String)> = Vec::new();
            for e in &events {
                let Some(seen) = seen_of(e) else {
                    let back: Vec<Row> = rows
                        .iter()
                        .map(|r| Row::from_data(&r.id, &r.to_data()).expect("a row reads back"))
                        .collect();
                    prop_assert_eq!(&back, &rows, "a restart reads the same table");
                    rows = back;
                    continue;
                };
                let before = rows.clone();
                let got = apply(&mut rows, &seen, &mut mint);
                // rows are never removed, an id never changes
                prop_assert!(rows.len() >= before.len());
                for (b, a) in before.iter().zip(&rows) {
                    prop_assert_eq!(&b.id, &a.id);
                    match (&b.binding, &a.binding) {
                        (Binding::Bound { roots: r0, .. }, Binding::Bound { roots: r1, .. }) => {
                            prop_assert!(r0.is_subset(r1), "roots only grow")
                        }
                        (Binding::Bound { .. }, Binding::Provisional { .. }) => {
                            prop_assert!(false, "a bound project never becomes provisional")
                        }
                        _ => {}
                    }
                }
                let mut ids: Vec<&String> = rows.iter().map(|r| &r.id).collect();
                ids.sort();
                ids.dedup();
                prop_assert_eq!(ids.len(), rows.len(), "ids are unique");
                for r in &rows {
                    if let Binding::Provisional { key, .. } = &r.binding {
                        prop_assert!(!key.is_empty(), "a provisional project has its key and its reason");
                    }
                }
                match got {
                    Ok(i) => {
                        // idempotent
                        let settled = rows.clone();
                        prop_assert_eq!(apply(&mut rows, &seen, &mut mint), Ok(i));
                        prop_assert_eq!(&rows, &settled);
                        // a read finds the same project
                        prop_assert_eq!(find(&rows, &seen), Some(i));
                        placed.push((seen, rows[i].id.clone()));
                    }
                    Err(Refused::Ambiguous(ids)) => {
                        prop_assert!(ids.len() >= 2);
                        prop_assert_eq!(&rows, &before, "a refused look changes nothing");
                    }
                }
                // what was placed stays with its project
                for (s, id) in &placed {
                    // a look that is provisional or could not be answered is not a promise: its place may be
                    // known better later (it binds, to its own project, or to the one it turns out to be in)
                    if is_transient(s) {
                        continue;
                    }
                    let mut copy = rows.clone();
                    match apply(&mut copy, s, &mut minter()) {
                        Ok(i) => prop_assert_eq!(&copy[i].id, id),
                        Err(Refused::Ambiguous(ids)) => prop_assert!(ids.contains(id)),
                    }
                }
            }
        }
    }
}
