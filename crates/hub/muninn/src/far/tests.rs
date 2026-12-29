//! The two ports over a line that carries text only: what the far side gives is what the near side has, for random values.
//!
//! test-pattern: plain (A) and property (B): the line answers at once, so no order is left to a race. The watcher's events
//! cross through a thread, and each wait for one is a wait for that event.

use super::shapes::ToldProviders;
use super::*;
use crate::embed::ProviderEmbedder;
use crate::host::texts::{EditorHeld, HeldBody, HeldText, TextHash, hash_of, told};
use crate::host::{
    Anchored, Host, OpenFail, ProjectIs, ProjectMove, Providers, Reopen, Unknown, VectorsProvider,
    WhichProject,
};
use crate::index::{
    AnswerOp, Asked, CanAnswer, EmbedAsk, EmbedTexts, Index, IndexState, LocalModel, LocalModels,
};
use crate::search::history::graph::CommitLinks;
use bifrost::engine::SpendRow;
use hattr::host::Reader;
use hattr::overrides::Override;
use hattr::providers::ChainStep;
use hattr::reads::Reads;
use hrafn::aside::Body;
use hrafn::{TreeSpec, WatchEvent};
use norn::write::memory::anchors::{FileAnchor, Found, Verdict};
use proptest::prelude::*;
use runstav::line::MAX_HUB_LINE;
use runstav::methods::Params;
use runstav::methods::search as w;
use runstav::methods::search::ChainEntry;
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::task::{Context, Poll, Waker};
use urdr::graph::search::EmbedError;

/// The other side of a [`Line`].
trait Side: Send + Sync {
    fn call(&self, method: &str, params: Value) -> Option<Reply>;
    fn event(&self, event: &str, data: Value) -> bool;
}

/// A link that carries each value as text.
struct Line {
    side: Arc<dyn Side>,
    /// Why a call is not sent, and whether an event is.
    fault: Mutex<Option<bool>>,
    /// The bytes of the longest line.
    longest: Arc<Mutex<usize>>,
}

impl Line {
    fn to(side: Arc<dyn Side>) -> Arc<Line> {
        Arc::new(Line {
            side,
            fault: Mutex::default(),
            longest: Arc::default(),
        })
    }
}

/// VALUE as the other side reads it.
fn carried(longest: &Mutex<usize>, value: &Value) -> Value {
    let text = value.to_string();
    let mut most = saman::lock(longest);
    *most = text.len().max(*most);
    serde_json::from_str(&text).unwrap()
}

impl Wire for Line {
    fn call(&self, method: &'static str, params: Value) -> Result<Reply, Error> {
        if saman::lock(&self.fault).is_some() {
            return Err(Error::new(ErrorCode::Unavailable, "not sent"));
        }
        let answer = self.side.call(method, carried(&self.longest, &params));
        let answer = answer.unwrap_or_else(|| panic!("nobody answers `{method}`"));
        let longest = self.longest.clone();
        Ok(Box::pin(
            async move { Ok(carried(&longest, &answer.await?)) },
        ))
    }
    fn tell(&self, event: &'static str, data: Value) -> bool {
        if *saman::lock(&self.fault) == Some(false) {
            return false;
        }
        let took = self.side.event(event, carried(&self.longest, &data));
        assert!(took, "nobody takes `{event}`");
        true
    }
}

/// The hub's side of a line.
struct HubSide(Arc<dyn Host>);

impl Side for HubSide {
    fn call(&self, method: &str, params: Value) -> Option<Reply> {
        answer_host(self.0.clone(), method, params)
    }
    fn event(&self, event: &str, data: Value) -> bool {
        tell_host(&*self.0, event, data)
    }
}

/// An error, made again for each answer.
#[derive(Clone, Debug)]
struct Wrong {
    kind: villa::Kind,
    message: String,
    detail: Option<String>,
    source: Option<String>,
}

impl Wrong {
    fn error(&self) -> villa::Error {
        let mut e = villa::Error::new(self.kind, self.message.clone());
        if let Some(detail) = &self.detail {
            e = e.with_detail(detail.clone());
        }
        if let Some(source) = &self.source {
            e = e.with_source(std::io::Error::other(source.clone()));
        }
        e
    }
}

/// All that E says.
fn said(e: &villa::Error) -> String {
    let below = std::error::Error::source(e).map(ToString::to_string);
    format!(
        "{:?} {:?} {:?} {below:?}",
        e.kind(),
        e.message(),
        e.detail()
    )
}

fn result<T: std::fmt::Debug>(r: villa::Result<T>) -> String {
    match r {
        Ok(t) => format!("{t:?}"),
        Err(e) => said(&e),
    }
}

/// What a scripted hub answers.
#[derive(Clone, Debug)]
struct Script {
    /// The error of each method that has one, when it is set.
    wrong: Option<Wrong>,
    refused: Option<Error>,
    path: PathBuf,
    text: String,
    epoch: Option<u64>,
    yes: bool,
    number: f64,
    names: Vec<String>,
    held: Vec<(String, Body)>,
    ids: Vec<u64>,
}

impl Script {
    fn or<T>(&self, t: T) -> villa::Result<T> {
        match &self.wrong {
            Some(wrong) => Err(wrong.error()),
            None => Ok(t),
        }
    }
}

struct Scripted {
    script: Script,
    /// Each question, as the hub got it.
    asked: Mutex<Vec<String>>,
    reads: Arc<dyn Reads>,
    bus: straumr::Bus,
}

/// Settings with nothing in them but their generation.
#[derive(Default)]
struct At(AtomicU64);

