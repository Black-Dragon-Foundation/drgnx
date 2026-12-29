//! One slot per project: what a project's open keeps while it runs, so that one project's open never stops another
//! project's call.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

/// One project's place: empty until its open ends. Its open, close or delete is one turn of the slot's owner, which runs
/// the turns of that one project one at a time, in the order they came. A turn takes the state out of the slot, works on
/// it (it may await), and puts it back; the slot holds it at every other time.
pub(super) struct Slot<T> {
    state: Mutex<Option<T>>,
    turns: saman::ordered::Ordered,
    line: Mutex<Line>,
    /// Counts the turns asked for, so a test can wait for a call to come to its turn.
    #[cfg(test)]
    pub(super) asked: tokio::sync::watch::Sender<u64>,
    /// What the turns said that they do ([`Slot::doing`]), in order.
    #[cfg(test)]
    pub(super) said: Mutex<Vec<&'static str>>,
}

/// What a turn does that did not say it ([`Slot::doing`]).
const OTHER_WORK: &str = "another call on it runs";

/// The turns of one slot that are queued or run.
#[derive(Default)]
struct Line {
    turns: usize,
    /// What the turn that runs said that it does ([`Slot::doing`]), and since when.
    work: Option<(&'static str, stund::Pace)>,
}

/// One turn's place in its slot's line, from the time it is asked for to its end (or to its drop, unrun).
struct Place<T>(Arc<Slot<T>>);

impl<T> Place<T> {
    /// A place in SLOT's line, and what the turns before it do (none: there is none before it).
    fn of(slot: &Arc<Slot<T>>) -> (Option<&'static str>, Place<T>) {
        let mut line = saman::lock(&slot.line);
        let ahead = (line.turns > 0).then(|| line.work.map_or(OTHER_WORK, |(work, _)| work));
        line.turns += 1;
        drop(line);
        (ahead, Place(slot.clone()))
    }
}

impl<T> Drop for Place<T> {
    fn drop(&mut self) {
        saman::lock(&self.0.line).turns -= 1;
    }
}

impl<T: Send + 'static> Slot<T> {
    /// F on the state as one turn, after every turn queued before it. F gets the state and gives back the state to keep,
    /// with its answer. A turn that was queued runs to its end when its caller is dropped; the owner's end is an error.
    pub(super) async fn turn<R, Fut>(
        self: &Arc<Self>,
        f: impl FnOnce(Option<T>) -> Fut + Send + 'static,
    ) -> villa::Result<R>
    where
        R: Send + 'static,
        Fut: Future<Output = (Option<T>, R)> + Send + 'static,
    {
        self.ask(f).1.await
    }

    /// [`Slot::turn`] in two parts: what the turn waits for (none when no other turn is queued or runs now), and the turn,
    /// which is queued when it is first polled.
    pub(super) fn ask<R, Fut>(
        self: &Arc<Self>,
        f: impl FnOnce(Option<T>) -> Fut + Send + 'static,
    ) -> (
        Option<&'static str>,
        impl Future<Output = villa::Result<R>> + Send,
    )
    where
        R: Send + 'static,
        Fut: Future<Output = (Option<T>, R)> + Send + 'static,
    {
        #[cfg(test)]
        self.asked.send_modify(|n| *n += 1);
        let (ahead, place) = Place::of(self);
        let turn = async move {
            self.turns
                .run(async move {
                    let slot = &place.0;
                    saman::lock(&slot.line).work = None;
                    let held = saman::lock(&slot.state).take();
                    let (next, out) = f(held).await;
                    *saman::lock(&slot.state) = next;
                    out
                })
                .await
        };
        (ahead, turn)
    }

    /// The turn that runs now does WORK, which can take long ("the project opens"): a call that waits for it can say so.
    /// Only for the code of a turn.
    pub(super) fn doing(&self, work: &'static str) {
        #[cfg(test)]
        saman::lock(&self.said).push(work);
        let begun = stund::Pace::sent_at(crate::clock::now());
        saman::lock(&self.line).work = Some((work, begun));
    }

    /// What the turn that runs now said that it does ([`Slot::doing`]), and for how long.
    pub(super) fn work(&self) -> String {
        saman::lock(&self.line)
            .work
            .map_or(OTHER_WORK.into(), |(work, begun)| {
                let ran = begun.since(crate::clock::now());
                format!("{work} ({} s now)", ran.as_secs())
            })
    }

