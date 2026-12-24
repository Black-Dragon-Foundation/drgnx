//! The hub, for a search in a process of its own.

use super::any_path::AnyPath;
use super::shapes::{Fault, OverlayOf, ToldProviders};
use super::{Reply, Wire, answer, ask, coded, read, texts, unavailable};
use crate::host::texts::{EditorHeld, HeldText, TextHash};
use crate::host::{
    Anchored, Host, ProjectIs, ProjectMove, Providers, Unknown, VectorsProvider, WhichProject,
};
use crate::search::history::graph::CommitLinks;
use hattr::host::{Boxed, Reader};
use hattr::overrides::Override;
use hattr::providers::ChainStep;
use hattr::reads::Reads;
use norn::write::memory::anchors::Verdict;
use runstav::methods::search::ChainEntry;
use runstav::wire::Error;
use saman::Cancel;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const WHICH_PROJECT: &str = "host/which-project";
/// A step of a project: a call, and an event when a call could not be sent.
const PROJECT_MOVED: &str = "host/project-moved";
const SETTINGS_OF: &str = "host/settings-of";
const IS_TOUCHED: &str = "host/is-touched";
const COMMIT_LINKS: &str = "host/commit-links";
const PROVIDERS: &str = "host/providers";
const SPENT: &str = "host/spent";
const RECORD_SPEND: &str = "host/record-spend";
const PUT_SETTINGS: &str = "host/put-settings";
const OVERLAY_TEXTS: &str = "host/overlay-texts";
const OVERLAY_PATHS: &str = "host/overlay-paths";
const UNSAVED_TEXTS: &str = "host/unsaved-texts";
const FILE_ANCHORS: &str = "host/file-anchors";
const SETTLE_ANCHORS: &str = "host/settle-anchors";
const CHAIN_MOVED: &str = "host/chain-moved";
const CHAIN_ENTRIES: &str = "host/chain-entries";
const PACKS_LOADED: &str = "host/packs-loaded";
/// The event of [`Reader::broadcast`].
const BROADCAST: &str = "host/broadcast";

/// The answer of [`SETTINGS_OF`]: the names, and the generation of the settings that has the values under them.
#[derive(Debug, Serialize, Deserialize)]
struct Named {
    names: Vec<String>,
    generation: u64,
}

/// [`PROJECT_MOVED`].
#[derive(Debug, Serialize, Deserialize)]
struct Step {
    id: String,
    m: ProjectMove,
}

/// [`BROADCAST`].
#[derive(Debug, Serialize, Deserialize)]
struct Said {
    event: String,
    data: Value,
}

/// The hub at the other end of a link.
pub struct FarHost {
    wire: Arc<dyn Wire>,
    /// What this process has of the settings.
    reads: Arc<dyn Reads>,
    /// This process's bus.
    bus: straumr::Bus,
    /// The hub tells this process nothing more: the link has ended, or the process stops.
    ended: Cancel,
}

/// How long the settings of an answer may stay away ([`FarHost::settled`]).
pub(super) const SETTINGS_LATE: Duration = Duration::from_secs(10);

impl FarHost {
    /// The hub behind WIRE, until ENDED. READS has the settings that the hub sends, and says each change of them on BUS.
    pub fn new(
        wire: Arc<dyn Wire>,
        reads: Arc<dyn Reads>,
        bus: straumr::Bus,
        ended: Cancel,
    ) -> FarHost {
        FarHost {
            wire,
            reads,
            bus,
            ended,
        }
    }

    /// Until this process has the settings of GENERATION, or an error when they do not come. The hub sends them as an event
    /// of their own, and the answer that names their generation can overtake it.
    async fn settled(&self, generation: u64) -> villa::Result<()> {
        let store = straumr::Cursor::start(hattr::BUS_STORE.into());
        let mut news = self.bus.subscribe([store]);
        let come = async {
            while self.reads.generation() < generation {
                news.next().await;
            }
        };
        tokio::select! {
            // what is here already counts, also after the end
            biased;
            // a deadline: a hub that lives and does not send them is no event
            come = crate::clock::timeout(SETTINGS_LATE, come) => {
                come.map_err(|_| villa::Error::timeout("the hub did not send its settings in time"))
            }
            () = self.ended.cancelled() => Err(villa::Error::unavailable("the search stops")),
        }
    }

    /// The answer to METHOD, whose errors are villa's.
    fn asked<T: serde::de::DeserializeOwned + 'static>(
        &self,
        method: &'static str,
        params: impl Serialize,
    ) -> Boxed<'static, villa::Result<T>> {
        let told = ask::<Result<T, Fault>>(&*self.wire, method, params);
        Box::pin(async move { Ok(told.await.map_err(unavailable)??) })
    }

    /// The texts of the overlay of SESSION, or of the user's editor.
    fn texts(
        &self,
        method: &'static str,
        session: Option<&str>,
        root: &Path,
        known: Vec<TextHash>,
    ) -> Boxed<'static, villa::Result<EditorHeld>> {
        let q = texts::Ask {
            session: session.map(str::to_owned),
            root: root.into(),
            known,
            begun: Vec::new(),
        };
        Box::pin(texts::gathered(self.wire.clone(), method, q))
    }
}