impl Reads for At {
    fn read(&self, name: &str) -> villa::Result<Value> {
        Err(villa::Error::invalid(name))
    }
    fn read_strict(&self, name: &str, _: &str) -> villa::Result<(Value, bool)> {
        Err(villa::Error::invalid(name))
    }
    fn read_sent(&self, name: &str, _: &str) -> villa::Result<Option<Value>> {
        Err(villa::Error::invalid(name))
    }
    fn generation(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

impl Scripted {
    fn new(script: Script) -> Arc<Scripted> {
        Arc::new(Scripted {
            script,
            asked: Mutex::default(),
            reads: Arc::new(hattr::Settings::new()),
            bus: straumr::Bus::new(straumr::Limits::default()),
        })
    }
    fn note(&self, question: impl std::fmt::Debug) {
        saman::lock(&self.asked).push(format!("{question:?}"));
    }
    /// The questions since the last look.
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut *saman::lock(&self.asked))
    }
}

fn ready<T: Send + 'static>(t: T) -> Boxed<'static, T> {
    Box::pin(std::future::ready(t))
}

impl Reader for Scripted {
    fn reads(&self) -> Arc<dyn Reads> {
        self.reads.clone()
    }
    fn bus(&self) -> &straumr::Bus {
        &self.bus
    }
    fn broadcast(&self, event: &str, data: Value) {
        self.note(("broadcast", event, data));
    }
}

impl WhichProject for Scripted {
    fn which_project<'a>(&'a self, folder: &'a Path) -> Boxed<'a, Result<ProjectIs, Unknown>> {
        self.note(("which_project", folder));
        let is = ProjectIs {
            root: self.script.path.clone(),
            id: self.script.text.clone(),
        };
        ready(self.script.or(is).map_err(Unknown))
    }
}

impl Host for Scripted {
    fn project_moved(
        &self,
        id: &str,
        m: ProjectMove,
    ) -> Boxed<'static, Result<Option<u64>, String>> {
        self.note(("project_moved", id, m));
        ready(match &self.script.wrong {
            Some(wrong) => Err(wrong.message.clone()),
            None => Ok(self.script.epoch),
        })
    }
    fn settings_of<'a>(&'a self, at: &'a Path) -> Boxed<'a, villa::Result<Vec<String>>> {
        self.note(("settings_of", at));
        ready(self.script.or(self.script.names.clone()))
    }
    fn is_touched<'a>(&'a self, root: &'a Path) -> Boxed<'a, bool> {
        self.note(("is_touched", root));
        ready(self.script.yes)
    }
    fn commit_links(&self, shas: Vec<String>) -> Boxed<'_, HashMap<String, CommitLinks>> {
        self.note(("commit_links", &shas));
        let links = CommitLinks {
            task: Some(self.script.text.clone()),
            plan: None,
            session: self.script.names.first().cloned(),
        };
        ready(shas.into_iter().map(|s| (s, links.clone())).collect())
    }
    fn providers(&self, chain: Vec<ChainStep>) -> Boxed<'_, Providers> {
        self.note(("providers", chain));
        let (s, text) = (&self.script, &self.script.text);
        let tei = ProviderEmbedder::tei(17, format!("a{text}"), "tei", text);
        let ollama = ProviderEmbedder::ollama(18, format!("b{text}"), "oll", "http://b", text);
        let provider = |token: Option<&str>| VectorsProvider {
            id: text.clone(),
            url: "http://desk".to_owned(),
            token: token.map(|t| hulda::Secret::new(format!("{t}{text}"))),
            trusted: s.yes,
        };
        ready(Providers {
            embedders: match &s.refused {
                Some(e) => Err(e.clone()),
                None => Ok(vec![tei.marked_trusted(s.yes), ollama]),
            },
            vectors: vec![provider(Some("c")), provider(None)],
            vectors_stamp: s.names.clone(),
        })
    }
    fn spent<'a>(&'a self, job: &'a str) -> Boxed<'a, Result<f64, String>> {
        self.note(("spent", job));
        let spent = self.script.or(self.script.number);
        ready(spent.map_err(|e| e.message().to_owned()))
    }
    fn record_spend(&self, row: SpendRow) -> Boxed<'_, ()> {
        self.note(("record_spend", row));
        ready(())
    }
    fn put_settings(&self, rows: Vec<Override>) -> Boxed<'_, Result<(), Error>> {
        self.note(("put_settings", rows));
        ready(self.script.refused.clone().map_or(Ok(()), Err))
    }
    fn overlay_texts<'a>(
        &'a self,
        session: &'a str,
        root: &'a Path,
        known: Vec<TextHash>,
    ) -> Boxed<'a, villa::Result<Vec<HeldText>>> {
        self.note(("overlay_texts", session, root));
        let held = self.script.held.to_vec();
        ready(self.script.or(told(held, &known)))
    }
    fn overlay_paths<'a>(
        &'a self,
        session: &'a str,
        root: &'a Path,
    ) -> Boxed<'a, villa::Result<Vec<String>>> {
        self.note(("overlay_paths", session, root));
        ready(self.script.or(self.script.names.clone()))
    }
    fn unsaved_texts<'a>(
        &'a self,
        root: &'a Path,
        known: Vec<TextHash>,
    ) -> Boxed<'a, villa::Result<EditorHeld>> {
        self.note(("unsaved_texts", root));
        let held = self.script.held.to_vec();
        ready(self.script.or(EditorHeld {
            texts: told(held, &known),
            unplaced: self.script.ids.clone(),
            unknown: Vec::new(),
        }))
    }
    fn file_anchors(&self) -> Boxed<'_, villa::Result<Option<Anchored>>> {
        self.note("file_anchors");
        let anchors = self.script.names.iter().map(|name| FileAnchor {
            id: name.clone(),
            path: self.script.text.clone(),
            hash: self.script.yes.then(|| name.clone()),
        });
        let anchored = Anchored {
            folder: self.script.path.clone(),
            anchors: anchors.collect(),
        };
        ready(
            self.script
                .or(self.script.epoch.is_some().then_some(anchored)),
        )
    }
    fn settle_anchors(&self, verdicts: Vec<Verdict>) -> Boxed<'_, villa::Result<()>> {
        self.note(("settle_anchors", verdicts));
        ready(self.script.or(()))
    }
    fn chain_moved(&self, retry: bool) -> Boxed<'_, ()> {
        self.note(("chain_moved", retry));
        ready(())
    }
    fn chain_entries(&self) -> Boxed<'_, Result<Vec<ChainEntry>, Error>> {
        self.note("chain_entries");
        let s = &self.script;
        let entries = s.names.iter().map(|name| ChainEntry {
            model: name.clone(),
            label: s.text.clone(),
            state: s.text.clone(),
            until: s.epoch,
            why: s.yes.then(|| name.clone()),
        });
        ready(s.refused.clone().map_or(Ok(entries.collect()), Err))
    }
    fn packs_loaded(&self) -> Boxed<'_, Result<(), Error>> {
        self.note("packs_loaded");
        ready(self.script.refused.clone().map_or(Ok(()), Err))
    }
}