    /// F on the state, when no turn works on it now (none while one runs: its state is out of the slot).
    pub(super) fn peek<R>(&self, f: impl FnOnce(&T) -> R) -> Option<R> {
        saman::lock(&self.state).as_ref().map(f)
    }
}

/// The slots by project id. The map's lock is held only to find or insert a slot, never across an await. The owners of
/// the slots' turns live in the hub's stop tree, and [`Slots::end`] asks each to end.
pub(super) struct Slots<T> {
    map: Mutex<HashMap<String, Arc<Slot<T>>>>,
    owners: saman::tree::Tree,
}

impl<T: Send + 'static> Slots<T> {
    /// No slots yet; the owners of the slots made later start in TREE (the hub's stop tree).
    pub(super) fn new(tree: &saman::tree::Tree) -> Self {
        Slots {
            map: Mutex::new(HashMap::new()),
            owners: tree.clone(),
        }
    }

    /// The slot of project ID (made empty, with its owner started, when there is none). On the runtime the caller runs in.
    pub(super) fn slot(&self, id: &str) -> Arc<Slot<T>> {
        saman::lock(&self.map)
            .entry(id.to_owned())
            .or_insert_with(|| {
                let turns = saman::ordered::Ordered::new("search-slot");
                turns.start(&self.owners);
                Arc::new(Slot {
                    state: Mutex::new(None),
                    turns,
                    line: Mutex::new(Line::default()),
                    #[cfg(test)]
                    asked: tokio::sync::watch::Sender::new(0),
                    #[cfg(test)]
                    said: Mutex::new(Vec::new()),
                })
            })
            .clone()
    }

    /// The slot of project ID, none when it has none.
    pub(super) fn find(&self, id: &str) -> Option<Arc<Slot<T>>> {
        saman::lock(&self.map).get(id).cloned()
    }

    /// Every slot now.
    pub(super) fn all(&self) -> Vec<Arc<Slot<T>>> {
        saman::lock(&self.map).values().cloned().collect()
    }

    /// The owners of the slots' turns are asked to end: the turn that runs finishes, the ones queued are refused (the
    /// hub's stop, after every project is closed). The tree waits for them.
    pub(super) fn end(&self) {
        for slot in self.all() {
            slot.turns.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: handshake (C): the turn of one project waits on a channel the test holds.
    use super::*;
    use std::time::Duration;

    /// A project's open holds its own turn for as long as it runs. The turn of another project, the walk over every
    /// slot and the find of the one that opens all answer meanwhile.
    #[test]
    fn one_projects_open_does_not_hold_another() {
        saman::block_on_current(async {
            let tree = saman::tree::Tree::strict("slots-test", saman::tree::Mode::Together);
            let slots: Slots<u32> = Slots::new(&tree);
            let a = slots.slot("a");
            let (release, released) = tokio::sync::oneshot::channel::<()>();
            let (running, running_rx) = tokio::sync::oneshot::channel::<()>();
            let opening = saman::spawn("slots-test", {
                let a = a.clone();
                async move {
                    a.turn(move |_| async move {
                        saman::delivered(running.send(()), "the test's start");
                        released.await.unwrap();
                        (Some(1), ())
                    })
                    .await
                }
            });
            stund::timeout(Duration::from_secs(10), running_rx)
                .await
                .expect("a's turn started")
                .unwrap();
            let b = slots.slot("b");
            let other = stund::timeout(Duration::from_secs(10), b.turn(|s| async move { (s, 7) }))
                .await
                .expect("the turn of another project answers while a opens")
                .unwrap();
            assert_eq!(other, 7);
            assert!(!Arc::ptr_eq(&a, &b), "a slot for each project");
            assert!(
                Arc::ptr_eq(&slots.slot("a"), &a),
                "the same one for the same id"
            );
            assert_eq!(slots.all().len(), 2);
            assert!(slots.find("a").is_some_and(|s| Arc::ptr_eq(&s, &a)));
            assert!(slots.find("c").is_none(), "an id never asked has none");
            assert_eq!(
                a.peek(|v| *v),
                None,
                "the state is out of the slot while a turn works on it"
            );
            release.send(()).unwrap();
            opening.await.unwrap().unwrap();
            assert_eq!(a.peek(|v| *v), Some(1), "the turn put its state back");
            slots.end();
            let ends = tree.stop(&saman::Cancel::new()).await;
            assert!(
                ends.iter().all(|(_, e)| e.is_clean()),
                "the owners end clean"
            );
        });
    }
}
