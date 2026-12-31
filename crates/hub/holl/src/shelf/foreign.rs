//! The parsers of an extension that is not of our list: the build into its own folder, and what the row says of it.
//! The folder is the state of a built parser; what is at work or failed is in the shelf's memory.

use super::*;
use hrafn::chunk::worker::WorkerSpec;
use runstav::paths::Env;
use skald::foreign::HIGHLIGHTS;
use skald::job::{JobError, Query, Staged, Unit};

const CLOSED: &str = "Colours and definitions come from a closed process.";
const NO_COMPILER: &str = "Needs a C compiler on this computer.";
const NO_SANDBOX: &str = "This computer has no closed process for it: plain text.";
const NO_COLOURS: &str = "This extension brings no colours that drgnx can use.";
pub(super) const NOT_BUILT: &str = "Its parser is not built yet.";
pub(super) const NO_START: &str = "No colours: its closed process does not start.";

/// What builds the parsers in the staging folder of one call. The hub's runs each step in the sandbox.
pub(super) type Compile = Arc<
    dyn Fn(
            &saman::Blocking,
            &Env,
            &Path,
            draugr::run::Stop,
            &[Unit],
            &[Query],
        ) -> Result<Vec<Staged>, JobError>
        + Send
        + Sync,
>;

fn sandboxed() -> Compile {
    Arc::new(|b, env, staging, stop, units, queries| {
        let mut options = kvedja::packs_cli::job_options(b, env, &staging.join("job"));
        options.stop = stop;
        skald::job::run(b, units, queries, &options)
    })
}

/// An installed extension that is not of our list and has parsers of its own.
pub(super) struct Foreign {
    /// Each of its parsers is in its folder.
    built: bool,
    colours: bool,
}

impl Foreign {
    pub(super) fn built(&self) -> bool {
        self.built
    }

    /// The words of a built one.
    pub(super) fn words(&self) -> Option<&'static str> {
        self.built
            .then_some(if self.colours { CLOSED } else { NO_COLOURS })
    }
}

/// What a failed job says on the row: words of this computer (`Ok`), or why it failed (`Err`, with Try again).
fn words(e: &JobError) -> Result<&'static str, String> {
    let said = e.to_string();
    if said.contains("no C compiler") {
        return Ok(NO_COMPILER);
    }
    if said.contains("no full-tier sandbox") {
        return Ok(NO_SANDBOX);
    }
    Err(match e {
        JobError::Fetch(_) => "Its parser could not be downloaded.",
        JobError::Tree(_) | JobError::TreeHash { .. } => {
            "The downloaded parser is not the one that the extension names."
        }
        JobError::Build(_) => "Its parser did not compile.",
        JobError::Load(_) | JobError::Late(_) | JobError::Abi { .. } | JobError::Query { .. } => {
            "Its parser did not pass the check."
        }
        JobError::Io(_) => "Its parser could not be written.",
    }
    .to_owned())
}

impl Shelf {
    /// ENTRY as one that is not of our list and builds parsers of its own; LISTED are the rows of the list.
    pub(super) fn foreign_of(
        &self,
        b: &saman::Blocking,
        entry: &store::Entry,
        listed: &[Row],
    ) -> Option<Foreign> {
        let ours = listed
            .iter()
            .any(|r| r.id == entry.id && r.address == entry.address);
        if entry.address.is_empty() || ours {
            return None;
        }
        let dirs = self.dirs().ok()?;
        let manifest = self.manifest_of(b, entry).ok()?;
        let units = skald::foreign::units(&manifest, entry);
        if units.is_empty() {
            return None;
        }
        let there = skald::foreign::built(b, &dirs.data, &entry.id, &entry.hash);
        let built = units.iter().all(|u| {
            there
                .iter()
                .any(|(p, _)| p.grammar == u.name && p.commit == u.commit)
        });
        let tree = store::folder(&dirs.data, &entry.id, &entry.hash);
        Some(Foreign {
            built,
            colours: eitri::fs::is_file(b, tree.join(HIGHLIGHTS)),
        })
    }