/// The steps of a project, each kind once.
fn moves(root: &Path, epoch: u64) -> Vec<ProjectMove> {
    let opens = |by_name| ProjectMove::Opens {
        root: root.into(),
        by_name,
    };
    let mut all = vec![
        opens(false),
        opens(true),
        ProjectMove::OpensUnasked { root: root.into() },
        ProjectMove::Opened { epoch },
        ProjectMove::Deletes,
        ProjectMove::Closed { epoch },
    ];
    for why in [OpenFail::Gone, OpenFail::Denied, OpenFail::Index] {
        all.push(ProjectMove::OpenFailed { epoch, why });
        all.push(ProjectMove::NotOpened { why });
    }
    for why in [
        Reopen::DenyListMoved,
        Reopen::EngineInstalled,
        Reopen::BaseMoved,
        Reopen::SettingsMoved,
    ] {
        all.push(ProjectMove::Reopens { why });
    }
    all
}

/// What HOST answers to each question of the port, with the values of S.
async fn each_answer(host: &dyn Host, s: &Script) -> Vec<String> {
    let (at, text) = (s.path.as_path(), s.text.as_str());
    let mut out = Vec::new();
    host.broadcast(text, json!({"text": text, "ids": s.ids}));
    out.push(result(host.which_project(at).await.map_err(|e| e.0)));
    for m in moves(at, s.epoch.unwrap_or(7)) {
        out.push(format!("{:?}", host.project_moved(text, m).await));
    }
    out.push(result(host.settings_of(at).await));
    out.push(format!("{:?}", host.is_touched(at).await));
    let links = host.commit_links(s.names.clone()).await;
    let links: BTreeMap<String, CommitLinks> = links.into_iter().collect();
    out.push(format!("{links:?}"));
    let step = |model: Option<&str>| ChainStep {
        provider: text.to_owned(),
        model: model.map(str::to_owned),
    };
    let p = host.providers(vec![step(None), step(Some(text))]).await;
    // the tokens are in no `Debug`; each side makes its text of them here
    let vectors = p.vectors.iter().map(|v| {
        let token = v.token.as_ref().map(|t| t.expose().clone());
        format!("{} {} {token:?} {}", v.id, v.url, v.trusted)
    });
    out.push(format!(
        "{:?} {:?}",
        vectors.collect::<Vec<_>>(),
        p.vectors_stamp
    ));
    let embedders = p.embedders.map(|all| {
        let each = all
            .iter()
            .map(|e| serde_json::to_string(&e.told()).unwrap());
        each.collect::<Vec<_>>()
    });
    out.push(format!("{embedders:?}"));
    out.push(format!("{:?}", host.spent(text).await));
    host.record_spend(SpendRow {
        job: Some(text.to_owned()),
        task: None,
        agent: s.names.first().cloned(),
        provider: text.to_owned(),
        model: None,
        input: s.epoch.unwrap_or(0),
        output: 3,
        cost: s.number,
        status: 429,
    })
    .await;
    let row = Override {
        name: text.to_owned(),
        value: json!({"ids": s.ids, "of": s.number}),
        source: "test".to_owned(),
    };
    out.push(format!("{:?}", host.put_settings(vec![row]).await));
    for known in [Vec::new(), known_of(s)] {
        let held = host.overlay_texts(text, at, known.clone()).await;
        out.push(result(held));
        out.push(result(host.unsaved_texts(at, known).await));
    }
    out.push(result(host.overlay_paths(text, at).await));
    out.push(result(host.file_anchors().await));
    let verdict = |found| Verdict {
        anchor: FileAnchor {
            id: text.to_owned(),
            path: text.to_owned(),
            hash: s.names.first().cloned(),
        },
        found,
    };
    let verdicts = vec![
        verdict(Found::Pin(text.to_owned())),
        verdict(Found::Changed),
    ];
    out.push(result(host.settle_anchors(verdicts).await));
    host.chain_moved(s.yes).await;
    out.push(format!("{:?}", host.chain_entries().await));
    out.push(format!("{:?}", host.packs_loaded().await));
    out
}

/// The hash of the first text that S holds, as an asker that has it.
fn known_of(s: &Script) -> Vec<TextHash> {
    let first = s.held.iter().find_map(|(_, body)| match body {
        Body::Text(text) => Some(hash_of(text)),
        Body::Gone => None,
    });
    first.into_iter().collect()
}

