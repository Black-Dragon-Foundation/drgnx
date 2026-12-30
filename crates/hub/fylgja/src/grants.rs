//! The grants of one session, "Allow in this chat" (docs/develop/coordination.md "Always grants"): the hub's own, and
//! never the agent's rule. The agent gets "allow once" each time, so each later step still comes to the hub: the hooks
//! and the matrix see it, the grant answers only what the matrix would ask, and the step has its record. Each grant is
//! a record `always:<session>:<key>` (written as `("hub", Class::System)`) and a row here. The key names the request:
//! the tool call's kind and a hash of what it asks. [`covers`] alone says what a grant is for. Taking a grant back
//! marks it revoked; from then on the hub asks again for a step it covers, whatever the matrix says.

use runstav::methods::agents::{AgentRule, Grant, Revoked};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// A session's grants, oldest first.
#[derive(Default)]
pub struct Ledger {
    rows: Mutex<Vec<Grant>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    saman::lock(m)
}

/// FNV-1a of TEXT in hex: a short, stable name for a title.
fn hash(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// A step that asks, as a grant reads it.
#[derive(Clone, Debug, Default)]
pub struct Step {
    /// The tool call's kind (`edit`, `execute`, …; `other` when it has none).
    pub kind: String,
    pub title: Option<String>,
    /// The tool's raw input (null when the request has none).
    pub input: Value,
    /// The files it names.
    pub paths: Vec<PathBuf>,
}

impl Step {
    /// Whether this step changes files.
    pub fn changes_files(&self) -> bool {
        FILE_CHANGES.contains(&self.kind.as_str())
    }

    /// Whether this is a command that always asks: one of the list ([`crate::command`]), or one whose text the request
    /// does not give.
    pub fn always_asks(&self) -> bool {
        self.kind == "execute"
            && self
                .input
                .get("command")
                .and_then(Value::as_str)
                .is_none_or(crate::command::always_asks)
    }
}

/// The kinds of the tools that change a file.
const FILE_CHANGES: [&str; 3] = ["edit", "delete", "move"];

/// The name of STEP's request: its kind and a hash of what it asks. A command is its whole text and nothing else (an
/// agent's words about it change from call to call); any other step is its title and its input.
pub fn key_of(step: &Step) -> String {
    let command = step
        .input
        .get("command")
        .and_then(Value::as_str)
        .filter(|_| step.kind == "execute");
    let asked = match command {
        Some(c) => c.to_owned(),
        None => format!("{}\n{}", step.title.as_deref().unwrap_or(""), step.input),
    };
    format!("{}-{}", step.kind, hash(&asked))
}

/// Whether GRANT is for STEP of a chat whose project folder is FOLDER: the one place that says what "Allow in this
/// chat" covers. The same request again; and, for a grant given on a change of a file, each change of files inside
/// FOLDER by the agent's edit tools. Never a command that always asks.
pub fn covers(grant: &Grant, step: &Step, folder: &Path) -> bool {
    !step.always_asks() && matches(grant, step, folder)
}

/// Whether STEP is of the kind that GRANT was given on: what a revoke asks about again.
fn matches(grant: &Grant, step: &Step, folder: &Path) -> bool {
    let change = |kind: &str| FILE_CHANGES.contains(&kind);
    // a path with `..` in it can leave the folder that it starts with
    let inside =
        |p: &PathBuf| p.starts_with(folder) && !p.components().any(|c| c == Component::ParentDir);
    grant.key == key_of(step)
        || (change(&grant.tool)
            && change(&step.kind)
            && !step.paths.is_empty()
            && step.paths.iter().all(inside))
}

impl Ledger {
    /// The user gave SESSION an "Allow in this chat" on a request for STEP (answered on CARD) at AT: the grant, new,
    /// or the earlier one for the same key given again (no longer revoked).
    pub fn record(&self, session: &str, step: &Step, card: Option<i64>, at: f64) -> Grant {
        let key = key_of(step);
        let id = format!("always:{session}:{key}");
        let mut rows = lock(&self.rows);
        if let Some(g) = rows.iter_mut().find(|g| g.id == id) {
            g.revoked = false;
            g.at = at;
            g.card = card.or(g.card);
            return g.clone();
        }
        let g = Grant {
            id,
            session: session.to_owned(),
            tool: step.kind.clone(),
            key,
            title: step.title.clone(),
            card,
            at,
            revoked: false,
        };
        rows.push(g.clone());
        g
    }

    /// The ledger as the session's records keep it (ROWS, read back at its launch): what it lists and refuses from now
    /// on.
    pub fn restore(&self, rows: Vec<Grant>) {
        *lock(&self.rows) = rows;
    }

    /// Every grant, revoked ones too, oldest first.
    pub fn list(&self) -> Vec<Grant> {
        lock(&self.rows).clone()
    }

    /// Take grant ID back: the revoked grant; an error (its reason) when the session has no such grant, or it was
    /// revoked already. It holds at once: the agent has no rule of its own, so no restart is needed.
    pub fn revoke(&self, id: &str) -> villa::Result<(Grant, Revoked)> {
        let mut rows = lock(&self.rows);
        let g = rows
            .iter_mut()
            .find(|g| g.id == id)
            .ok_or_else(|| villa::Error::invalid(format!("this session has no grant {id}")))?;
        if g.revoked {
            return Err(villa::Error::invalid(format!(
                "grant {id} is revoked already"
            )));
        }
        g.revoked = true;
        let out = Revoked {
            grant: id.to_owned(),
            agent_rule: AgentRule::Cleared,
            restart: false,
        };
        Ok((g.clone(), out))
    }

    /// Whether a grant that holds covers STEP of a chat in FOLDER.
    pub fn allows(&self, step: &Step, folder: &Path) -> bool {
        lock(&self.rows)
            .iter()
            .any(|g| !g.revoked && covers(g, step, folder))
    }

    /// Whether STEP was covered by a grant that was taken back, and no other covers it: the hub then asks, whatever
    /// the matrix says.
    pub fn asks_again(&self, step: &Step, folder: &Path) -> bool {
        !self.allows(step, folder)
            && lock(&self.rows)
                .iter()
                .any(|g| g.revoked && matches(g, step, folder))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool(kind: &str, title: &str) -> Step {
        Step {
            kind: kind.to_owned(),
            title: Some(title.to_owned()),
            ..Step::default()
        }
    }

    fn command(text: &str, words: &str) -> Step {
        Step {
            input: json!({"command": text, "description": words}),
            ..tool("execute", text)
        }
    }

    fn change(kind: &str, path: &str) -> Step {
        Step {
            paths: vec![PathBuf::from(path)],
            input: json!({"file_path": path}),
            ..tool(kind, &format!("{kind} {path}"))
        }
    }

    #[test]
    fn a_grant_on_a_file_change_covers_the_file_changes_in_the_folder() {
        let folder = Path::new("/p");
        let l = Ledger::default();
        l.record("s1", &change("edit", "/p/a.rs"), None, 1.0);
        for kind in ["edit", "delete", "move"] {
            assert!(l.allows(&change(kind, "/p/deep/b.rs"), folder), "{kind}");
        }
        for outside in ["/q/b.rs", "/p/../q/b.rs", "b.rs", "/pp/b.rs"] {
            assert!(!l.allows(&change("edit", outside), folder), "{outside}");
        }
        // a change that names no file, a command, and another tool are not covered
        assert!(!l.allows(&tool("edit", "edit something"), folder));
        assert!(!l.allows(&command("rm /p/a.rs", ""), folder));
        assert!(!l.allows(&tool("other", "mcp__x"), folder));
    }

    #[test]
    fn a_command_is_the_same_only_with_its_whole_text() {
        let folder = Path::new("/p");
        let l = Ledger::default();
        l.record("s1", &command("cargo test", "Run the tests"), None, 1.0);
        assert!(l.allows(&command("cargo test", "Test again"), folder));
        assert!(!l.allows(&command("cargo test -p x", "Run the tests"), folder));
        // what the agent calls the call is not the command
        let same_title = Step {
            input: json!({"command": "cargo test -p x"}),
            ..tool("execute", "cargo test")
        };
        assert!(!l.allows(&same_title, folder));
        // and a command grant covers no file change
        assert!(!l.allows(&change("edit", "/p/a.rs"), folder));
    }

    #[test]
    fn a_grant_names_the_kind_and_the_title() {
        let l = Ledger::default();
        let g = l.record("s1", &tool("edit", "Edit a.rs"), Some(7), 10.0);
        assert!(g.id.starts_with("always:s1:edit-"));
        assert_eq!(
            (g.tool.as_str(), g.card, g.revoked),
            ("edit", Some(7), false)
        );
        // the same step again is the same grant; another title is another
        let again = l.record("s1", &tool("edit", "Edit a.rs"), None, 11.0);
        assert_eq!(
            (again.id.as_str(), again.card, again.at),
            (g.id.as_str(), Some(7), 11.0)
        );
        l.record("s1", &tool("edit", "Edit b.rs"), None, 12.0);
        assert_eq!(l.list().len(), 2);
    }

    #[test]
    fn no_grant_covers_a_command_that_always_asks() {
        let run = |input: Value| Step {
            kind: "execute".into(),
            input,
            ..Step::default()
        };
        for input in [
            serde_json::json!({"command": "git reset --hard"}),
            serde_json::json!({"command": "ls && sudo x"}),
            serde_json::json!({"command": ["ls"]}),
            Value::Null,
        ] {
            let step = run(input);
            let ledger = Ledger::default();
            let grant = ledger.record("a1", &step, None, 1.0);
            assert!(step.always_asks(), "{step:?}");
            assert!(!covers(&grant, &step, Path::new("/p")), "{step:?}");
            // an old grant that is revoked still makes the hub ask
            assert!(ledger.revoke(&grant.id).is_ok());
            assert!(ledger.asks_again(&step, Path::new("/p")), "{step:?}");
        }
        assert!(!run(serde_json::json!({"command": "cargo test"})).always_asks());
    }

    #[test]
    fn revoking_asks_again_for_a_matching_step_only() {
        let l = Ledger::default();
        let folder = Path::new("/p");
        let t = command("cargo test", "");
        let g = l.record("s1", &t, None, 1.0);
        assert!(l.allows(&t, folder) && !l.asks_again(&t, folder));
        let (done, out) = l.revoke(&g.id).unwrap();
        assert!(done.revoked);
        assert_eq!((out.agent_rule, out.restart), (AgentRule::Cleared, false));
        assert!(!l.allows(&t, folder) && l.asks_again(&t, folder));
        assert!(!l.asks_again(&command("cargo build", ""), folder));
        // taken back twice, or never given, is a refusal with its reason
        assert!(
            l.revoke(&g.id)
                .unwrap_err()
                .message()
                .contains("revoked already")
        );
        assert!(
            l.revoke("always:s1:none")
                .unwrap_err()
                .message()
                .contains("no grant")
        );
        // giving it again lifts the revoke
        l.record("s1", &t, None, 2.0);
        assert!(l.allows(&t, folder));
    }

    /// F4: a ledger restored from the session's records lists its grants, and a revoked one still asks.
    #[test]
    fn a_restored_ledger_keeps_its_revokes() {
        let before = Ledger::default();
        let t = command("cargo test", "");
        let g = before.record("s1", &t, None, 1.0);
        before.revoke(&g.id).unwrap();
        before.record("s1", &tool("edit", "Edit a.rs"), None, 2.0);
        let after = Ledger::default();
        after.restore(before.list());
        assert_eq!(after.list(), before.list());
        assert!(
            after.asks_again(&t, Path::new("/p")),
            "the revoke survives the restart"
        );
    }
}