impl Reader for FarHost {
    fn reads(&self) -> Arc<dyn Reads> {
        self.reads.clone()
    }
    fn bus(&self) -> &straumr::Bus {
        &self.bus
    }
    fn broadcast(&self, event: &str, data: Value) {
        let said = Said {
            event: event.to_owned(),
            data,
        };
        // an ended link ends this process, and the hub tells the editors
        if let Ok(said) = coded(BROADCAST, said) {
            self.wire.tell(BROADCAST, said);
        }
    }
}

impl WhichProject for FarHost {
    fn which_project<'a>(&'a self, folder: &'a Path) -> Boxed<'a, Result<ProjectIs, Unknown>> {
        let told = self.asked(WHICH_PROJECT, AnyPath::from(folder));
        Box::pin(async move { told.await.map_err(Unknown) })
    }
}

impl Host for FarHost {
    fn project_moved(
        &self,
        id: &str,
        m: ProjectMove,
    ) -> Boxed<'static, Result<Option<u64>, String>> {
        // an opening waits for its epoch, so one that is not sent is refused; each other step has happened
        let opens = matches!(m, ProjectMove::Opens { .. });
        let step = Step {
            id: id.to_owned(),
            m,
        };
        let sent = coded(PROJECT_MOVED, step).and_then(|step| {
            let sent = self.wire.call(PROJECT_MOVED, step.clone());
            if sent.is_err() && !opens && !self.wire.tell(PROJECT_MOVED, step) {
                tracing::debug!("search: the hub has ended: a step of a project is not told");
            }
            sent
        });
        Box::pin(async move {
            let told: Result<Result<Option<u64>, String>, Error> = async {
                let answer = sent?.await?;
                read(PROJECT_MOVED, answer)
            }
            .await;
            told.map_err(|e| e.message)?
        })
    }

    fn settings_of<'a>(&'a self, at: &'a Path) -> Boxed<'a, villa::Result<Vec<String>>> {
        let told = self.asked::<Named>(SETTINGS_OF, AnyPath::from(at));
        Box::pin(async move {
            let Named { names, generation } = told.await?;
            self.settled(generation).await?;
            Ok(names)
        })
    }

    fn is_touched<'a>(&'a self, root: &'a Path) -> Boxed<'a, bool> {
        let told = ask(&*self.wire, IS_TOUCHED, AnyPath::from(root));
        Box::pin(async move { told.await.unwrap_or(true) })
    }

    fn commit_links(&self, shas: Vec<String>) -> Boxed<'_, HashMap<String, CommitLinks>> {
        let told = ask(&*self.wire, COMMIT_LINKS, shas);
        // a hit stands without them, as when the hub cannot read its graph
        Box::pin(async move { told.await.unwrap_or_default() })
    }

    fn providers(&self, chain: Vec<ChainStep>) -> Boxed<'_, Providers> {
        let told = ask::<ToldProviders>(&*self.wire, PROVIDERS, chain);
        Box::pin(async move {
            match told.await {
                Ok(told) => told.into(),
                Err(e) => Providers {
                    embedders: Err(e),
                    vectors: Vec::<VectorsProvider>::new(),
                    vectors_stamp: Vec::new(),
                },
            }
        })
    }

    fn spent<'a>(&'a self, job: &'a str) -> Boxed<'a, Result<f64, String>> {
        let told = ask::<Result<f64, String>>(&*self.wire, SPENT, job);
        Box::pin(async move { told.await.map_err(|e| e.message)? })
    }

    fn record_spend(&self, row: bifrost::engine::SpendRow) -> Boxed<'_, ()> {
        let told = ask::<()>(&*self.wire, RECORD_SPEND, row);
        Box::pin(async move {
            if let Err(e) = told.await {
                tracing::warn!("search: a request is not recorded: {}", e.message);
            }
        })
    }

    fn put_settings(&self, rows: Vec<Override>) -> Boxed<'_, Result<(), Error>> {
        ask(&*self.wire, PUT_SETTINGS, rows)
    }

    fn overlay_texts<'a>(
        &'a self,
        session: &'a str,
        root: &'a Path,
        known: Vec<TextHash>,
    ) -> Boxed<'a, villa::Result<Vec<HeldText>>> {
        let held = self.texts(OVERLAY_TEXTS, Some(session), root, known);
        Box::pin(async move { Ok(held.await?.texts) })
    }

    fn overlay_paths<'a>(
        &'a self,
        session: &'a str,
        root: &'a Path,
    ) -> Boxed<'a, villa::Result<Vec<String>>> {
        let of = OverlayOf {
            session: session.to_owned(),
            root: root.into(),
        };
        self.asked(OVERLAY_PATHS, of)
    }

    fn unsaved_texts<'a>(
        &'a self,
        root: &'a Path,
        known: Vec<TextHash>,
    ) -> Boxed<'a, villa::Result<EditorHeld>> {
        self.texts(UNSAVED_TEXTS, None, root, known)
    }

    fn file_anchors(&self) -> Boxed<'_, villa::Result<Option<Anchored>>> {
        self.asked(FILE_ANCHORS, ())
    }

    fn settle_anchors(&self, verdicts: Vec<Verdict>) -> Boxed<'_, villa::Result<()>> {
        self.asked(SETTLE_ANCHORS, verdicts)
    }

    fn chain_moved(&self, retry: bool) -> Boxed<'_, ()> {
        let told = ask::<()>(&*self.wire, CHAIN_MOVED, retry);
        Box::pin(async move {
            if let Err(e) = told.await {
                // an ended link ends this process, and the hub reads the chain again with the next one
                tracing::debug!("search: the hub does not hear of its chain: {}", e.message);
            }
        })
    }

    fn chain_entries(&self) -> Boxed<'_, Result<Vec<ChainEntry>, Error>> {
        ask(&*self.wire, CHAIN_ENTRIES, ())
    }

    fn packs_loaded(&self) -> Boxed<'_, Result<(), Error>> {
        ask(&*self.wire, PACKS_LOADED, ())
    }
}