fn far_host(side: &Arc<Scripted>) -> (FarHost, Arc<Line>) {
    let line = Line::to(Arc::new(HubSide(side.clone())));
    let bus = side.bus.clone();
    let far = FarHost::new(line.clone(), side.reads(), bus, saman::Cancel::new());
    (far, line)
}

/// The search's end of a link to a hub whose settings are at generation 5, while the settings here are at generation 4.
struct Behind {
    far: FarHost,
    here: Arc<At>,
    settings: straumr::Volatile,
    ended: saman::Cancel,
}

fn behind() -> Behind {
    let hub = Scripted {
        script: plain(),
        asked: Mutex::default(),
        reads: Arc::new(At(AtomicU64::new(5))),
        bus: straumr::Bus::new(straumr::Limits::default()),
    };
    let here = Arc::new(At(AtomicU64::new(4)));
    let (bus, ended) = (
        straumr::Bus::new(straumr::Limits::default()),
        saman::Cancel::new(),
    );
    let settings = straumr::Volatile::new(&bus, hattr::BUS_STORE, "of-this-run".into());
    let line = Line::to(Arc::new(HubSide(Arc::new(hub))));
    Behind {
        far: FarHost::new(line, here.clone(), bus, ended.clone()),
        here,
        settings,
        ended,
    }
}

/// What F has now, with no wait.
fn now<F: Future + Unpin>(f: &mut F) -> Option<F::Output> {
    let mut cx = Context::from_waker(Waker::noop());
    match std::pin::Pin::new(f).poll(&mut cx) {
        Poll::Ready(out) => Some(out),
        Poll::Pending => None,
    }
}

/// The answer to "the settings of this folder" is here before the event with the settings themselves.
///
/// Catches: a project that opens with the rules of before, because its names were read under the settings of before.
#[test]
fn an_answer_about_settings_waits_for_the_settings_that_it_is_about() {
    crate::clock::on_virtual(async {
        let b = behind();
        let said = || {
            b.settings.transition(straumr::Delta::Settings {
                keys: ["effective".to_owned()].into(),
            })
        };
        let mut asked = b.far.settings_of(Path::new("/p"));
        assert!(now(&mut asked).is_none(), "the settings are not here");
        said();
        assert!(now(&mut asked).is_none(), "an older change is not enough");
        b.here.0.store(5, Ordering::SeqCst);
        said();
        let names = now(&mut asked).expect("the settings are here").unwrap();
        assert_eq!(names, plain().names);
    });
}

/// Catches: a wait with no end, for settings that no hub sends any more.
#[test]
fn an_answer_about_settings_that_do_not_come_is_an_error() {
    crate::clock::on_virtual(async {
        let b = Arc::new(behind());
        let asker = b.clone();
        let asked = crate::clock::spawn("test:settings-of", async move {
            asker.far.settings_of(Path::new("/p")).await
        });
        crate::clock::advance(host::SETTINGS_LATE).await;
        assert!(asked.is_finished(), "the limit is over");
        let late = asked.await.unwrap().unwrap_err();
        assert_eq!(late.kind(), villa::Kind::Timeout, "{late}");

        let mut asked = b.far.settings_of(Path::new("/p"));
        assert!(now(&mut asked).is_none(), "the settings are not here");
        b.ended.cancel();
        let ended = now(&mut asked).expect("the link has ended").unwrap_err();
        assert_eq!(ended.kind(), villa::Kind::Unavailable, "{ended}");
    });
}

const KINDS: [villa::Kind; 9] = [
    villa::Kind::NotFound,
    villa::Kind::Conflict,
    villa::Kind::Unavailable,
    villa::Kind::Refused,
    villa::Kind::Io,
    villa::Kind::Timeout,
    villa::Kind::Invalid,
    villa::Kind::Cancelled,
    villa::Kind::Internal,
];

fn wrong() -> impl Strategy<Value = Wrong> {
    (
        prop::sample::select(&KINDS[..]),
        any::<String>(),
        any::<Option<String>>(),
        any::<Option<String>>(),
    )
        .prop_map(|(kind, message, detail, source)| Wrong {
            kind,
            message,
            detail,
            source,
        })
}

/// A path of any bytes that a path can have.
fn path() -> impl Strategy<Value = PathBuf> {
    let bytes = prop::collection::vec(1u8..=255, 1..12);
    prop_oneof![
        any::<String>().prop_map(PathBuf::from),
        bytes.prop_map(|b| PathBuf::from(OsString::from_vec(b))),
    ]
}

fn body() -> impl Strategy<Value = Body> {
    prop_oneof![
        1 => Just(Body::Gone),
        4 => prop::collection::vec(any::<u8>(), 0..40).prop_map(|b| Body::Text(b.into())),
    ]
}

fn script() -> impl Strategy<Value = Script> {
    let refused = prop::option::of(any::<String>());
    let held = prop::collection::vec((any::<String>(), body()), 0..5);
    let answers = (
        prop::option::weighted(0.3, wrong()),
        refused,
        path(),
        any::<String>(),
        any::<Option<u64>>(),
        any::<bool>(),
        prop::num::f64::NORMAL | prop::num::f64::ZERO,
    );
    let lists = (
        prop::collection::vec(any::<String>(), 0..4),
        held,
        any::<Vec<u64>>(),
    );
    (answers, lists).prop_map(
        |((wrong, refused, path, text, epoch, yes, number), (names, held, ids))| Script {
            wrong,
            refused: refused.map(|m| {
                Error::new(ErrorCode::InvalidParams, m)
                    .with_path("rows[0]")
                    .with_data(json!({"at": 1}))
            }),
            path,
            text,
            epoch,
            yes,
            number,
            names,
            held,
            ids,
        },
    )
}