    /// What a closed process needs to colour a file of the installed extension ID at the version HASH: its parser and
    /// its highlight query. Else why there are no colours, in words.
    pub(crate) fn colour_source(
        &self,
        b: &saman::Blocking,
        id: &str,
        hash: &str,
    ) -> Result<(WorkerSpec, String), String> {
        let changed = || "The extension has changed.".to_owned();
        let dirs = self.dirs().map_err(|e| e.message)?;
        let record = self.record(b).map_err(|e| e.message)?;
        let installed = record.get(id).ok_or_else(changed)?;
        let entry = [Some(installed), installed.previous.as_deref()]
            .into_iter()
            .flatten()
            .find(|e| e.hash == hash)
            .ok_or_else(changed)?;
        let manifest = self.manifest_of(b, entry).map_err(|e| e.message)?;
        let (parser, lib) = manifest
            .grammars
            .first()
            .and_then(|g| {
                skald::foreign::built(b, &dirs.data, id, hash)
                    .into_iter()
                    .find(|(p, _)| p.grammar == g.name)
            })
            .ok_or_else(|| NOT_BUILT.to_owned())?;
        let query = store::folder(&dirs.data, id, hash).join(HIGHLIGHTS);
        let query = eitri::read_string(b, &query, 1 << 20).map_err(|_| NO_COLOURS.to_owned())?;
        let spec = WorkerSpec {
            pack: id.to_owned(),
            lib,
            grammar: parser.grammar,
            sha256: parser.lib_sha256,
        };
        Ok((spec, query))
    }

    /// Whether the colour process of ID at the version HASH STARTED: what its row says follows it.
    pub(crate) fn colour_started(&self, id: &str, hash: &str, started: bool) {
        let changed = {
            let mut held = saman::lock(&self.held);
            if started {
                held.dead.remove(id).is_some()
            } else {
                held.dead.insert(id.to_owned(), hash.to_owned()).as_deref() != Some(hash)
            }
        };
        if changed {
            (self.told)(BTreeSet::from([id.to_owned()]));
        }
    }

    /// Marks the build of the parsers of ID as at work; [`Shelf::build_pending`] starts it. A build of an older version
    /// of it ends.
    pub(super) fn start_foreign(&self, id: &str) {
        let op = self.ops.fetch_add(1, Ordering::Relaxed);
        let mut held = saman::lock(&self.held);
        if let Some(old) = held.working.remove(id) {
            old.stop.stop();
        }
        held.failed.remove(id);
        held.note.remove(id);
        held.dead.remove(id);
        held.got.remove(id);
        let at = At {
            op,
            step: "wait",
            stop: draugr::run::Stop::default(),
        };
        held.working.insert(id.to_owned(), at);
        held.pending.push((id.to_owned(), op));
    }

    /// Each build that was marked runs on its own.
    pub fn build_pending(self: &Arc<Self>) {
        let pending = std::mem::take(&mut saman::lock(&self.held).pending);
        for (id, op) in pending {
            let this = self.clone();
            drop(crate::clock::spawn("extensions:parser", async move {
                this.run_foreign(id, op).await;
            }));
        }
    }

    async fn run_foreign(self: Arc<Self>, id: String, op: u64) {
        let Ok(_turn) = self.turns.acquire().await else {
            return;
        };
        (self.told)(BTreeSet::from([id.clone()]));
        let (this, of) = (self.clone(), id.clone());
        let done = crate::clock::blocking(move |b| this.build_foreign(b, &of, op))
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
        if done.is_ok()
            && let Some(index) = self.index.get()
        {
            crate::packs::reload(&**index).await;
        }
        self.foreign_done(&id, op, done);
        (self.told)(BTreeSet::from([id]));
    }

