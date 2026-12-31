//! The one copy of the outline of the open project in the editor (docs/develop/work-space.md). Its writer is the UI
//! thread: the bus says which names of the store `records` changed, the editor asks `tasks/outline` for those, and the
//! answer comes in here. One read is on its way at a time, and an older answer is dropped.

use std::collections::BTreeSet;

use runstav::methods::tasks::{OutlineAnswer, TypeCount};

use super::state::Tree;

/// So many names are asked for at most: for more of them, the outline is read whole.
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

/// A question to the hub.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Ask {
    pub number: u64,
    pub ids: Option<Vec<String>>,
    pub cursor: Option<String>,
}

/// What an answer did.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Taken {
    Nothing,
    Rows,
    Failed(String),
}

/// The bus names that can change the outline.
fn counts(id: &str) -> bool {
    ["task:", "plan:", "spec:", "merge:", "row:link:"]
        .iter()
        .any(|p| id.starts_with(p))
}

pub(super) struct Feed {
    /// The project's id.
    pub project: String,
    pub tree: Tree,
    pub types: Vec<TypeCount>,
    version: u64,
    /// The outline was read once.
    pub read: bool,
    pub revision: u64,
    wants: Wants,
    flight: Option<(u64, Wants)>,
    /// The pages of a whole read that came already.
    pages: Tree,
    cursor: Option<String>,
    held: bool,
    connection: u64,
}

impl Feed {
    pub(super) fn new(project: String, connection: u64) -> Feed {
        Feed {
            project,
            tree: Tree::default(),
            types: Vec::new(),
            version: 0,
            read: false,
            revision: 0,
            wants: Wants::All,
            flight: None,
            pages: Tree::default(),
            cursor: None,
            held: false,
            connection,
        }
    }

    /// The bus says that the records IDS changed; names that cannot touch the outline are left out.
    pub(super) fn changed(&mut self, ids: impl IntoIterator<Item = String>) {
        let ids: BTreeSet<String> = ids.into_iter().filter(|i| counts(i)).collect();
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

    pub(super) fn all(&mut self) {
        self.wants = Wants::All;
        self.held = false;
    }

    pub(super) fn connected(&mut self, now: u64) {
        if std::mem::replace(&mut self.connection, now) != now {
            self.flight = None;
            self.cursor = None;
            self.all();
        }
    }

    /// The next question, with the number that LAST gives it; none while one is on its way or nothing is wanted.
    pub(super) fn next(&mut self, last: &mut u64) -> Option<Ask> {
        if self.flight.is_some() || self.held {
            return None;
        }
        let cursor = self.cursor.take();
        let wants = if cursor.is_some() {
            Wants::All
        } else {
            std::mem::take(&mut self.wants)
        };
        if wants == Wants::Nothing {
            return None;
        }
        if cursor.is_none() {
            self.pages = Tree::default();
        }
        *last += 1;
        let ids = match &wants {
            Wants::These(ids) => Some(ids.iter().cloned().collect()),
            Wants::Nothing | Wants::All => None,
        };
        self.flight = Some((*last, wants));
        Some(Ask {
            number: *last,
            ids,
            cursor,
        })
    }

    pub(super) fn answered(
        &mut self,
        number: u64,
        answer: &Result<OutlineAnswer, String>,
    ) -> Taken {
        let Some((_, asked)) = self.flight.take_if(|(n, _)| *n == number) else {
            return Taken::Nothing;
        };
        let answer = match answer {
            Ok(a) => a,
            Err(why) => {
                self.wants.add(asked);
                self.held = true;
                return Taken::Failed(why.clone());
            }
        };
        if answer.version < self.version {
            self.wants.add(asked);
            return Taken::Nothing;
        }
        if answer.whole {
            self.wants = Wants::All;
            return Taken::Nothing;
        }
        match asked {
            Wants::These(_) => {
                for gone in answer.gone.iter() {
                    self.tree.rows.remove(gone);
                }
                for row in answer.rows.iter() {
                    self.tree.put(row.clone());
                }
            }
            Wants::Nothing | Wants::All => {
                for row in answer.rows.iter() {
                    self.pages.put(row.clone());
                }
                if let Some(next) = &answer.next {
                    self.cursor = serde_json::to_value(next)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned));
                    return Taken::Nothing;
                }
                self.tree = std::mem::take(&mut self.pages);
            }
        }
        if let Some(types) = &answer.types {
            self.types = types.iter().cloned().collect();
        }
        self.version = answer.version;
        self.read = true;
        self.revision += 1;
        Taken::Rows
    }
}

#[cfg(test)]
mod tests;