/// Catches: a value, an error or an "it is not known" that is lost or changed on the way, in either direction; a method that
/// has no call, or one that answers for another.
#[test]
fn the_hub_is_the_same_over_a_link() {
    let pool = saman::Executor::new(2).unwrap();
    proptest!(|(s in script())| {
        let side = Scripted::new(s.clone());
        let near = pool.block_on(each_answer(&*side, &s));
        let to_near = side.asked();
        let (far, _line) = far_host(&side);
        let over = pool.block_on(each_answer(&far, &s));
        prop_assert_eq!(near, over);
        prop_assert_eq!(to_near, side.asked());
    });
}

/// A script with plain values.
fn plain() -> Script {
    Script {
        wrong: None,
        refused: None,
        path: "/projects/a".into(),
        text: "a".to_owned(),
        epoch: Some(1),
        yes: false,
        number: 1.0,
        names: vec!["n".to_owned()],
        held: Vec::new(),
        ids: Vec::new(),
    }
}

/// Catches: a hub that is not there and that is taken for an answer: "in no project", "never touched", "no text is held", or
/// a budget that has nothing spent.
#[test]
fn a_hub_that_is_not_there_gives_no_answer() {
    let pool = saman::Executor::new(2).unwrap();
    pool.block_on(async {
        let side = Scripted::new(plain());
        let (far, line) = far_host(&side);
        *saman::lock(&line.fault) = Some(false);
        let at = Path::new("/projects/a");
        let gone = villa::Kind::Unavailable;
        let kind = |e: Option<villa::Error>| e.map(|e| e.kind());
        assert_eq!(
            kind(far.which_project(at).await.err().map(|e| e.0)),
            Some(gone)
        );
        assert_eq!(kind(far.settings_of(at).await.err()), Some(gone));
        assert!(far.is_touched(at).await);
        assert!(far.providers(Vec::new()).await.embedders.is_err());
        assert!(far.spent("j").await.is_err());
        let texts = far.overlay_texts("s", at, Vec::new()).await;
        assert_eq!(kind(texts.err()), Some(gone));
        assert_eq!(kind(far.overlay_paths("s", at).await.err()), Some(gone));
        let texts = far.unsaved_texts(at, Vec::new()).await;
        assert_eq!(kind(texts.err()), Some(gone));
        assert_eq!(kind(far.file_anchors().await.err()), Some(gone));
        assert_eq!(kind(far.settle_anchors(Vec::new()).await.err()), Some(gone));
        assert!(far.put_settings(Vec::new()).await.is_err());
        assert!(far.chain_entries().await.is_err());
        assert!(far.packs_loaded().await.is_err());
        assert_eq!(side.asked(), Vec::<String>::new());
    });
}

/// Catches: a step that has happened and that the hub never hears of, because the link had too many calls at that moment;
/// and an opening that begins with no epoch.
#[test]
fn a_step_that_cannot_be_a_call_is_told_as_an_event() {
    let pool = saman::Executor::new(2).unwrap();
    pool.block_on(async {
        let side = Scripted::new(plain());
        let (far, line) = far_host(&side);
        *saman::lock(&line.fault) = Some(true);
        let all = moves(Path::new("/projects/a"), 4);
        for m in all.clone() {
            // the step counts from the call: nobody waits here
            drop(far.project_moved("p1", m));
        }
        // the two openings, asked for by name or not, need an answer: the epoch
        let (opens, steps) = all.split_at(2);
        let steps = steps.iter().map(|m| {
            let step = ("project_moved", "p1", m);
            format!("{step:?}")
        });
        assert_eq!(side.asked(), steps.collect::<Vec<_>>());
        for m in opens {
            let told = far.project_moved("p1", m.clone()).await;
            assert_eq!(told, Err("not sent".to_owned()));
        }
        assert_eq!(side.asked(), Vec::<String>::new());
    });
}

/// Catches: an overlay that ends the link, because its texts are more than one line can have; also one single text that is.
#[test]
fn texts_of_any_size_come_over_in_lines_under_the_limit() {
    let pool = saman::Executor::new(2).unwrap();
    pool.block_on(async {
        let mut s = plain();
        let text = |size: usize, of: u8| {
            let bytes = (0..size).map(|i| (i % 251) as u8 ^ of);
            Body::Text(bytes.collect())
        };
        for i in 0..8 {
            s.held.push((format!("f{i}"), text(2 << 20, i)));
        }
        // one text of two paths, one that no line can hold, an empty one, and one that is deleted
        s.held.push(("same".to_owned(), text(2 << 20, 0)));
        s.held.push(("large".to_owned(), text(17 << 20, 9)));
        s.held.push(("empty".to_owned(), text(0, 0)));
        s.held.push(("gone".to_owned(), Body::Gone));
        let side = Scripted::new(s);
        let (far, line) = far_host(&side);
        let at = Path::new("/projects/a");
        let near = side.unsaved_texts(at, Vec::new()).await.unwrap().texts;
        let over = far.unsaved_texts(at, Vec::new()).await.unwrap().texts;
        // not `assert_eq!`: it would print the texts
        assert!(near == over, "a text is not the same");
        assert_eq!(over.len(), 12);
        let longest = *saman::lock(&line.longest);
        assert!(longest < MAX_HUB_LINE / 2, "a line of {longest} bytes");
    });
}

/// A hub whose user types between two questions.
struct Typing {
    side: Arc<Scripted>,
    /// The text of `a` at each question; the last one stays.
    a: Mutex<Vec<Body>>,
}

