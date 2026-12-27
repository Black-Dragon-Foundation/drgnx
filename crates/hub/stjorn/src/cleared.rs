//! The text that a session is given. A session takes only an [`Out`], and an [`Out`] is made in one of four ways, so the
//! place that writes a text says what the text is:
//!
//! - [`judged`]: a text of the hub that quotes or names records and files ([`Facts`]). The user's deny list is asked
//!   about them here, and the facts go with the text into the session's queue, where the list is asked again right before
//!   the send.
//! - [`Out::fixed`]: the hub's own words, with ids and numbers only.
//! - [`Out::relayed`]: the words of an agent. They are not judged: nobody can know what they quote.
//! - [`Out::user`]: the words of the user.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::host::Host;

/// What a text of the hub comes from: the user's deny list is asked about it again before the text goes to an agent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Facts {
    /// The records whose words or names the text has.
    #[serde(default)]
    pub records: Vec<String>,
    /// The files that the text names or quotes.
    #[serde(default)]
    pub files: Vec<String>,
    /// The folders under which a relative file of `files` lies: it is judged under each.
    #[serde(default)]
    pub roots: Vec<String>,
}

/// A text that may go to a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Out {
    text: String,
    facts: Facts,
}

/// A record's id, a session's id or a number: what may fill a fixed text. A title, a path and a branch name are none: a
/// word with any other sign in it is written as `?`.
#[derive(Clone, Debug)]
pub struct Id(String);

impl Id {
    pub fn record(id: &str) -> Id {
        let plain = !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ":-_#".contains(c));
        Id(if plain { id } else { "?" }.to_owned())
    }

    pub fn number(n: i64) -> Id {
        Id(n.to_string())
    }
}

impl Out {
    /// The words of the user.
    pub fn user(text: String) -> Out {
        Out::free(text)
    }

    /// The hub's own WORDS; each `{}` in them is the next of IDS.
    pub fn fixed(words: &'static str, ids: &[Id]) -> Out {
        let mut ids = ids.iter();
        let mut parts = words.split("{}");
        let mut text = parts.next().unwrap_or_default().to_owned();
        for part in parts {
            text.push_str(ids.next().map_or("?", |i| i.0.as_str()));
            text.push_str(part);
        }
        Out::free(text)
    }

    /// The words TEXT of an agent, or of a job that an agent started.
    pub fn relayed(text: String) -> Out {
        Out::free(text)
    }

    fn free(text: String) -> Out {
        Out {
            text,
            facts: Facts::default(),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The text, and its facts as a session's queue keeps them: none when there is nothing to ask about.
    pub fn into_parts(self) -> (String, Option<Value>) {
        let asked = !self.facts.records.is_empty() || !self.facts.files.is_empty();
        // facts that cannot be written stay as `null`, which is held
        let kept = asked.then(|| serde_json::to_value(self.facts).unwrap_or(Value::Null));
        (self.text, kept)
    }
}

/// A text for a conversation that is not there yet: a fresh session, a fork. Nothing of it reaches a session before
/// [`Draft::judge`], which whoever gives it to the new conversation calls; the queue asks again at the send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    text: String,
    facts: Facts,
    instead: Option<Out>,
}

impl Draft {
    /// TEXT, which comes from FACTS; INSTEAD goes when it is held.
    pub fn new(facts: Facts, text: String, instead: Option<Out>) -> Draft {
        Draft {
            text,
            facts,
            instead,
        }
    }

    /// The draft with the user's MESSAGE after it; held, the message goes alone.
    pub fn followed_by(mut self, message: String) -> Draft {
        self.text = format!("{}\n\n{message}", self.text);
        self.instead = Some(Out::user(message));
        self
    }