    /// The end of the build OP of ID, when it is still the one at work.
    pub(super) fn foreign_done(
        &self,
        id: &str,
        op: u64,
        done: Result<Option<&'static str>, String>,
    ) {
        let mut held = saman::lock(&self.held);
        if held.working.get(id).is_none_or(|at| at.op != op) {
            return;
        }
        held.working.remove(id);
        match done {
            Ok(Some(note)) => {
                held.note.insert(id.to_owned(), note);
            }
            Ok(None) => {}
            Err(why) => {
                held.failed.insert(id.to_owned(), why);
            }
        }
    }

    /// What waits, built on this thread.
    #[cfg(any(test, feature = "test-hooks"))]
    pub(super) fn run_waiting(&self, b: &saman::Blocking) {
        let pending = std::mem::take(&mut saman::lock(&self.held).pending);
        for (id, op) in pending {
            let done = self.build_foreign(b, &id, op);
            self.foreign_done(&id, op, done);
        }
    }

    /// For the sandbox lane: builds what waits, here, with OPTIONS (its sandbox and its sources) in place of the
    /// hub's.
    #[cfg(feature = "test-hooks")]
    pub fn build_waiting(&self, b: &saman::Blocking, options: skald::job::Options) {
        let made: Compile = Arc::new(move |b, _, staging, stop, units, queries| {
            let mut options = options.clone();
            options.staging = staging.join("job");
            options.stop = stop;
            skald::job::run(b, units, queries, &options)
        });
        assert!(self.compile.set(made).is_ok(), "one build of the lane");
        self.run_waiting(b);
    }

    /// Builds the parsers of the installed ID in the staging folder of OP and puts them in place. The answer is what
    /// the row says of this computer, when it is more than the words of a built one.
    pub(super) fn build_foreign(
        &self,
        b: &saman::Blocking,
        id: &str,
        op: u64,
    ) -> Result<Option<&'static str>, String> {
        let dirs = self.dirs().map_err(|e| e.message)?;
        let record = self.record(b).map_err(|e| e.message)?;
        let stop = saman::lock(&self.held)
            .working
            .get_mut(id)
            .filter(|at| at.op == op)
            .map(|at| {
                at.step = "build";
                at.stop.clone()
            });
        let (Some(entry), Some(stop)) = (record.get(id), stop) else {
            return Ok(None);
        };
        let manifest = self.manifest_of(b, entry).map_err(|e| e.message)?;
        let units = skald::foreign::units(&manifest, entry);
        let tree = store::folder(&dirs.data, id, &entry.hash);
        let mut queries =
            skald::foreign::queries(b, &tree, &units).map_err(|e| e.message().to_owned())?;
        let staging = dirs.staging(op);
        skald::operate::discard(b, &staging);
        let compile = self.compile.get().cloned().unwrap_or_else(sandboxed);
        let mut built = compile(b, &dirs.env, &staging, stop.clone(), &units, &queries);
        let mut note = None;
        // colours that do not compile take the colours away, not the definitions
        if matches!(&built, Err(JobError::Query { file, .. }) if file == HIGHLIGHTS) {
            queries.retain(|q| q.file != HIGHLIGHTS);
            built = compile(b, &dirs.env, &staging, stop, &units, &queries);
            note = Some(NO_COLOURS);
        }
        let done = match built {
            Ok(staged) => {
                let _turn = self.record.enter(b);
                // a Stop, a Remove or a newer version while it was built: nothing is put in place
                if self.wanted(id, op) {
                    skald::foreign::put(b, &dirs.data, id, &entry.hash, &staged, &staging)
                        .map(|()| note)
                        .map_err(|e| {
                            tracing::warn!("extensions: {id}: {}", e.message());
                            "Its parser could not be written.".to_owned()
                        })
                } else {
                    Ok(None)
                }
            }
            Err(e) => {
                tracing::warn!("extensions: {id}: {e}");
                words(&e).map(Some)
            }
        };
        skald::operate::discard(b, &staging);
        done
    }
}