impl Side for Typing {
    fn call(&self, method: &str, params: Value) -> Option<Reply> {
        let mut all = saman::lock(&self.a);
        let now = if all.len() > 1 {
            all.remove(0)
        } else {
            all[0].clone()
        };
        let mut script = self.side.script.clone();
        script.held.insert(0, ("a".to_owned(), now));
        answer_host(Scripted::new(script), method, params)
    }
    fn event(&self, _event: &str, _data: Value) -> bool {
        false
    }
}

/// Catches: an answer of two moments: a text that changed while the others came over, given as it was before, or put
/// together from the pieces of two texts.
#[test]
fn texts_that_change_on_the_way_are_those_of_the_last_moment() {
    let pool = saman::Executor::new(2).unwrap();
    pool.block_on(async {
        let mut s = plain();
        let text = |of: u8, size: usize| Body::Text(vec![of; size].into());
        s.held.push(("b".to_owned(), text(1, 6 << 20)));
        let side = Scripted::new(s);
        let typed = vec![text(2, 5 << 20), text(3, 5 << 20), text(4, 3)];
        let line = Line::to(Arc::new(Typing {
            side: side.clone(),
            a: Mutex::new(typed),
        }));
        let bus = side.bus.clone();
        let far = FarHost::new(line, side.reads(), bus, saman::Cancel::new());
        let held = far.overlay_texts("s", Path::new("/p"), Vec::new()).await;
        let held: Vec<(String, u8, usize)> = held
            .unwrap()
            .into_iter()
            .map(|t| match t.body {
                HeldBody::Text(hash, text) => {
                    assert_eq!(hash, hash_of(&text), "{} is not of its hash", t.path);
                    (t.path, text[0], text.len())
                }
                other => panic!("{}: {other:?}", t.path),
            })
            .collect();
        assert_eq!(held, [("a".to_owned(), 4, 3), ("b".to_owned(), 1, 6 << 20)]);
    });
}

/// Catches: a token, or a user's text, in a log line: in the `Debug` of what crosses, or in the error of an answer that the
/// other side cannot read.
#[test]
fn a_token_is_in_no_debug_and_in_no_error() {
    let pool = saman::Executor::new(2).unwrap();
    pool.block_on(async {
        let mut s = plain();
        s.text = "hunter2".to_owned();
        let side = Scripted::new(s);
        let told = ToldProviders::from(side.providers(Vec::new()).await);
        let shown = format!("{told:?}");
        for token in ["ahunter2", "bhunter2", "chunter2"] {
            assert!(!shown.contains(token), "{shown}");
        }
        let mut wire = serde_json::to_value(&told).unwrap();
        assert!(wire.to_string().contains("chunter2"), "it does cross");
        wire["vectors"][0]["trusted"] = json!("chunter2");
        let read = read::<ToldProviders>("host/providers", wire);
        let e = read.expect_err("another form");
        assert_eq!(
            e.message,
            "`host/providers` has a form that the other process does not read"
        );
    });
}

/// What a scripted search answers, with the questions that it got.
struct ScriptedIndex {
    script: Script,
    asked: Mutex<Vec<String>>,
    /// The events of the opening that is followed.
    events: Mutex<Option<Receiver<WatchEvent>>>,
}

impl ScriptedIndex {
    fn new(script: Script) -> Arc<ScriptedIndex> {
        Arc::new(ScriptedIndex {
            script,
            asked: Mutex::default(),
            events: Mutex::default(),
        })
    }
    fn note(&self, question: impl std::fmt::Debug) {
        saman::lock(&self.asked).push(format!("{question:?}"));
    }
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut *saman::lock(&self.asked))
    }
    fn or<T>(&self, t: T) -> Result<T, Error> {
        self.script.refused.clone().map_or(Ok(t), Err)
    }
}

