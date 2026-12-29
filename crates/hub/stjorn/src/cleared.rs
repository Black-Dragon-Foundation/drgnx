//! The text that a session is given. A session takes only an [`Out`] (`norn::cleared`: a queued prompt is made from
//! nothing else), and an [`Out`] is made in one of four ways, so the place that writes a text says what the text is:
//!
//! - [`judged`]: a text of the hub that quotes or names records and files ([`Facts`]). The user's deny list is asked
//!   about them here, and the facts go with the text into the session's queue, where the list is asked again right before
//!   the send.
//! - [`Out::fixed`]: the hub's own words, with ids and numbers only.
//! - [`Out::relayed`]: the words of an agent. They are not judged: nobody can know what they quote.
//! - [`Out::user`]: the words of the user.

use std::path::{Path, PathBuf};

pub use norn::cleared::{Id, Out};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::brief::Asked;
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

/// Whether the list in force now lets the facts that a queue KEPT with its prompt go to an agent: no when they cannot
/// be read. [`Asked::NotNow`] while the list cannot be asked: that is no refusal, and whoever sends waits for a word of
/// [`deny_words`].
pub async fn asked_kept(front: &dyn Host, kept: &Value) -> Asked<()> {
    match serde_json::from_value::<Facts>(kept.clone()) {
        Ok(facts) => facts_now(front, &facts).await,
        Err(e) => Asked::No(format!("its facts cannot be read: {e}")),
    }
}

/// The words of the deny list ([`norn::deny::SharedDeny::words`]): one comes when another list is in force, or when a
/// look has an answer again after one had none. None where the hub has no list.
pub fn deny_words(front: &dyn Host) -> Option<tokio::sync::watch::Receiver<u64>> {
    front.tools().graph().map(|g| g.deny.words())
}

/// TEXT, which comes from FACTS, as a session may be given it; none when the deny list keeps one of them from agents, or
/// cannot be asked. Who can wait for an answer asks [`asked`].
pub async fn judged(front: &dyn Host, facts: Facts, text: String) -> Option<Out> {
    match asked(front, facts, text).await {
        Asked::Yes(out) => Some(out),
        Asked::No(_) => None,
        Asked::NotNow(why) => {
            tracing::warn!("a text for an agent is held: {why}");
            None
        }
    }
}

/// TEXT, which comes from FACTS, as a session may be given it.
pub async fn asked(front: &dyn Host, facts: Facts, text: String) -> Asked<Out> {
    match facts_now(front, &facts).await {
        Asked::Yes(()) => {}
        Asked::No(why) => return Asked::No(why),
        Asked::NotNow(why) => return Asked::NotNow(why),
    }
    if facts.records.is_empty() && facts.files.is_empty() {
        return Asked::Yes(Out::relayed(text));
    }
    // facts that cannot be written stay as `null`, which is held
    let kept = serde_json::to_value(facts).unwrap_or(Value::Null);
    Asked::Yes(Out::with_facts(text, kept))
}

/// The top of the checkout that DIR is in: the nearest folder at or above it with a `.git`, else DIR. git's paths and
/// the edit history's start there, also for a session that works in a folder below. None when the disk cannot be asked.
pub async fn checkout_top(dir: &Path) -> Option<PathBuf> {
    let dir = dir.to_path_buf();
    crate::clock::blocking(move |b| {
        dir.ancestors()
            .find(|a| eitri::fs::symlink_metadata(b, a.join(".git")).is_ok())
            .unwrap_or(&dir)
            .to_path_buf()
    })
    .await
    .ok()
}

/// The folders under which a file that a session at DIR names lies: DIR, the top of its checkout, and the main checkout
/// of its repository ([`norn::checkout`]), so a worktree's file is judged as the main checkout's file too. None when the
/// checkout cannot be told: then the text is held.
pub async fn roots(front: &dyn Host, dir: &Path) -> Option<Vec<String>> {
    let found = norn::project::folder::repo_of(&front.writer().db, dir)
        .await
        .ok()?;
    let top = checkout_top(dir).await?;
    let at = dir.to_path_buf();
    let checkout = crate::clock::blocking(move |b| norn::checkout::of_folder(b, &at))
        .await
        .ok()??;
    let mut roots = vec![dir.to_string_lossy().into_owned()];
    for more in std::iter::once(top)
        .chain(found.map(|f| f.root))
        .chain(checkout.map(|(_, main)| main))
    {
        let more = more.to_string_lossy().into_owned();
        if !roots.contains(&more) {
            roots.push(more);
        }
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

/// Whether the list in force now keeps one of FACTS from agents, or cannot be asked.
pub async fn held_now(front: &dyn Host, facts: &Facts) -> bool {
    match facts_now(front, facts).await {
        Asked::Yes(()) => false,
        Asked::No(_) => true,
        Asked::NotNow(why) => {
            tracing::warn!("a text for an agent is held: {why}");
            true
        }
    }
}

/// Whether FACTS may go to an agent by the list in force now. A relative file is judged under each root, and with no root
/// it is kept out. What is kept counts before what cannot be asked.
async fn facts_now(front: &dyn Host, facts: &Facts) -> Asked<()> {
    const KEPT: &str = "the deny list keeps something of it from agents, or it cannot be asked";
    let mut out = Asked::Yes(());
    if !facts.records.is_empty() {
        let said = crate::brief::records_now(front, facts.records.clone()).await;
        out = Asked::of(said, KEPT, ());
    }
    if facts.files.is_empty() {
        return out;
    }
    let (roots, files) = if facts.roots.is_empty() {
        (vec![None], facts.files.clone())
    } else {
        let roots = facts.roots.iter().cloned().map(Some).collect();
        (roots, every_form(facts))
    };
    for root in roots {
        if matches!(out, Asked::No(_)) {
            break;
        }
        let said = crate::brief::files_now(front, root, files.clone()).await;
        match Asked::of(said, KEPT, ()) {
            Asked::Yes(()) => {}
            other => out = other,
        }
    }
    out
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
