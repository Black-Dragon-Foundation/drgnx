//! Redaction: the text of one event is removed from every copy in the store.
//!
//! The copies are the event itself, the `text` of every later `Delete` that removed it, every snapshot that holds it, and the
//! same in the logs of the forks. A copy in an event is zeroed in place (the lengths stay, so later events still apply, and
//! the record reads back as U+FFFD chars); a copy in a snapshot is replaced by U+FFFD chars of the same count. The touched
//! batches are sealed again, and the hub writes an `Op::Redact` event that names the target. The secret's text is read
//! from the target, so the target must be a record still in a log: a copy that a snapshot folded away is named by a later
//! `Delete` that still holds it.

use skra::{Event, EventId, Op, Record, StreamId, Version, WriterId};

use crate::log::Rw;
use crate::store::{Crash, Store};
use crate::stream_state::{RewriteWrite, StreamEvent};
use crate::types::{Cause, TakeFrom};

/// The copies a redaction overwrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Redacted {
    /// Event records of the stream itself.
    pub events: u32,
    /// Snapshots of every stream.
    pub snapshots: u32,
    /// Event records of other streams (the forks).
    pub forks: u32,
}

/// Deletes shorter than this are not taken for a copy of a longer secret they are a part of.
const MIN_PART: usize = 8;

/// Removes the text of event `target` of stream `s` from every copy in the store. `by` writes the `Redact` event.
pub fn redact(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    target: EventId,
    by: WriterId,
) -> villa::Result<Redacted> {
    let list = st.list(b, s)?;
    let secret: String = match list.iter().find(|e| e.id == target).map(|e| &e.op) {
        Some(Op::Insert { text, .. } | Op::Delete { text, .. }) => text.clone(),
        Some(_) => {
            return Err(villa::Error::invalid("the event has no text to redact"));
        }
        None => {
            return Err(villa::Error::not_found(
                "the stream has no such event (a folded one cannot be named)",
            ));
        }
    };
    if secret.chars().count() < MIN_PART {
        return Err(villa::Error::invalid(format!(
            "the event's text is shorter than {MIN_PART} chars: it would match text that is not the secret"
        )));
    }
    let marker: String = skra::REDACTED.to_string().repeat(secret.chars().count());
    let mut out = Redacted::default();
    // the target's own stream goes last: the secret is read from the target, so a crash between two streams leaves it
    // there, and a repeat of the call finishes the streams that were left (each stream's rewrite is one commit)
    let mut streams = st.all_streams()?;
    streams.sort_by_key(|id| *id == s);
    for id in streams {
        st.ensure_view(b, id)?;
        let holds = |text: &str| {
            text.contains(&secret) || (text.chars().count() >= MIN_PART && secret.contains(text))
        };
        let (prepared, (events, snapshots)) = st
            .logs
            .get(&id)
            .ok_or_else(|| villa::Error::internal("a stream is not loaded"))?
            .rewrite_prepare(b, |rec| match rec {
                Record::Event(Event {
                    op: Op::Insert { text, .. } | Op::Delete { text, .. },
                    ..
                }) if holds(text) => Rw::Redact,
                Record::Snapshot(sn) => {
                    let mut changed = false;
                    for d in &mut sn.docs {
                        if d.3.contains(&secret) {
                            d.3 = d.3.replace(&secret, &marker);
                            changed = true;
                        }
                    }
                    if changed { Rw::Changed } else { Rw::Keep }
                }
                _ => Rw::Keep,
            })?;
        out.snapshots += snapshots;
        if id == s {
            out.events += events;
        } else {
            out.forks += events;
        }
        if events + snapshots > 0 {
            if st.crash_at(Crash::AfterNewFiles) {
                return Err(Store::crashed(Crash::AfterNewFiles));
            }
            let seals = st.reseal(id, prepared.events())?;
            let docs = st
                .logs
                .get(&id)
                .ok_or_else(|| villa::Error::internal("a stream is not loaded"))?
                .index_after(b, &prepared)?;
            let rewrite = StreamEvent::Rewrite(RewriteWrite {
                seals,
                floors: Vec::new(),
                docs,
                committed: prepared.committed(),
            });
            if let Err(e) = st.run(id, &rewrite, &[id], std::collections::BTreeSet::new()) {
                if let Some(log) = st.logs.get(&id) {
                    log.discard(b, &prepared)?;
                }
                return Err(e);
            }
            if st.crash_at(Crash::AfterCommit) {
                return Err(Store::crashed(Crash::AfterCommit));
            }
            let stop_mid = st.crash_at(Crash::MidApply);
            st.logs
                .get_mut(&id)
                .ok_or_else(|| villa::Error::internal("a stream is not loaded"))?
                .apply(b, prepared, stop_mid)?;
        }
    }
    st.forget_reads();
    let seq = st.next_seq(b, s, by)?;
    let note = Event {
        id: EventId { writer: by, seq },
        parents: Version::default(),
        task: None,
        time_ms: st.now_ms(),
        op: Op::Redact { target },
    };
    let cause = Cause {
        step: Some("redact".into()),
        ..Cause::default()
    };
    let staged = st.stage_inner(b, s, &[note], &cause, TakeFrom::Tool, false)?;
    st.commit_as(staged, true)?;
    Ok(out)
}

impl Store {
    /// The seals of stream `s` made again over the events its log holds now, in the batches the old seals name.
    pub(crate) fn reseal(
        &mut self,
        s: StreamId,
        events: &[std::sync::Arc<Event>],
    ) -> villa::Result<Vec<skra::Seal>> {
        let old = self.seal_rows(s)?;
        let mut at = 0usize;
        let mut out = Vec::with_capacity(old.len());
        for o in old {
            let end = at + o.count as usize;
            let batch: Vec<&Event> = events
                .get(at..end)
                .ok_or_else(|| {
                    villa::Error::internal("the seals name more events than the log has")
                })?
                .iter()
                .map(|e| &**e)
                .collect();
            out.push(self.signer.seal(&batch)?);
            at = end;
        }
        Ok(out)
    }
}