/// The answer of HOST to the call METHOD of its search (none: it is no call of [`FarHost`]). A step of a project is done
/// when this returns.
pub fn answer_host(host: Arc<dyn Host>, method: &str, params: Value) -> Option<Reply> {
    let h = host;
    Some(match method {
        WHICH_PROJECT => answer(WHICH_PROJECT, params, move |at: AnyPath| async move {
            let is = h.which_project(&at.0).await;
            Ok(is.map_err(|Unknown(e)| Fault::from(e)))
        }),
        PROJECT_MOVED => answer(PROJECT_MOVED, params, move |s: Step| {
            let told = h.project_moved(&s.id, s.m);
            async move { Ok(told.await) }
        }),
        SETTINGS_OF => answer(SETTINGS_OF, params, move |at: AnyPath| async move {
            let named = h.settings_of(&at.0).await;
            let generation = h.reads().generation();
            let named = named.map(|names| Named { names, generation });
            Ok(named.map_err(Fault::from))
        }),
        IS_TOUCHED => answer(IS_TOUCHED, params, move |at: AnyPath| async move {
            Ok(h.is_touched(&at.0).await)
        }),
        COMMIT_LINKS => answer(COMMIT_LINKS, params, move |shas| async move {
            Ok(h.commit_links(shas).await)
        }),
        PROVIDERS => answer(PROVIDERS, params, move |chain| async move {
            Ok(ToldProviders::from(h.providers(chain).await))
        }),
        SPENT => answer(SPENT, params, move |job: String| async move {
            Ok(h.spent(&job).await)
        }),
        RECORD_SPEND => answer(RECORD_SPEND, params, move |row| async move {
            h.record_spend(row).await;
            Ok(())
        }),
        PUT_SETTINGS => answer(PUT_SETTINGS, params, move |rows| async move {
            h.put_settings(rows).await
        }),
        OVERLAY_TEXTS => texts::told(h, OVERLAY_TEXTS, params),
        UNSAVED_TEXTS => texts::told(h, UNSAVED_TEXTS, params),
        OVERLAY_PATHS => answer(OVERLAY_PATHS, params, move |of: OverlayOf| async move {
            let paths = h.overlay_paths(&of.session, &of.root.0).await;
            Ok(paths.map_err(Fault::from))
        }),
        FILE_ANCHORS => answer(FILE_ANCHORS, params, move |(): ()| async move {
            Ok(h.file_anchors().await.map_err(Fault::from))
        }),
        SETTLE_ANCHORS => answer(SETTLE_ANCHORS, params, move |verdicts| async move {
            Ok(h.settle_anchors(verdicts).await.map_err(Fault::from))
        }),
        CHAIN_MOVED => answer(CHAIN_MOVED, params, move |retry| async move {
            h.chain_moved(retry).await;
            Ok(())
        }),
        CHAIN_ENTRIES => answer(CHAIN_ENTRIES, params, move |(): ()| async move {
            h.chain_entries().await
        }),
        PACKS_LOADED => answer(PACKS_LOADED, params, move |(): ()| async move {
            h.packs_loaded().await
        }),
        _ => return None,
    })
}

/// Takes the event EVENT of the search of HOST. False: it is none of [`FarHost`].
pub fn tell_host(host: &dyn Host, event: &str, data: Value) -> bool {
    let took = match event {
        BROADCAST => read::<Said>(BROADCAST, data).map(|s| host.broadcast(&s.event, s.data)),
        PROJECT_MOVED => read::<Step>(PROJECT_MOVED, data).map(|s| {
            // nobody waits for the answer to an event, and the step counts from the call
            drop(host.project_moved(&s.id, s.m));
        }),
        _ => return false,
    };
    if let Err(e) = took {
        tracing::warn!("search: {}", e.message);
    }
    true
}