impl Index for ScriptedIndex {
    fn ask(&self, p: Params) -> Boxed<'_, Asked> {
        self.note(("ask", p.variant(), p.to_value()));
        ready(Ok(self.or(json!({"text": self.script.text}))))
    }
    fn query(&self, q: w::QueryParams) -> Boxed<'_, Result<w::QueryAnswer, Error>> {
        self.note(("query", q));
        let answer = json!({
            "hits": [], "lag": {"chunks_total": 3, "chunks_behind": 2, "files_behind": 1, "dirty_files": 0,
                "built_from": self.script.text},
            "lag_line": self.script.text, "epoch": self.script.epoch.unwrap_or(0), "complete": self.script.yes,
            "moved": self.script.names,
            "view": {"differing_files": 0, "state": "base"},
        });
        ready(self.or(serde_json::from_value(answer).unwrap()))
    }
    fn definitions(&self, p: w::SymbolsParams) -> Boxed<'_, Result<w::SymbolsAnswer, Error>> {
        self.note(("definitions", p));
        let answer = json!({
            "matched": "prefix", "symbols": [], "notice": self.script.text,
            "fresh": {"files_pending": 4, "view": {"differing_files": 0, "state": "base"}},
        });
        ready(self.or(serde_json::from_value(answer).unwrap()))
    }
    fn indexed<'a>(&'a self, main: &'a Path) -> Boxed<'a, Option<bool>> {
        self.note(("indexed", main));
        ready(Some(self.script.yes))
    }
    fn state(&self) -> Boxed<'_, IndexState> {
        self.note("state");
        let project =
            json!({"root": self.script.text, "watched": 5, "error": self.script.names.first()});
        let state = json!({
            "embedder": self.script.yes.then(|| json!({"state": "waiting", "why": self.script.text})),
            "watch": {"max_user_watches": self.script.epoch, "projects": [project]},
            "degraded": [{"part": "search/embed", "kind": "cpu-fallback", "why": self.script.text}],
        });
        ready(serde_json::from_value(state).unwrap())
    }
    fn open<'a>(&'a self, checkout: &'a Path) -> Boxed<'a, Result<String, Error>> {
        self.note(("open", checkout));
        ready(self.or(self.script.text.clone()))
    }
    fn events<'a>(&'a self, id: &'a str, epoch: u64) -> Boxed<'a, Option<Receiver<WatchEvent>>> {
        self.note(("events", id, epoch));
        ready(saman::lock(&self.events).take())
    }
    fn watch_refs<'a>(&'a self, id: &'a str, epoch: u64, branches: Vec<String>) -> Boxed<'a, ()> {
        self.note(("watch_refs", id, epoch, branches));
        ready(())
    }
    fn add_tree<'a>(&'a self, id: &'a str, epoch: u64, tree: TreeSpec) -> Boxed<'a, bool> {
        self.note(("add_tree", id, epoch, tree));
        ready(self.script.yes)
    }
    fn can_answer(&self, q: CanAnswer) -> Boxed<'_, Result<(), String>> {
        self.note(("can_answer", q));
        ready(match self.script.yes {
            true => Ok(()),
            false => Err(self.script.text.clone()),
        })
    }
    fn local_models(&self) -> Boxed<'_, LocalModels> {
        self.note("local_models");
        ready(LocalModels {
            engine: (self.script.yes).then(|| (self.script.text.clone(), "m".to_owned())),
            builtin: self.script.names.first().cloned(),
        })
    }
    fn embed(&self, ask: EmbedAsk) -> Boxed<'_, Result<Vec<Vec<f32>>, EmbedError>> {
        self.note(("embed", ask));
        let number = self.script.number as f32;
        ready(match &self.script.wrong {
            Some(wrong) => Err(EmbedError(wrong.message.clone())),
            None => Ok(vec![vec![number, -0.0, f32::NAN, 0.1], Vec::new()]),
        })
    }
    fn deny_followed(&self, generation: u64) -> Boxed<'_, ()> {
        self.note(("deny_followed", generation));
        ready(())
    }
    fn end(&self) -> Boxed<'_, ()> {
        ready(())
    }
}

/// The search's side of a line, and the way back for the watcher's events.
struct SearchSide {
    index: Arc<ScriptedIndex>,
    back: OnceLock<Arc<Line>>,
}

impl Side for SearchSide {
    fn call(&self, method: &str, params: Value) -> Option<Reply> {
        let index: Arc<dyn Index> = self.index.clone();
        let back = self.back.get().unwrap().clone();
        let own = answer_index(index.clone(), back, method, params.clone());
        own.or_else(|| {
            let told = answer_row(index, method, params);
            Some(Box::pin(async move { told.await.result }))
        })
    }
    fn event(&self, _event: &str, _data: Value) -> bool {
        false
    }
}

/// The hub's side of the way back.
struct Follows(OnceLock<Weak<FarIndex>>);

impl Side for Follows {
    fn call(&self, method: &str, params: Value) -> Option<Reply> {
        self.0.get()?.upgrade()?.answer(method, params)
    }
    fn event(&self, event: &str, data: Value) -> bool {
        let far = self.0.get().and_then(Weak::upgrade);
        far.is_some_and(|far| far.told(event, data))
    }
}

/// The far form of INDEX, the line to it, and the line back.
fn far_index(index: &Arc<ScriptedIndex>) -> (Arc<FarIndex>, Arc<Line>, Arc<Line>) {
    let follows = Arc::new(Follows(OnceLock::new()));
    let back = Line::to(follows.clone());
    let line = Line::to(Arc::new(SearchSide {
        index: index.clone(),
        back: OnceLock::from(back.clone()),
    }));
    let far = Arc::new(FarIndex::new(line.clone()));
    assert!(follows.0.set(Arc::downgrade(&far)).is_ok());
    (far, line, back)
}

/// What INDEX answers to each question of the port, with the values of S.
async fn each_index_answer(index: &dyn Index, s: &Script) -> Vec<String> {
    let mut out = Vec::new();
    let (at, text) = (s.path.as_path(), s.text.clone());
    let epoch = s.epoch.unwrap_or(7);
    let decoded = |method: &str, params: Value| {
        let row = runstav::registry::find(method).unwrap();
        (row.decode)(&params).map(|d| d.0).unwrap()
    };
    let asked = index
        .ask(decoded("search/status", json!({"root": "/projects/a"})))
        .await;
    out.push(format!("{:?}", asked.ok()));
    let q = json!({"root": "/projects/a", "text": format!("q{text}"), "k": 5, "word": s.yes});
    let q = serde_json::from_value(q).unwrap();
    out.push(format!("{:?}", index.query(q).await));
    let p = json!({"root": "/projects/a", "names": s.names, "match": "exact"});
    let p = serde_json::from_value(p).unwrap();
    out.push(format!("{:?}", index.definitions(p).await));
    let q = CanAnswer {
        root: at.to_owned(),
        op: AnswerOp::Outline,
        paths: s.names.clone(),
        names: vec![text.clone()],
    };
    out.push(format!("{:?}", index.can_answer(q).await));
    out.push(format!("{:?}", index.indexed(at).await));
    out.push(format!("{:?}", index.state().await));
    out.push(format!("{:?}", index.open(at).await));
    out.push(format!("{:?}", index.events(&text, epoch).await.is_some()));
    index.watch_refs(&text, epoch, s.names.clone()).await;
    let tree = TreeSpec {
        key: text.clone(),
        root: at.into(),
        gitdir: at.join("g"),
    };
    out.push(format!("{:?}", index.add_tree(&text, epoch, tree).await));
    out.push(format!("{:?}", index.local_models().await));
    let question = EmbedTexts::Question {
        text: text.clone(),
        instruction: s.names.first().cloned(),
    };
    for (by, texts) in [
        (
            LocalModel::Engine,
            EmbedTexts::Records {
                texts: s.names.clone(),
                generation: epoch,
            },
        ),
        (LocalModel::Builtin, question),
    ] {
        let ask = EmbedAsk {
            by,
            model: text.clone(),
            caller: "tier2 p1".to_owned(),
            texts,
        };
        let vectors = index.embed(ask).await;
        // the bits: a NaN is equal to nothing
        let bits = |v: Vec<f32>| v.into_iter().map(f32::to_bits).collect::<Vec<_>>();
        let vectors = vectors.map(|all| all.into_iter().map(bits).collect::<Vec<_>>());
        out.push(format!("{vectors:?}"));
    }
    index.deny_followed(epoch).await;
    out
}