    /// What session SID is given: the draft, or when the list keeps it, what goes instead (none: nothing), and the
    /// user gets a card.
    pub async fn judge(self, front: &dyn Host, sid: &str) -> Option<Out> {
        match judged(front, self.facts, self.text).await {
            Some(out) => Some(out),
            None => {
                held_card(front, sid).await;
                self.instead
            }
        }
    }
}

/// Whether the list in force now keeps one of the facts that a queue KEPT with its prompt: held when they cannot be
/// read.
pub async fn held_kept(front: &dyn Host, kept: &Value) -> bool {
    match serde_json::from_value::<Facts>(kept.clone()) {
        Ok(facts) => held_now(front, &facts).await,
        Err(_) => true,
    }
}

/// TEXT, which comes from FACTS, as a session may be given it; none when the deny list keeps one of them from agents, or
/// cannot be asked.
pub async fn judged(front: &dyn Host, facts: Facts, text: String) -> Option<Out> {
    (!held_now(front, &facts).await).then_some(Out { text, facts })
}

/// The folders under which a file that a session at DIR names lies: DIR, and the main checkout of its project, so a
/// worktree's file is judged as the main checkout's file too. None when git cannot say: then the text is held.
pub async fn roots(front: &dyn Host, dir: &Path) -> Option<Vec<String>> {
    let found = norn::project::folder::repo_of(&front.writer().db, dir)
        .await
        .ok()?;
    let mut roots = vec![dir.to_string_lossy().into_owned()];
    if let Some(main) = found.map(|f| f.root)
        && main != dir
    {
        roots.push(main.to_string_lossy().into_owned());
    }
    Some(roots)
}

/// FILES and, for each absolute one under a root, its path from that root: judged under the other roots, it is the
/// other checkout's file.
fn every_form(facts: &Facts) -> Vec<String> {
    let mut files = facts.files.clone();
    for file in &facts.files {
        for root in &facts.roots {
            if let Ok(rel) = Path::new(file).strip_prefix(root) {
                files.push(rel.to_string_lossy().into_owned());
            }
        }
    }
    files
}

/// Whether the list in force now keeps one of FACTS from agents. A relative file is judged under each root, and with no
/// root it is kept out.
pub async fn held_now(front: &dyn Host, facts: &Facts) -> bool {
    if !facts.records.is_empty()
        && !crate::brief::held(front, facts.records.clone())
            .await
            .is_empty()
    {
        return true;
    }
    if facts.files.is_empty() {
        return false;
    }
    if facts.roots.is_empty() {
        return crate::brief::held_files(front, None, facts.files.clone()).await;
    }
    let files = every_form(facts);
    for root in &facts.roots {
        if crate::brief::held_files(front, Some(root.clone()), files.clone()).await {
            return true;
        }
    }
    false
}

/// The user's card for a text that was not sent to session SID.
pub async fn held_card(front: &dyn Host, sid: &str) {
    let title = format!(
        "a message of drgnx to {sid} was not sent: your deny list keeps something in it from agents, or it cannot be asked"
    );
    say_held(front, title, serde_json::json!({"session": sid})).await;
}

/// The user's card for a text that was not sent to session SID because its files have no place to be judged at.
pub async fn unplaced_card(front: &dyn Host, sid: &str) {
    let title =
        format!("a message of drgnx to {sid} was not sent: git does not say where its files are");
    say_held(front, title, serde_json::json!({"session": sid})).await;
}

/// The user's card TITLE with DATA: why a text waits or was not sent. TITLE names ids only.
pub async fn say_held(front: &dyn Host, title: String, data: serde_json::Value) {
    let card = norn::write::cards::NewCard {
        job: None,
        task: None,
        kind: Some("agent".into()),
        title: Some(title),
        data: Some(data),
    };
    let at = crate::clock::wall_secs();
    let made = front
        .writer()
        .db
        .write(
            urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "cleared"),
            move |tx| norn::write::cards::card_create(tx, card, at),
        )
        .await;
    match made {
        Ok(_) => front.writer().signals.wrote(),
        Err(e) => tracing::warn!("no card for a held message: {e}"),
    }
}

#[cfg(test)]
mod tests;
