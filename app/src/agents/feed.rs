//! The one copy of the hub's agents in the editor (docs/develop/agents-panel.md): the rows of the open project, and how many
//! agents of the other projects need the user. All windows read it. Its writer is the UI thread: the bus says which
//! agents changed, the editor asks for the rows of those, and the answer comes in here. A row that is older than the
//! one that is here never replaces it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use runstav::methods::agent_rows::{AgentRow, Elsewhere, Rows};

/// So many agents are asked for by name at most: for more of them, all rows are read.
const MOST: usize = 256;

/// What is not read yet.
#[derive(Clone, Debug, Default, PartialEq)]
enum Wants {
    #[default]
    Nothing,
    These(BTreeSet<String>),
    All,
}

impl Wants {
    fn add(&mut self, more: Wants) {
        *self = match (std::mem::take(self), more) {
            (Wants::All, _) | (_, Wants::All) => Wants::All,
            (Wants::Nothing, w) | (w, Wants::Nothing) => w,
            (Wants::These(mut a), Wants::These(b)) => {
                a.extend(b);
                if a.len() > MOST {
                    Wants::All
                } else {
                    Wants::These(a)
                }
            }
        };
    }
}

/// A question to the hub: its number, and the agents it is about (none: all of the project).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Ask {
    pub number: u64,
    pub ids: Option<Vec<String>>,
}

/// What an answer did.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Taken {
    /// It is no answer to the question that waits, or it is too old.
    Nothing,
    /// The rows are other ones now.
    Rows,
    /// The hub did not answer.
    Failed(String),
}

/// The agents of the project at ROOT.
pub(crate) struct Feed {
    root: PathBuf,
    /// Follows the bus store `agents`; it ends with the feed.
    pub(super) watch: Option<saman::Task<()>>,
    /// The life of the hub that the rows are of, and their version in it.
    instance: String,
    version: u64,
    rows: BTreeMap<String, AgentRow>,
    others: Vec<Elsewhere>,
    /// The id that the hub's records have for the project.
    project: Option<String>,
    /// All rows were read once.
    read: bool,
    /// Another number after each change of the rows.
    revision: u64,
    wants: Wants,
    flight: Option<(u64, Wants)>,
    /// The last question got no answer: the next one goes with the next event, not at once.
    held: bool,
    /// The connection that the rows are read on.
    connection: u64,
}

impl Feed {
    pub(super) fn new(root: PathBuf, connection: u64) -> Feed {
        Feed {
            root,
            watch: None,
            instance: String::new(),
            version: 0,
            rows: BTreeMap::new(),
            others: Vec::new(),
            project: None,
            read: false,
            revision: 0,
            wants: Wants::All,
            flight: None,
            held: false,
            connection,
        }
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn project(&self) -> Option<&str> {
        self.project.as_deref()
    }

    /// Whether the rows were read: before that, nobody knows if there is an agent.
    pub(super) fn read(&self) -> bool {
        self.read
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision
    }

    pub(super) fn rows(&self) -> impl Iterator<Item = &AgentRow> {
        self.rows.values()
    }

    pub(super) fn row(&self, session: &str) -> Option<&AgentRow> {
        self.rows.get(session)
    }

    /// The other projects that have an agent that needs the user, the one with the most first.
    pub(super) fn others(&self) -> Vec<&Elsewhere> {
        let mut some: Vec<&Elsewhere> = self.others.iter().filter(|o| o.needs_you > 0).collect();
        some.sort_by(|a, b| {
            let most = b.needs_you.cmp(&a.needs_you);
            most.then_with(|| a.folder.cmp(&b.folder))
        });
        some
    }

    /// The bus says that the agents IDS changed.
    pub(super) fn changed(&mut self, ids: BTreeSet<String>) {
        if !ids.is_empty() {
            let more = if ids.len() > MOST {
                Wants::All
            } else {
                Wants::These(ids)
            };
            self.wants.add(more);
            self.held = false;
        }
    }

    /// Nobody can say what changed.
    pub(super) fn all(&mut self) {
        self.wants = Wants::All;
        self.held = false;
    }

    /// The link answers on connection NOW. On another one than before, all rows are read again, and an answer of the old
    /// one is none.
    pub(super) fn connected(&mut self, now: u64) {
        if std::mem::replace(&mut self.connection, now) != now {
            self.flight = None;
            self.all();
        }
    }

    /// The next question, with the number that LAST gives it; none while one is on its way or nothing is wanted.
    pub(super) fn next(&mut self, last: &mut u64) -> Option<Ask> {
        if self.flight.is_some() || self.held || self.wants == Wants::Nothing {
            return None;
        }
        let wants = std::mem::take(&mut self.wants);
        *last += 1;
        let ids = match &wants {
            Wants::These(ids) => Some(ids.iter().cloned().collect()),
            Wants::Nothing | Wants::All => None,
        };
        self.flight = Some((*last, wants));
        Some(Ask { number: *last, ids })
    }

    /// The ANSWER to the question NUMBER.
    pub(super) fn answered(&mut self, number: u64, answer: &Result<Rows, String>) -> Taken {
        let Some((_, asked)) = self.flight.take_if(|(n, _)| *n == number) else {
            return Taken::Nothing;
        };
        let answer = match answer {
            Ok(rows) => rows,
            Err(why) => {
                self.wants.add(asked);
                self.held = true;
                return Taken::Failed(why.clone());
            }
        };
        let same = self.instance == answer.instance;
        if same && answer.version < self.version {
            // what is here is newer: the hub is asked again
            self.wants.add(asked);
            return Taken::Nothing;
        }
        match asked {
            // a part of the rows of another life of the hub says nothing of the others
            Wants::These(_) if !same => {
                self.wants = Wants::All;
                return Taken::Nothing;
            }
            // an agent that has no row left the project
            Wants::These(ids) => self.rows.retain(|id, _| !ids.contains(id)),
            Wants::Nothing | Wants::All => self.rows.clear(),
        }
        for row in &answer.rows {
            self.rows.insert(row.id.clone(), row.clone());
        }
        self.others.clone_from(&answer.others);
        self.project.clone_from(&answer.project);
        self.instance.clone_from(&answer.instance);
        self.version = answer.version;
        self.read = true;
        self.revision += 1;
        Taken::Rows
    }
}

#[cfg(test)]
mod tests;