/// Catches: the same as [`the_hub_is_the_same_over_a_link`], in the other direction.
#[test]
fn the_search_is_the_same_over_a_link() {
    let pool = saman::Executor::new(2).unwrap();
    proptest!(|(s in script())| {
        let index = ScriptedIndex::new(s.clone());
        let near = pool.block_on(each_index_answer(&*index, &s));
        let to_near = index.asked();
        let (far, _line, _back) = far_index(&index);
        let over = pool.block_on(each_index_answer(&*far, &s));
        prop_assert_eq!(near, over);
        prop_assert_eq!(to_near, index.asked());
    });
}

/// Catches: a search that is not there and that is taken for one that works: a `status` with nothing wrong in it, a project
/// that is open, a model that can embed.
#[test]
fn a_search_that_is_not_there_says_so() {
    let pool = saman::Executor::new(2).unwrap();
    pool.block_on(async {
        let index = ScriptedIndex::new(plain());
        let (far, line, _back) = far_index(&index);
        *saman::lock(&line.fault) = Some(false);
        let at = Path::new("/projects/a");
        let state = far.state().await;
        let parts = state.degraded.iter().map(|d| (&*d.part, &*d.kind));
        assert_eq!(parts.collect::<Vec<_>>(), [("search", "down")]);
        assert!(far.open(at).await.is_err());
        assert_eq!(far.indexed(at).await, None, "not known, never `no`");
        assert!(far.events("p1", 1).await.is_none());
        assert!(!far.add_tree("p1", 1, TreeSpec::main(at)).await);
        assert_eq!(far.local_models().await, LocalModels::default());
        far.watch_refs("p1", 1, Vec::new()).await;
        far.deny_followed(1).await;
        far.end().await;
        assert_eq!(index.asked(), Vec::<String>::new());
    });
}

/// The event N of a burst.
fn file(n: usize) -> WatchEvent {
    WatchEvent::File {
        tree: "main".to_owned(),
        rel: format!("f{n}"),
    }
}

/// How long a wait for an event may take before the test fails.
const WITHIN: std::time::Duration = std::time::Duration::from_secs(10);

/// The next event of EVENTS; none when they have ended.
fn next(b: &saman::Blocking, events: &Receiver<WatchEvent>) -> Option<WatchEvent> {
    match saman::recv_timeout(b, events, WITHIN) {
        Ok(event) => Some(event),
        Err(mpsc::RecvTimeoutError::Disconnected) => None,
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("no event came"),
    }
}

/// F with a follower of an opening over a link, and the sender of its events.
fn followed(
    f: impl FnOnce(&saman::Blocking, Arc<FarIndex>, Arc<Line>, Sender<WatchEvent>, Receiver<WatchEvent>),
) {
    saman::entry(|b| {
        let pool = saman::Executor::new(2).unwrap();
        let index = ScriptedIndex::new(plain());
        let (to, events) = mpsc::channel();
        *saman::lock(&index.events) = Some(events);
        let (far, _line, back) = far_index(&index);
        let events = pool.block_on(far.events("p1", 1)).expect("it is open");
        f(b, far, back, to, events);
    })
    .unwrap();
}

/// Catches: an event that is lost or comes in another order, a burst that is more than one line, and a follower that waits
/// for ever after its project was closed.
#[test]
fn the_events_of_a_project_come_in_order_and_end_with_it() {
    followed(|b, _far, back, to, events| {
        let all = [
            WatchEvent::Git { tree: "t".into() },
            WatchEvent::Rules { tree: "t".into() },
            WatchEvent::Lock {
                tree: "t".into(),
                held: true,
            },
            WatchEvent::Overflow,
            WatchEvent::Ref { branch: "b".into() },
            WatchEvent::Lost {
                tree: "t".into(),
                why: "w".into(),
            },
            WatchEvent::Cookie {
                tree: "t".into(),
                id: u64::MAX,
            },
            WatchEvent::FolderGone {
                tree: "t".into(),
                rel: "r".into(),
            },
        ];
        let burst: Vec<WatchEvent> = all.into_iter().chain((0..5000).map(file)).collect();
        for event in burst.clone() {
            to.send(event).unwrap();
        }
        for event in burst {
            assert_eq!(next(b, &events), Some(event));
        }
        // too many calls wait at this moment: the event comes all the same
        *saman::lock(&back.fault) = Some(true);
        to.send(file(1)).unwrap();
        assert_eq!(next(b, &events), Some(file(1)));
        *saman::lock(&back.fault) = None;
        drop(to);
        assert_eq!(next(b, &events), None, "the project is closed");
    });
}

/// Catches: a follower that waits for ever for the events of a process that has ended.
#[test]
fn the_end_of_the_link_ends_each_follower() {
    followed(|b, far, _back, _to, events| {
        far.ended();
        assert_eq!(next(b, &events), None);
    });
}
