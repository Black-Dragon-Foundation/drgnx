//! History search (Hrafn redesign Task 27, §11B): the commits of a project read through the trusted git, kept in
//! tables beside the file index, embedded through the file index's chain, and asked about.
//!
//! The fixture repositories are built in each test's temporary directory (never checked in), with fixed commit dates, so
//! a sha never depends on the day. The history store, the git and the vector caches are the real ones; what stands in
//! is an embedder (`Gated`: it records the texts it was sent) and, for the gates, a stand-in sysfs. The grace of a
//! rewritten commit takes the time as an argument (`SyncReport`'s `now`), so no test waits and no clock is read.
//!
//! test-pattern: pure (D) for the store rows, which are read after `sync` returns; handshake (C) for the project rows:
//! tier 2 takes one permit per pass (test-hooks) and each wait is on the status it publishes, never a sleep.
#![cfg(feature = "test-hooks")]

use hrafn::state::{POISON_RETRY, SkipReason};
use hrafn::work::{After, Cursor, Needs};
use hrafn::{KeyKind, QuantRow, VectorCache};
use hrafn_embed::fingerprint::{Identity, builtin_record};
use muninn::search::caches::Caches;
use muninn::search::send::Gate;
use norn::deny::SharedDeny;
/// A test process's vector caches by state directory: `Caches::shared(state)` is the one [`Caches`] of a state while
/// any test holds it (the hub holds its own, [`Caches::new`]).
mod shared_caches {
    use muninn::search::caches::{CacheSet, Caches};
    use std::path::Path;
    use std::sync::{Arc, LazyLock};

    static SET: LazyLock<CacheSet> = LazyLock::new(CacheSet::default);

    pub trait Shared {
        fn shared(state: &Path) -> Arc<Caches>;
    }

    impl Shared for Caches {
        fn shared(state: &Path) -> Arc<Caches> {
            SET.of(state)
        }
    }
}
use muninn::search::engine::TOO_LONG;
use muninn::search::history::{
    CommitsQuery, Filter, GRACE_SECS, History, Target, Treat, WIDE_KEEP,
};
use muninn::search::manage::{PauseWhy, RootState};
use muninn::search::project::{Project, ProjectSpec, Tier2, Wait};
use muninn::search::sources::{Failed, FillOutcome, Item, Sends, Source, SourceChain, SourceKind};
use muninn::search::{EMBED_TEXT_VERSION, TEST_TINY};
use shared_caches::Shared as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;
use urdr::graph::search::{BoxFuture, EmbedError};

const DIMS: usize = 8;
/// The longest any wait on tier 2 may take before the row fails.
const LIMIT: Duration = Duration::from_secs(60);
/// The first commit's time; each commit is a minute after the one before.
const EPOCH: u64 = 1_700_000_000;
/// The time the rows read the history at, in seconds.
const T0: i64 = 1_800_000_000;

fn ident(model: &str) -> Identity {
    let mut r = builtin_record(&TEST_TINY, EMBED_TEXT_VERSION);
    r.model_id = model.into();
    Identity::new(r, model)
}

/// A repository in a temporary folder, its commits dated one minute apart.
pub(crate) struct Repo {
    _dir: tempfile::TempDir,
    pub(crate) root: PathBuf,
    n: AtomicUsize,
}

impl Repo {
    pub(crate) fn new(b: &saman::Blocking) -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let root = eitri::fs::canonicalize(b, dir.path()).unwrap().join("proj");
        eitri::fs::create_dir_all(b, &root).unwrap();
        let r = Repo {
            _dir: dir,
            root,
            n: AtomicUsize::new(0),
        };
        assert!(r.git(b, &["init", "-q", "-b", "main"]));
        r
    }

    /// `git ARGS` in the repo; whether it succeeded.
    fn git(&self, b: &saman::Blocking, args: &[&str]) -> bool {
        let at = EPOCH + 60 * self.n.fetch_add(1, Ordering::SeqCst) as u64;
        self.git_at(b, at, args)
    }

    /// `git ARGS` in the repo with its dates at AT (seconds); whether it succeeded.
    fn git_at(&self, b: &saman::Blocking, at: u64, args: &[&str]) -> bool {
        let when = format!("{at} +0000");
        let st = stofn::proc::Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["-c", "user.name=Tess", "-c", "user.email=t@example.invalid"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_DATE", &when)
            .env("GIT_COMMITTER_DATE", &when)
            .status(b)
            .unwrap();
        st.success()
    }

    pub(crate) fn ok(&self, b: &saman::Blocking, args: &[&str]) {
        assert!(self.git(b, args), "git {args:?}");
    }

    fn write(&self, b: &saman::Blocking, rel: &str, text: &str) {
        let p = self.root.join(rel);
        eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
        eitri::fs::write(b, p, text).unwrap();
    }

    pub(crate) fn head(&self, b: &saman::Blocking) -> String {
        let out = stofn::proc::Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["rev-parse", "HEAD"])
            .output(b)
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Everything in the folder committed with MESSAGE; its sha.
    fn commit(&self, b: &saman::Blocking, message: &str) -> String {
        self.ok(b, &["add", "-A"]);
        self.ok(b, &["commit", "-q", "-m", message]);
        self.head(b)
    }

    /// REL written with TEXT and committed.
    pub(crate) fn file(&self, b: &saman::Blocking, rel: &str, text: &str, message: &str) -> String {
        self.write(b, rel, text);
        self.commit(b, message)
    }
}

pub(crate) fn filter(b: &saman::Blocking, r: &Repo) -> Filter {
    Filter::read(
        b,
        &r.root,
        &Default::default(),
        Arc::new(|_: &saman::Blocking, _: &str| true),
    )
    .unwrap()
}

fn open_history(b: &saman::Blocking, r: &Repo, state: &Path) -> History {
    History::open(
        b,
        &state.join("history.db"),
        &r.root,
        muninn::parse_worker::test_parsers(b),
    )
    .unwrap()
}

/// The keys the history lacks in CACHE.
async fn lacking_items(h: &History, cache: &VectorCache) -> Vec<Item> {
    h.window(cache, &After::Start, 10_000).await.unwrap().items
}

/// The texts of the vectors the history lacks in a cache of the test model.
async fn lacking(h: &History, caches: &Caches) -> Vec<String> {
    let cache = caches.get(&ident("main")).await.unwrap();
    lacking_items(h, &cache)
        .await
        .into_iter()
        .map(|(_, _, t)| t)
        .collect()
}

fn query(text: &str) -> CommitsQuery {
    CommitsQuery {
        query: Some(text.into()),
        k: 10,
        ..CommitsQuery::default()
    }
}

/// An embedder the test steers: every text it was sent is recorded.
struct Gated {
    kind: SourceKind,
    ident: Identity,
    texts: Mutex<Vec<String>>,
    /// A batch with a text that holds this is refused as over the model's tokens.
    refuses: Option<&'static str>,
    /// A batch with a text that holds this waits for a permit of the gate, and says that it waits.
    holds: Mutex<Option<&'static str>>,
    /// The same before it asks the gate: a batch that waits to go out (a queue, a GPU hold).
    waits: Mutex<Option<&'static str>>,
    held: tokio::sync::Notify,
    gate: Semaphore,
}

impl Gated {
    fn new(kind: SourceKind, ident: &Identity) -> Arc<Gated> {
        Gated::with(kind, ident, None)
    }
    fn refusing(kind: SourceKind, ident: &Identity, marker: &'static str) -> Arc<Gated> {
        Gated::with(kind, ident, Some(marker))
    }
    fn with(kind: SourceKind, ident: &Identity, refuses: Option<&'static str>) -> Arc<Gated> {
        Arc::new(Gated {
            kind,
            ident: ident.clone(),
            texts: Mutex::new(Vec::new()),
            refuses,
            holds: Mutex::default(),
            waits: Mutex::default(),
            held: tokio::sync::Notify::new(),
            gate: Semaphore::new(0),
        })
    }
    fn texts(&self) -> Vec<String> {
        saman::lock(&self.texts).clone()
    }
}

impl Source for Gated {
    fn id(&self) -> &str {
        "e"
    }
    fn kind(&self) -> SourceKind {
        self.kind
    }
    fn identity(&self) -> Option<Identity> {
        Some(self.ident.clone())
    }
    fn may_send_text(&self) -> bool {
        true
    }
    fn max_batch(&self) -> usize {
        8
    }
    fn lookup<'a>(
        &'a self,
        _kind: KeyKind,
        keys: &'a [[u8; 32]],
        _gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Option<QuantRow>>, EmbedError>> {
        Box::pin(async move { Ok(vec![None; keys.len()]) })
    }
    fn embed<'a>(
        &'a self,
        items: &'a [Item],
        _overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move {
            let waits = *saman::lock(&self.waits);
            if waits.is_some_and(|m| items.iter().any(|(_, _, t)| t.contains(m))) {
                self.held.notify_one();
                if let Ok(permit) = self.gate.acquire().await {
                    permit.forget();
                }
            }
            let _permit = gate.may().await.map_err(|held| EmbedError(held.0))?;
            saman::lock(&self.texts).extend(items.iter().map(|(_, _, t)| t.clone()));
            let marker = *saman::lock(&self.holds);
            if marker.is_some_and(|m| items.iter().any(|(_, _, t)| t.contains(m))) {
                self.held.notify_one();
                // the gate is never closed
                if let Ok(permit) = self.gate.acquire().await {
                    permit.forget();
                }
            }
            if let Some(marker) = self.refuses
                && items.iter().any(|(_, _, t)| t.contains(marker))
            {
                return Err(EmbedError(format!("{TOO_LONG}: {marker}")));
            }
            Ok(vec![vec![0.5; DIMS]; items.len()])
        })
    }
    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>> {
        Box::pin(async move { Ok(self.ident.clone()) })
    }
}

/// 27a. After a ref moved, only the commits it added are read; with nothing new nothing is.
#[test]
fn a_moved_ref_indexes_only_new_commits() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let r = Repo::new(b);
            for i in 0..3 {
                r.file(b, "a.txt", &format!("version {i}\n"), &format!("edit {i}"));
            }
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            let rep = h.sync(&f, T0, None).await.unwrap();
            assert_eq!(rep.read, 3);
            for i in 3..5 {
                r.file(b, "a.txt", &format!("version {i}\n"), &format!("edit {i}"));
            }
            let rep = h.sync(&f, T0, None).await.unwrap();
            assert_eq!(rep.read, 2, "only the two new commits were read");
            assert_eq!(
                rep.listed, 2,
                "and only they were listed: the old tips are left out"
            );
            assert_eq!(h.counts().await.unwrap().commits, 5);
            assert_eq!(h.sync(&f, T0, None).await.unwrap().read, 0, "nothing moved");
        })
    })
    .unwrap()
}

/// The hub's stop ends a project's history: its thread is joined, it answers no more, and a second end finds nothing to
/// do.
#[test]
fn a_closed_history_answers_no_more() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let r = Repo::new(b);
            r.file(b, "a.txt", "version 0\n", "edit 0");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            assert_eq!(h.sync(&f, T0, None).await.unwrap().read, 1);
            h.close().await;
            assert!(h.counts().await.is_err(), "the store's thread has ended");
            h.close().await;
            // the file is free: a history opened on it next has the only connection, and sees the row
            let again = open_history(b, &r, state.path());
            assert_eq!(again.counts().await.unwrap().commits, 1);
        })
    })
    .unwrap()
}

/// 27a. §11's rules hold for history: an `ignore`d or `no-embed` file gets keyword rows and no vectors; a lock file
/// has its name listed and no hunk at all.
#[test]
fn ignored_files_have_no_hunk_vectors() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let caches = Caches::shared(state.path());
            let r = Repo::new(b);
            r.write(
                b,
                ".drgnx/search.toml",
                "ignore = [\"private/**\"]\nno-embed = [\"notes/**\"]\n",
            );
            r.write(b, "src/lib.rs", "fn visibleword() {}\n");
            r.write(b, "private/p.txt", "ignoredword here\n");
            r.write(b, "notes/n.txt", "noembedword here\n");
            r.write(b, "Cargo.lock", "lockword = 1\n");
            let sha = r.commit(b, "add the files");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            let texts = lacking(&h, &caches).await.join("\n");
            assert!(texts.contains("add the files"), "{texts}");
            for word in ["ignoredword", "noembedword", "lockword"] {
                assert!(!texts.contains(word), "{word} was to be embedded: {texts}");
            }
            for (word, hits) in [
                ("visibleword", 1),
                ("ignoredword", 1),
                ("noembedword", 1),
                ("lockword", 0),
            ] {
                let got = h.commits(&query(word), None).await.unwrap();
                assert_eq!(got.len(), hits, "{word}: {got:?}");
            }
            let view = h.commit(&sha, None).await.unwrap().unwrap();
            let lock = view.files.iter().find(|x| x.path == "Cargo.lock").unwrap();
            assert_eq!(lock.treat, Treat::Names, "its name is listed");
            assert!(view.hunks.iter().all(|x| x.path != "Cargo.lock"));
        })
    })
    .unwrap()
}

/// B1, decision 3. The history applies the files index's content rule: a file whose text holds a secret (a private key
/// block, a token) under an ordinary name has its name listed and no hunk, in the commit that adds it, in the one that
/// removes the secret, and in one that changes another line of it; a harmless file stays kept. The secrets are fake and
/// built here, so no literal is in the source.
#[test]
fn a_secret_inside_a_file_keeps_the_history_to_its_name() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let caches = Caches::shared(state.path());
            let r = Repo::new(b);
            let pem = format!(
                "-----{} RSA PRIVATE KEY-----\n{}\n-----END RSA PRIVATE KEY-----\n",
                "BEGIN", "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVowMTIzNDU2Nzg5"
            );
            let token = format!("gh{}_{}", "p", "a1".repeat(18));
            r.write(b, "notes.txt", &format!("pemword\n{pem}"));
            r.write(
                b,
                "log.txt",
                &format!("tokenword\nkey = {token}\nfillerline\n"),
            );
            r.write(b, "plain.txt", "plainword here\n");
            let first = r.commit(b, "add three files");
            r.ok(b, &["rm", "-q", "notes.txt"]);
            let second = r.commit(b, "drop the notes");
            r.write(
                b,
                "log.txt",
                &format!("tokenword\nkey = {token}\nchangedword\n"),
            );
            let third = r.commit(b, "change one line");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            let texts = lacking(&h, &caches).await.join("\n");
            assert!(texts.contains("add three files"), "{texts}");
            for word in ["pemword", "tokenword", "changedword", "fillerline"] {
                assert!(!texts.contains(word), "{word} was to be embedded: {texts}");
                let got = h.commits(&query(word), None).await.unwrap();
                assert!(got.is_empty(), "{word} is searchable: {got:?}");
            }
            assert_eq!(h.commits(&query("plainword"), None).await.unwrap().len(), 1);
            for (sha, path) in [
                (&first, "notes.txt"),
                (&first, "log.txt"),
                (&second, "notes.txt"),
                (&third, "log.txt"),
            ] {
                let view = h.commit(sha, None).await.unwrap().unwrap();
                let file = view.files.iter().find(|x| x.path == path).unwrap();
                assert_eq!(file.treat, Treat::Names, "{path} in {sha}");
                assert!(
                    view.hunks.iter().all(|x| x.path != path),
                    "{path}: {view:?}"
                );
            }
            let view = h.commit(&first, None).await.unwrap().unwrap();
            let plain = view.files.iter().find(|x| x.path == "plain.txt").unwrap();
            assert_eq!(plain.treat, Treat::Embed);
        })
    })
    .unwrap()
}

/// 27a. A commit of 300 files keeps its whole file list, the hunks of the first 50, and says it cut.
#[test]
fn a_wide_commit_keeps_its_file_list_and_says_it_cut() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let r = Repo::new(b);
            for i in 0..300 {
                r.write(b, &format!("w/f{i:03}.txt"), &format!("content {i}\n"));
            }
            let wide = r.commit(b, "move everything");
            let small = r.file(b, "w/f000.txt", "content zero\n", "one file");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            let view = h.commit(&wide, None).await.unwrap().unwrap();
            assert_eq!(view.files.len(), 300, "the whole file list");
            let mut paths: Vec<&str> = view.hunks.iter().map(|x| x.path.as_str()).collect();
            paths.dedup();
            assert_eq!(paths.len(), WIDE_KEEP, "the hunks of the first 50 files");
            assert!(view.cut, "it says so");
            let one = h.commit(&small, None).await.unwrap().unwrap();
            assert!(!one.cut);
        })
    })
    .unwrap()
}

/// Non-whitespace characters of TEXT (the chunk budget's unit).
fn nws(text: &str) -> usize {
    text.chars().filter(|c| !c.is_whitespace()).count()
}

/// The recall@5 run of 2026-11-29: a hunk of one line of 32,000 tokens (a minified file) went to the engine whole and
/// stopped the history's backfill ("a text of 32624 tokens is over the model's 8192"). Every history text goes
/// through the chunker's one splitter: a hunk over the budget is split into keys under it, together the whole hunk,
/// and an oversized message is embedded as its first piece. Every key fills, and nothing is lacking after.
#[test]
fn an_oversized_hunk_and_message_are_split_under_the_budget() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let caches = Caches::shared(state.path());
            let r = Repo::new(b);
            // no two pieces alike (a piece is a key once)
            let line: String = (0..10_000).map(|i| format!("{i};")).collect();
            // one long line in a file the rules embed (a `.min.js` is listed by name only)
            r.write(b, "data/table.txt", &format!("{line}\n"));
            let body = "word ".repeat(8_000);
            let sha = r.commit(b, &format!("ship the bundle\n\n{body}"));
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            let texts = lacking(&h, &caches).await;
            let budget = hrafn::chunk::BUDGET;
            let view = h.commit(&sha, None).await.unwrap().unwrap();
            let pieces: Vec<&str> = view.hunks.iter().map(|x| x.text.as_str()).collect();
            for t in texts.iter().map(String::as_str).chain(pieces.clone()) {
                assert!(
                    nws(t) <= budget,
                    "a text of {} over the budget {budget}",
                    nws(t)
                );
            }
            let hunk: usize = pieces.iter().map(|t| nws(t)).sum();
            assert_eq!(
                hunk,
                nws(&line) + 1,
                "the hunk's pieces are the whole hunk (its `+` too)"
            );
            assert!(
                texts.iter().any(|t| t.starts_with("ship the bundle")),
                "the message is embedded (its first piece)"
            );
            assert_eq!(
                view.body.trim(),
                body.trim(),
                "the store keeps the whole message"
            );
            fill(&h, &caches).await;
            assert!(lacking(&h, &caches).await.is_empty(), "every key filled");
        })
    })
    .unwrap()
}

/// 27a. A merge's message and file list are indexed, and its conflict resolution (the diff against both parents), not
/// what the merge brought in from the side.
#[test]
fn a_merge_indexes_its_conflict_resolution() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let r = Repo::new(b);
            r.file(b, "a.txt", "line1\nbase\nline3\n", "base");
            r.ok(b, &["checkout", "-q", "-b", "side"]);
            r.write(b, "a.txt", "line1\nsideword\nline3\n");
            r.write(b, "side.txt", "sideonlyword\n");
            r.commit(b, "the side");
            r.ok(b, &["checkout", "-q", "main"]);
            r.file(b, "a.txt", "line1\nmainword\nline3\n", "the main");
            assert!(
                !r.git(b, &["merge", "-q", "side"]),
                "the merge must conflict"
            );
            r.write(b, "a.txt", "line1\nresolvedword\nline3\n");
            let merge = r.commit(b, "merge the side");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            let view = h.commit(&merge, None).await.unwrap().unwrap();
            assert!(view.merge);
            assert!(
                view.files.iter().any(|x| x.path == "side.txt"),
                "its file list"
            );
            let text: String = view.hunks.iter().map(|x| x.text.as_str()).collect();
            assert!(text.contains("resolvedword"), "the resolution: {text}");
            assert!(
                !text.contains("sideonlyword"),
                "not what the side brought: {text}"
            );
        })
    })
    .unwrap()
}

/// 27b. A hunk's text is sent to no model, on two branches and under another path: the history sends messages only.
#[test]
fn a_cherry_pick_reuses_the_hunk_vector() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let caches = Caches::shared(state.path());
            let r = Repo::new(b);
            r.file(b, "README.txt", "a project\n", "start");
            r.ok(b, &["checkout", "-q", "-b", "other"]);
            // the message names no "cherryword": only hunk texts are counted below
            let picked = r.file(
                b,
                "lib/a.rs",
                "pub fn cherryword() {}\n",
                "add the function",
            );
            r.ok(b, &["checkout", "-q", "main"]);
            r.ok(b, &["cherry-pick", &picked]);
            r.file(
                b,
                "other/a.rs",
                "pub fn cherryword() {}\n",
                "the same, elsewhere",
            );
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            let id = ident("main");
            let src = Gated::new(SourceKind::Embed, &id);
            let cache = quiet_cache(&caches, &id).await;
            fill_history(&h, &mut chain_of(&id, &src), &mut Cursor::default(), &cache).await;
            let n = src
                .texts()
                .iter()
                .filter(|t| t.contains("cherryword"))
                .count();
            assert_eq!(n, 0, "no hunk text is sent: {:?}", src.texts());
        })
    })
    .unwrap()
}

/// 27b. A commit no indexed ref reaches stays for 14 days, then goes; a vector only it used goes with it.
#[test]
fn a_rewritten_commit_drops_after_its_grace() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let r = Repo::new(b);
            r.file(b, "a.txt", "one\n", "keep");
            r.file(b, "a.txt", "two\n", "to be rewritten away");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            assert_eq!(h.counts().await.unwrap().commits, 2);
            r.ok(b, &["reset", "-q", "--hard", "HEAD~1"]);
            let day = 24 * 3600;
            let rep = h.sync(&f, T0, None).await.unwrap();
            assert_eq!(rep.dropped, 0, "not yet");
            let rep = h.sync(&f, T0 + 13 * day, None).await.unwrap();
            assert_eq!(rep.dropped, 0, "13 days: kept");
            assert_eq!(h.counts().await.unwrap().commits, 2);
            assert!(GRACE_SECS == 14 * day);
            let rep = h.sync(&f, T0 + 15 * day, None).await.unwrap();
            assert_eq!(rep.dropped, 1, "15 days: dropped");
            assert_eq!(h.counts().await.unwrap().commits, 1);
            assert!(!rep.removed_keys.is_empty(), "the vector only it used");
        })
    })
    .unwrap()
}

/// 27c. A function added, changed twice and removed, among commits that never touch it: exactly four commits, in order.
#[test]
fn a_symbol_life_names_its_add_change_and_remove() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
        let state = tempfile::tempdir().unwrap();
        let r = Repo::new(b);
        let body = |t: i32, o: i32| {
            format!(
                "pub fn target() -> i32 {{\n    {t}\n}}\n\npub fn other() -> i32 {{\n    {o}\n}}\n"
            )
        };
        let c1 = r.file(b, "lib.rs", &body(1, 1), "add target");
        r.file(b, "lib.rs", &body(1, 2), "touch other");
        let c3 = r.file(b, "lib.rs", &body(2, 2), "change target");
        r.file(b, "lib.rs", &body(2, 3), "touch other again");
        let c5 = r.file(b, "lib.rs", &body(3, 3), "change target again");
        let c6 = r.file(b,
            "lib.rs",
            "pub fn other() -> i32 {\n    3\n}\n",
            "remove target",
        );
        let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
        h.sync(&f, T0, None).await.unwrap();
        let life = h
            .commits(
                &CommitsQuery {
                    symbol: Some("target".into()),
                    k: 20,
                    ..CommitsQuery::default()
                },
                None,
            )
            .await
            .unwrap();
        let got: Vec<(&str, Option<&str>)> = life
            .iter()
            .map(|c| (c.sha.as_str(), c.change.as_deref()))
            .collect();
        assert_eq!(
            got,
            vec![
                (c1.as_str(), Some("added")),
                (c3.as_str(), Some("changed")),
                (c5.as_str(), Some("changed")),
                (c6.as_str(), Some("removed")),
            ]
        );
    })
    })
    .unwrap()
}

/// 27c and 27d. A file moved keeps its symbols' life (the move adds and removes nothing), and `path` follows the move.
#[test]
fn a_renamed_file_keeps_its_symbol_life() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let r = Repo::new(b);
            let text = |n: i32| format!("pub fn target() -> i32 {{\n    {n}\n}}\n");
            let c1 = r.file(b, "a.rs", &text(1), "add target");
            r.ok(b, &["mv", "a.rs", "b.rs"]);
            let c2 = r.commit(b, "move a to b");
            let c3 = r.file(b, "b.rs", &text(2), "change target in its new place");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            let life = h
                .commits(
                    &CommitsQuery {
                        symbol: Some("target".into()),
                        k: 20,
                        ..CommitsQuery::default()
                    },
                    None,
                )
                .await
                .unwrap();
            let got: Vec<(&str, Option<&str>)> = life
                .iter()
                .map(|c| (c.sha.as_str(), c.change.as_deref()))
                .collect();
            assert_eq!(
                got,
                vec![(c1.as_str(), Some("added")), (c3.as_str(), Some("changed"))],
                "the move is no add and no remove"
            );
            let by_path = h
                .commits(
                    &CommitsQuery {
                        path: Some("b.rs".into()),
                        k: 20,
                        ..CommitsQuery::default()
                    },
                    None,
                )
                .await
                .unwrap();
            let shas: Vec<&str> = by_path.iter().map(|c| c.sha.as_str()).collect();
            assert_eq!(
                shas,
                vec![c3.as_str(), c2.as_str(), c1.as_str()],
                "newest first, through the move"
            );
        })
    })
    .unwrap()
}

/// 27d. A commit "stop TEI at login" is the first answer to "why is TEI off".
#[test]
fn history_hits_the_commit_that_changed_a_phrase() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let r = Repo::new(b);
            r.file(
                b,
                "web/login.html",
                "<form>login</form>\n",
                "add a login page",
            );
            let target = r.file(b, "etc/units.conf", "tei = off\n", "stop TEI at login");
            r.file(b, "src/calc.rs", "fn offset() {}\n", "fix the offset");
            r.file(b, "README.txt", "a project\n", "tidy the readme");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            let hits = h.commits(&query("why is TEI off"), None).await.unwrap();
            assert_eq!(
                hits.first().map(|c| c.sha.as_str()),
                Some(target.as_str()),
                "{hits:?}"
            );
            let first = &hits[0];
            assert_eq!(first.subject, "stop TEI at login");
            assert_eq!(first.author, "Tess");
            assert!(
                first
                    .hunk
                    .as_ref()
                    .is_some_and(|x| x.path == "etc/units.conf")
            );
        })
    })
    .unwrap()
}

/// Commits made in one second keep their order: newest first means a commit before its parents (by path, and the
/// plain listing), a symbol's life lists a parent before its child, and `changed_since` lists the ones after the
/// given commit in that second. Six commits make an order by sha all but sure to differ.
#[test]
fn commits_of_one_second_keep_their_order() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let r = Repo::new(b);
            let shas: Vec<String> = (0..6)
                .map(|n| {
                    r.write(
                        b,
                        "a.rs",
                        &format!("pub fn target() -> i32 {{\n    {n}\n}}\n"),
                    );
                    assert!(r.git_at(b, EPOCH, &["add", "-A"]));
                    assert!(r.git_at(b, EPOCH, &["commit", "-q", "-m", &format!("target {n}")]));
                    r.head(b)
                })
                .collect();
            let newest: Vec<String> = shas.iter().rev().cloned().collect();
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            let listed = |q: CommitsQuery| {
                let h = &h;
                async move {
                    h.commits(&q, None)
                        .await
                        .unwrap()
                        .into_iter()
                        .map(|c| c.sha)
                        .collect::<Vec<String>>()
                }
            };
            let by_path = CommitsQuery {
                path: Some("a.rs".into()),
                k: 10,
                ..CommitsQuery::default()
            };
            assert_eq!(listed(by_path).await, newest, "by path, newest first");
            let all = CommitsQuery {
                k: 10,
                ..CommitsQuery::default()
            };
            assert_eq!(listed(all).await, newest, "the plain listing, newest first");
            let life = CommitsQuery {
                symbol: Some("target".into()),
                k: 10,
                ..CommitsQuery::default()
            };
            assert_eq!(listed(life).await, shas, "a symbol's life, oldest first");
            let after: Vec<String> = newest[..3].to_vec();
            assert_eq!(
                h.changed_since(Target::Path("a.rs"), &shas[2])
                    .await
                    .unwrap(),
                after,
                "after the third commit, by path"
            );
            assert_eq!(
                h.changed_since(Target::Symbol("target"), &shas[2])
                    .await
                    .unwrap(),
                after,
                "after the third commit, by symbol"
            );
        })
    })
    .unwrap()
}

/// 27d. What changed after a commit, for a path and for a symbol.
#[test]
fn changed_since_answers_for_a_path_and_a_symbol() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let r = Repo::new(b);
            let text = |n: i32| format!("pub fn target() -> i32 {{\n    {n}\n}}\n");
            let c1 = r.file(b, "a.rs", &text(1), "add target");
            let c2 = r.file(b, "b.txt", "notes\n", "notes");
            let c3 = r.file(b, "a.rs", &text(2), "change target");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            let since = |t: Target<'static>, c: &str| {
                let c = c.to_string();
                let h = &h;
                async move { h.changed_since(t, &c).await.unwrap() }
            };
            assert_eq!(since(Target::Path("a.rs"), &c1).await, vec![c3.clone()]);
            assert_eq!(since(Target::Symbol("target"), &c1).await, vec![c3.clone()]);
            assert!(since(Target::Path("b.txt"), &c2).await.is_empty());
            assert!(since(Target::Path("a.rs"), &c3).await.is_empty());
            assert!(since(Target::Symbol("target"), &c3).await.is_empty());
        })
    })
    .unwrap()
}

/// Task 25's review. "After" is the commits that descend from the given one, whatever their dates say: a rebase keeps
/// a commit's author date, so a child can be dated before its parent. `changed_since` lists the child dated earlier
/// and not the parent dated later; a path's history through a move keeps the old path's commit dated after the move.
#[test]
fn changed_since_and_a_move_follow_the_parents_not_the_dates() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let r = Repo::new(b);
            let text = |n: i32| format!("pub fn target() -> i32 {{\n    {n}\n}}\n");
            let commit_at = |at: u64, message: &str| {
                assert!(r.git_at(b, at, &["add", "-A"]));
                assert!(r.git_at(b, at, &["commit", "-q", "-m", message]));
                r.head(b)
            };
            r.write(b, "a.rs", &text(1));
            commit_at(EPOCH + 1200, "add target, dated last");
            r.write(b, "b.txt", "notes\n");
            let base = commit_at(EPOCH + 600, "notes");
            r.write(b, "a.rs", &text(2));
            let child = commit_at(EPOCH + 60, "change target, dated first");
            r.write(b, "c.rs", "pub fn other() {}\n");
            commit_at(EPOCH + 1300, "add c");
            assert!(r.git_at(b, EPOCH + 1310, &["mv", "c.rs", "d.rs"]));
            commit_at(EPOCH + 30, "move c to d, dated before c was added");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            assert_eq!(
                h.changed_since(Target::Path("a.rs"), &base).await.unwrap(),
                vec![child.clone()],
                "the child dated before the base, not the parent dated after it"
            );
            assert_eq!(
                h.changed_since(Target::Symbol("target"), &base)
                    .await
                    .unwrap(),
                vec![child.clone()]
            );
            assert!(
                h.changed_since(Target::Path("a.rs"), &child)
                    .await
                    .unwrap()
                    .is_empty(),
                "nothing descends from the last change of a.rs that touches it"
            );
            let by_path = h
                .commits(
                    &CommitsQuery {
                        path: Some("d.rs".into()),
                        k: 20,
                        ..CommitsQuery::default()
                    },
                    None,
                )
                .await
                .unwrap();
            let shas: Vec<&str> = by_path.iter().map(|c| c.subject.as_str()).collect();
            assert!(shas.contains(&"add c"), "through the move: {shas:?}");
            assert!(
                shas.contains(&"move c to d, dated before c was added"),
                "{shas:?}"
            );
        })
    })
    .unwrap()
}

/// 27d. `git log -L` for one function, through the trusted git, is cut at 50 commits.
#[test]
fn an_exact_symbol_history_caps_at_fifty() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let r = Repo::new(b);
            for i in 0..60 {
                r.file(
                    b,
                    "lib.rs",
                    &format!("pub fn target() -> i32 {{ {i} }}\n"),
                    &format!("change {i}"),
                );
            }
            let h = open_history(b, &r, state.path());
            let got = h.exact_symbol("target", "lib.rs").await.unwrap();
            assert_eq!(got.len(), 50);
            assert_eq!(got[0], r.head(b), "newest first");
        })
    })
    .unwrap()
}

/// 27d. A hit whose sha the work graph has as a `commit` record names its task and plan.
#[test]
fn a_history_hit_names_its_task_when_the_graph_has_the_commit() {
    use muninn::search::history::graph::links;
    let c = urdr::open_memory().unwrap();
    c.execute_batch(urdr::graph::schema::GRAPH_DDL).unwrap();
    let add = |id: &str, kind: &str, data: &str| {
        c.execute(
            "insert into entity(id, kind, data, origin, ver, created_tx, updated_tx) values (?1, ?2, ?3, 'parsed', 1, 1, 1)",
            (id, kind, data),
        )
        .unwrap();
    };
    add("plan:p.md", "plan", "{}");
    add("task:p.md#1", "task", "{\"parent\": \"plan:p.md\"}");
    add("commit:aaaa1111", "commit", "{\"session\": \"s-7\"}");
    let (commit, task): (i64, i64) = (
        c.query_row(
            "select n from entity where id = 'commit:aaaa1111'",
            [],
            |r| r.get(0),
        )
        .unwrap(),
        c.query_row("select n from entity where id = 'task:p.md#1'", [], |r| {
            r.get(0)
        })
        .unwrap(),
    );
    c.execute(
        "insert into link(src, kind, dst, origin, tx_from) values (?1, 'implements', ?2, 'recorded', 1)",
        (commit, task),
    )
    .unwrap();
    let got = links(
        &c,
        &["aaaa1111deadbeef".to_string(), "bbbb2222cafe".to_string()],
    )
    .unwrap();
    let one = got.get("aaaa1111deadbeef").expect("the graph has it");
    assert_eq!(one.task.as_deref(), Some("task:p.md#1"));
    assert_eq!(one.plan.as_deref(), Some("plan:p.md"));
    assert_eq!(one.session.as_deref(), Some("s-7"));
    assert!(!got.contains_key("bbbb2222cafe"), "the graph lacks it");
}

// ----- the project's side: the backfill under the file index's gates -----

fn git_plain(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let st = stofn::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .status(b)
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

/// A project of three commits in the folder HOME/src/NAME, with its file list read and SOURCES added.
async fn project(
    b: &saman::Blocking,
    home: &Path,
    state: &Path,
    sources: Vec<Arc<dyn Source>>,
    power: &Path,
    permits: &Arc<Semaphore>,
) -> Project {
    // these tests wait for tier 2's work: the speed of the machine's disk must not hold it (`StoreSlow`)
    let never = Some(urdr::pressure::Limits::never_moved());
    project_judged(b, home, state, (sources, power, permits), never).await
}

/// [`project`] with the store's pressure judged by LIMITS (none: the real gauge, as a hub has it).
async fn project_judged(
    b: &saman::Blocking,
    home: &Path,
    state: &Path,
    wiring: (Vec<Arc<dyn Source>>, &Path, &Arc<Semaphore>),
    limits: Option<urdr::pressure::Limits>,
) -> Project {
    let root = home.join("src/p");
    eitri::fs::create_dir_all_async(root.join("core"))
        .await
        .unwrap();
    git_plain(b, &root, &["init", "-q", "-b", "main"]);
    for (i, word) in ["alpha", "beta", "gamma"].iter().enumerate() {
        eitri::fs::write_async(
            root.join(format!("core/{word}.el")),
            format!(";;; {word}.el\n(defun {word}-run () \"Run {word}.\" {i})\n"),
        )
        .await
        .unwrap();
        git_plain(b, &root, &["add", "-A"]);
        git_plain(b, &root, &["commit", "-q", "-m", &format!("add {word}")]);
    }
    open_project(b, home, state, wiring, limits).await
}

/// The project of the folder HOME/src/p, opened on STATE, as [`project_judged`] left it.
async fn open_project(
    b: &saman::Blocking,
    home: &Path,
    state: &Path,
    wiring: (Vec<Arc<dyn Source>>, &Path, &Arc<Semaphore>),
    limits: Option<urdr::pressure::Limits>,
) -> Project {
    let (sources, power, permits) = wiring;
    let p = Project::open(ProjectSpec {
        door: Arc::new(norn::project::Door::in_dir(b, state)),
        root: home.join("src/p"),
        caches: Caches::shared(state),
        state: state.to_path_buf(),
        deny: SharedDeny::load(b, home, &home.join(".config/drgnx")),
        parsers: muninn::parse_worker::test_parsers(b),
        config: hrafn::Config::default(),
        embedders: Vec::new(),
        power_root: power.to_path_buf(),
        base: None,
        test_permits: Some(permits.clone()),
        test_pressure: limits,
    })
    .await
    .unwrap();
    p.refresh_now().await.unwrap();
    p.add_sources(sources);
    p
}

/// Until tier 2 publishes a state F accepts.
async fn until(p: &Project, what: &str, f: impl Fn(&Tier2) -> bool) {
    let mut rx = p.status();
    stund::real::timeout(LIMIT, rx.wait_for(|s| f(&s.tier2)))
        .await
        .unwrap_or_else(|_| panic!("tier 2 never {what}: {:?}", p.status().borrow().tier2))
        .unwrap();
}

fn machine(b: &saman::Blocking, dir: &Path, load: f64) -> PathBuf {
    let cpu = dir.join("devices/system/cpu");
    eitri::fs::create_dir_all(b, &cpu).unwrap();
    eitri::fs::write(b, cpu.join("online"), "0-3\n").unwrap();
    eitri::fs::write(
        b,
        dir.join("loadavg"),
        format!("{load:.2} 1.00 1.00 2/300 42\n"),
    )
    .unwrap();
    eitri::fs::write(
        b,
        dir.join("statvfs"),
        format!("{} {}\n", 500u64 << 30, 1000u64 << 30),
    )
    .unwrap();
    dir.to_path_buf()
}

/// 27b. With no engine, the history waits for the reason the file index gives, in the same words.
#[test]
fn history_backfill_waits_with_the_file_index() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let permits = Arc::new(Semaphore::new(100));
            let p = project(
                b,
                home.path(),
                state.path(),
                Vec::new(),
                Path::new("/nonexistent"),
                &permits,
            )
            .await;
            let why = "the engine is not installed".to_string();
            let (_owner, view) = tokio::sync::watch::channel(std::sync::Arc::new(
                muninn::search::engine_owner::Snapshot {
                    version: 1,
                    machine: None,
                    state: muninn::search::engine_owner::EngineState::Off {
                        why: muninn::search::engine_owner::OffWhy::NotInstalled,
                    },
                    extra: Vec::new(),
                    bulk_hold: None,
                },
            ));
            p.set_engine_view(view);
            p.set_sources(Vec::new(), true);
            p.history_sync().await.unwrap();
            let st = p.history_status().await.unwrap();
            assert_eq!(st.commits, 3);
            assert!(st.missing > 0, "{st:?}");
            let file_index = PauseWhy::Engine(why).text();
            assert_eq!(p.state().why().map(|w| w.text()), Some(file_index.clone()));
            assert_eq!(
                st.waiting.as_deref(),
                Some(file_index.as_str()),
                "the same reason"
            );
        })
    })
    .unwrap()
}

/// B4: the real gauge. With no test limits on the store, the history backfill of a quiet machine counts its commits and
/// the store's gauge has heard the pass (its reading is the disk's, never asserted).
#[test]
fn history_backfill_reads_its_commits_under_the_real_pressure_gauge() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let permits = Arc::new(Semaphore::new(100));
            let p = project_judged(
                b,
                home.path(),
                state.path(),
                (Vec::new(), Path::new("/nonexistent"), &permits),
                None,
            )
            .await;
            p.history_sync().await.unwrap();
            let st = p.history_status().await.unwrap();
            assert_eq!(st.commits, 3);
            // the real gauge heard the pass's own events; what it reads is the disk's, so no speed is asserted
            let r = p.store().pressure();
            assert!(
                r.seen_at.is_some(),
                "the store's gauge heard nothing of the pass: {r:?}"
            );
        })
    })
    .unwrap()
}

/// 27b. An engine the user chose to run on the CPU (`cpu-idle`: only while the machine is idle) fills the history,
/// and only once the machine is idle.
#[test]
fn history_backfill_runs_on_the_cpu_the_user_chose() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state, sys) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let permits = Arc::new(Semaphore::new(1000));
            let id = ident("cpu");
            let cpu = Gated::new(SourceKind::LocalEngine, &id);
            let host = machine(b, sys.path(), 9.0);
            let p = project(
                b,
                home.path(),
                state.path(),
                vec![cpu.clone()],
                &host,
                &permits,
            )
            .await;
            p.history_sync().await.unwrap();
            p.start_tier2();
            until(&p, "held by the load", |t| *t == Tier2::Waiting(Wait::Load)).await;
            assert!(p.history_status().await.unwrap().missing > 0);
            assert!(
                !cpu.texts().iter().any(|t| t.contains("add alpha")),
                "a busy machine embedded history"
            );
            machine(b, sys.path(), 0.5);
            p.resume().await.unwrap();
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            assert_eq!(p.history_status().await.unwrap().missing, 0);
            assert!(cpu.texts().iter().any(|t| t.contains("add alpha")));
            assert_eq!(p.state(), RootState::Idle);
        })
    })
    .unwrap()
}

/// 27b. A provider of the `embed` chain (a TEI server) embeds the history; with none in the chain, nothing does.
#[test]
fn history_embeds_through_a_tei_provider_the_chain_names() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let permits = Arc::new(Semaphore::new(1000));
            let id = ident("tei");
            let tei = Gated::new(SourceKind::Embed, &id);
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let p = project(
                b,
                home.path(),
                state.path(),
                vec![tei.clone()],
                Path::new("/nonexistent"),
                &permits,
            )
            .await;
            p.history_sync().await.unwrap();
            p.start_tier2();
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            assert_eq!(p.history_status().await.unwrap().missing, 0);
            for word in ["add alpha", "add beta", "add gamma"] {
                assert!(tei.texts().iter().any(|t| t.contains(word)), "{word}");
            }
            // the chain names no provider: nothing embeds, and the history says it waits
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let none = project(
                b,
                home.path(),
                state.path(),
                Vec::new(),
                Path::new("/nonexistent"),
                &permits,
            )
            .await;
            none.history_sync().await.unwrap();
            none.start_tier2();
            until(&none, "settled", |t| *t != Tier2::Waiting(Wait::User)).await;
            let st = none.history_status().await.unwrap();
            assert!(st.missing > 0 && st.waiting.is_some(), "{st:?}");
        })
    })
    .unwrap()
}

/// The status counts the vectors of commits as written. A commit that removes a file adds no file chunk, so only its
/// history vectors are new; the count still goes up (it read "0 written" while they were written).
#[test]
fn history_vectors_count_as_written() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let permits = Arc::new(Semaphore::new(1000));
            let tei = Gated::new(SourceKind::Embed, &ident("tei"));
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let p = project(
                b,
                home.path(),
                state.path(),
                vec![tei.clone()],
                Path::new("/nonexistent"),
                &permits,
            )
            .await;
            p.history_sync().await.unwrap();
            p.start_tier2();
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            let before = p.status().borrow().embedded;
            assert!(before > 0, "the first pass wrote the files' chunks");
            let root = home.path().join("src/p");
            git_plain(b, &root, &["rm", "-q", "core/alpha.el"]);
            git_plain(b, &root, &["commit", "-q", "-m", "remove alpha"]);
            p.refresh_now().await.unwrap();
            p.history_sync().await.unwrap();
            p.resume().await.unwrap();
            let mut rx = p.status();
            stund::real::timeout(LIMIT, rx.wait_for(|s| s.embedded > before))
                .await
                .unwrap_or_else(|_| panic!("no vector counted: {:?}", p.status().borrow()))
                .unwrap();
            assert!(tei.texts().iter().any(|t| t.contains("remove alpha")));
        })
    })
    .unwrap()
}

// ----- packs (27e, MP-30) -----

/// A vector for every key the history lacks in the cache of the test model (made from the key, as tier 2 would write
/// them).
async fn fill(h: &History, caches: &Caches) {
    let id = ident("main");
    let cache = caches.get(&id).await.unwrap();
    let dims = id.record.dims as usize;
    let rows: Vec<([u8; 32], Vec<f32>)> = lacking_items(h, &cache)
        .await
        .into_iter()
        .map(|(_, k, _)| (k, (0..dims).map(|i| f32::from(k[i]) + 1.0).collect()))
        .collect();
    assert!(!rows.is_empty());
    cache.put(KeyKind::Chunk, dims as u32, &rows).await.unwrap();
}

/// A repo store of one file, its vectors in the cache of the test model.
async fn one_file_store(b: &saman::Blocking, state: &Path, caches: &Caches) -> hrafn::CodeStore {
    eitri::fs::create_dir_all_async(state.join("code"))
        .await
        .unwrap();
    let s = hrafn::CodeStore::open(b, &state.join("code/s.db")).unwrap();
    let listed = vec![hrafn::Listed {
        path: "x.el".into(),
        blob: "blob-x".into(),
        class: hrafn::Class::Code,
        lang: hrafn::Lang::parse("elisp"),
        generated: false,
        embed: true,
        size: 1,
        digest: None,
        parsed: true,
    }];
    hrafn::refresh(
        &s,
        &listed,
        &hrafn::read_with(|_, _| Ok(b"(defun x-one () 1)\n".to_vec())),
        &[],
    )
    .await
    .unwrap();
    let id = ident("main");
    let c = caches.get(&id).await.unwrap();
    hrafn::hold(&s, &c, state, 1).await.unwrap();
    let dims = id.record.dims as usize;
    let rows: Vec<([u8; 32], Vec<f32>)> = hrafn::missing(&s, &c, 100)
        .await
        .unwrap()
        .into_iter()
        .filter(|(k, _, _)| *k == KeyKind::Chunk)
        .map(|(_, k, _)| (k, vec![0.25; dims]))
        .collect();
    c.put(KeyKind::Chunk, dims as u32, &rows).await.unwrap();
    s
}

/// 27e. A pack holds the history's rows and vectors only when asked (`--history`): without, it has neither.
#[test]
fn history_is_out_of_a_pack_unless_asked() {
    use muninn::search::packs;
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let caches = Caches::shared(state.path());
            let r = Repo::new(b);
            let c1 = r.file(b, "a.txt", "one\n", "first words");
            let c2 = r.file(b, "a.txt", "two\n", "second words");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            fill(&h, &caches).await;
            let store = one_file_store(b, state.path(), &caches).await;
            let plain = state.path().join("plain.vpack");
            let e = packs::export(
                &caches,
                &store,
                hrafn::ExportScope::AllTrees,
                &plain,
                1,
                (None, None),
            )
            .await
            .unwrap();
            let (_, reader) = hrafn::read_pack(b, &plain).unwrap();
            assert!(reader.history_rows().unwrap().is_empty(), "no history rows");
            let with = state.path().join("with.vpack");
            let w = packs::export_with(
                &caches,
                &store,
                hrafn::ExportScope::AllTrees,
                &with,
                1,
                (None, None),
                Some(&h),
            )
            .await
            .unwrap();
            let (_, reader) = hrafn::read_pack(b, &with).unwrap();
            let rows = reader.history_rows().unwrap();
            let mut shas: Vec<String> = rows.iter().map(|(s, _, _)| s.clone()).collect();
            shas.sort();
            shas.dedup();
            let mut want = vec![c1, c2];
            want.sort();
            assert_eq!(shas, want, "a row per commit");
            assert!(w.keys > e.keys, "its vectors too: {} > {}", w.keys, e.keys);
        })
    })
    .unwrap()
}

/// 27e. An imported pack's history rows of a commit the clone lacks are dropped, their vectors with them; those of a
/// commit it has are kept.
#[test]
fn an_imported_pack_drops_unknown_shas() {
    use muninn::search::packs;
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (sa, sb) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let a_caches = Caches::shared(sa.path());
            let r = Repo::new(b);
            let shared = r.file(b, "a.txt", "one\n", "the commit both have");
            // the clone is made before the second commit
            let clone = r.root.parent().unwrap().join("clone");
            r.ok(b, &["clone", "-q", ".", clone.to_str().unwrap()]);
            let only_a = r.file(b, "a.txt", "two\n", "the commit only a has");
            let (ha, f) = (open_history(b, &r, sa.path()), filter(b, &r));
            ha.sync(&f, T0, None).await.unwrap();
            fill(&ha, &a_caches).await;
            let store = one_file_store(b, sa.path(), &a_caches).await;
            let pack = sa.path().join("p.vpack");
            packs::export_with(
                &a_caches,
                &store,
                hrafn::ExportScope::AllTrees,
                &pack,
                1,
                (None, None),
                Some(&ha),
            )
            .await
            .unwrap();
            let rows = hrafn::read_pack(b, &pack)
                .unwrap()
                .1
                .history_rows()
                .unwrap();
            let of = |sha: &str| rows.iter().filter(|(s, _, _)| s == sha).count() as u64;
            assert!(of(&shared) > 0 && of(&only_a) > 0);
            // machine b: the clone's history, and the pack
            let b_caches = Caches::shared(sb.path());
            let hb = History::open(
                b,
                &sb.path().join("history.db"),
                &clone,
                muninn::parse_worker::test_parsers(b),
            )
            .unwrap();
            let fb = Filter::read(
                b,
                &clone,
                &Default::default(),
                Arc::new(|_: &saman::Blocking, _: &str| true),
            )
            .unwrap();
            hb.sync(&fb, T0, None).await.unwrap();
            let got = packs::import_with(
                &b_caches,
                &pack,
                &[],
                &[&hb],
                &[ident("main").fp],
                false,
                5_000,
            )
            .await
            .unwrap();
            assert_eq!(
                (got.history_kept, got.history_dropped),
                (of(&shared), of(&only_a))
            );
            // what b lacks now is none of the shared commit's, and every one of the other's
            let cache = b_caches.get(&ident("main")).await.unwrap();
            let lacking: Vec<String> = lacking_items(&hb, &cache)
                .await
                .into_iter()
                .map(|(_, _, t)| t)
                .collect();
            assert!(
                lacking.is_empty(),
                "the shared commit's vectors came in: {lacking:?}"
            );
            let ka = a_caches.get(&ident("main")).await.unwrap();
            assert!(
                lacking_items(&ha, &ka).await.is_empty(),
                "a has all its vectors"
            );
            let a_only_keys = ha.commit_keys(&only_a).await.unwrap();
            assert!(!a_only_keys.is_empty());
            let has = cache.has(KeyKind::Chunk, &a_only_keys).await.unwrap();
            assert!(
                has.iter().all(|h| !h),
                "the dropped commit's vectors stayed out"
            );
        })
    })
    .unwrap()
}

/// Task 25's review. A history whose checkout was away long enough to be released holds its keys again at its next
/// report, though its key set did not change: a report always refreshes the holder.
#[test]
fn a_released_history_holds_its_keys_again_at_its_next_report() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let caches = Caches::shared(state.path());
            let r = Repo::new(b);
            let c1 = r.file(b, "a.txt", "one\n", "first words");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            fill(&h, &caches).await;
            let cache = caches.get(&ident("main")).await.unwrap();
            let keys = h.commit_keys(&c1).await.unwrap();
            assert!(!keys.is_empty());
            h.hold(&cache, 1_000).await.unwrap();
            assert!(
                cache
                    .referenced(KeyKind::Chunk, &keys)
                    .await
                    .unwrap()
                    .iter()
                    .all(|x| *x)
            );
            // the checkout is away: released
            let away = r.root.with_extension("away");
            let mv = |from: &Path, to: &Path| {
                let st = stofn::proc::Command::new("mv")
                    .arg(from)
                    .arg(to)
                    .status(b)
                    .unwrap();
                assert!(st.success(), "mv {from:?} {to:?}");
            };
            mv(&r.root, &away);
            assert_eq!(cache.release_gone(10_000, Duration::ZERO).await.unwrap(), 1);
            assert!(
                cache
                    .referenced(KeyKind::Chunk, &keys)
                    .await
                    .unwrap()
                    .iter()
                    .all(|x| !*x)
            );
            // back, and the next report holds the same keys again
            mv(&away, &r.root);
            h.hold(&cache, 20_000).await.unwrap();
            assert!(
                cache
                    .referenced(KeyKind::Chunk, &keys)
                    .await
                    .unwrap()
                    .iter()
                    .all(|x| *x),
                "held again"
            );
        })
    })
    .unwrap()
}

/// A dead part shows a state. A git that cannot list the nested repositories (its index is damaged) is an error of the
/// filter's read, not a filter that quietly lacks the nested repositories' rules.
#[test]
fn a_filter_read_over_a_git_that_cannot_list_is_an_error() {
    saman::entry(|b| {
        let r = Repo::new(b);
        r.file(b, "a.txt", "one\n", "one");
        eitri::fs::write(b, r.root.join(".git/index"), "not an index").unwrap();
        let got = Filter::read(
            b,
            &r.root,
            &Default::default(),
            Arc::new(|_: &saman::Blocking, _: &str| true),
        );
        assert!(got.is_err(), "the read says git could not list");
    })
    .unwrap()
}

// ----- the history's vector work -----

/// The cache of ID, its disk judged by limits that never move, so no fill waits for the machine.
pub(crate) async fn quiet_cache(caches: &Caches, id: &Identity) -> Arc<VectorCache> {
    let cache = caches.get(id).await.unwrap();
    cache
        .observe_pressure(urdr::pressure::Event::JudgeBy(
            urdr::pressure::Limits::never_moved(),
        ))
        .await
        .unwrap();
    cache
}

/// The history's keys filled through CHAIN until it takes no more.
async fn fill_history(
    h: &History,
    chain: &mut SourceChain,
    cursor: &mut Cursor,
    cache: &VectorCache,
) {
    loop {
        let out = chain
            .step(h, cursor, cache, eykt::clock::now(), &mut 0)
            .await
            .unwrap();
        if !matches!(out, FillOutcome::Filled { .. }) {
            break;
        }
    }
}

fn chain_of(id: &Identity, src: &Arc<Gated>) -> SourceChain {
    chain_over(id, src.clone())
}

/// A chain for ID's model over SOURCE, under a deny-list that keeps nothing out.
pub(crate) fn chain_over(id: &Identity, source: Arc<dyn Source>) -> SourceChain {
    let deny = SharedDeny::empty();
    let judged = deny.held().now();
    SourceChain::new(id.fp, vec![source], Arc::new(Sends::new(deny, judged)))
}

/// Whether CACHE has the vector of the message TEXT.
async fn has_message(cache: &VectorCache, text: &str) -> bool {
    cache
        .has(KeyKind::Chunk, &[hrafn::chunk_key(text)])
        .await
        .unwrap()[0]
}

/// The history sends each commit's message to the model, the newest first, and no text of a diff.
#[test]
fn only_messages_are_sent_newest_first() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let caches = Caches::shared(state.path());
            let r = Repo::new(b);
            r.file(b, "a.txt", "one\n", "first words");
            r.file(b, "a.txt", "two\n", "second words");
            r.file(b, "b.txt", "three\n", "third words");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            let id = ident("main");
            let src = Gated::new(SourceKind::Embed, &id);
            let cache = quiet_cache(&caches, &id).await;
            fill_history(&h, &mut chain_of(&id, &src), &mut Cursor::default(), &cache).await;
            assert_eq!(src.texts(), ["third words", "second words", "first words"]);
        })
    })
    .unwrap()
}

/// A diff vector made before stays, is still held, and still ranks the commit it was of; no other diff piece gets one.
#[test]
fn a_diff_vector_that_exists_stays_and_still_ranks() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let caches = Caches::shared(state.path());
            let r = Repo::new(b);
            let first = r.file(b, "a.txt", "alpha\n", "first words");
            let second = r.file(b, "b.txt", "beta\n", "second words");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            let id = ident("main");
            let cache = quiet_cache(&caches, &id).await;
            let hunks = |keys: Vec<[u8; 32]>, message: &str| -> Vec<[u8; 32]> {
                let message = hrafn::chunk_key(message);
                keys.into_iter().filter(|k| *k != message).collect()
            };
            let diff = hunks(h.commit_keys(&first).await.unwrap(), "first words");
            let other = hunks(h.commit_keys(&second).await.unwrap(), "second words");
            assert!(!diff.is_empty() && !other.is_empty());
            let dims = id.record.dims as usize;
            let mut vector = vec![0.0; dims];
            vector[0] = 1.0;
            let rows: Vec<([u8; 32], Vec<f32>)> =
                diff.iter().map(|k| (*k, vector.clone())).collect();
            cache.put(KeyKind::Chunk, dims as u32, &rows).await.unwrap();
            h.hold(&cache, T0 * 1000).await.unwrap();
            // a diff vector ranks a commit whose hunk the words find
            let q = CommitsQuery {
                query: Some("alpha".into()),
                k: 10,
                ..CommitsQuery::default()
            };
            let before = h.commits(&q, Some((&cache, &vector))).await.unwrap();
            assert_eq!(before[0].sha, first);
            assert!(before[0].routes.contains(&"vector"), "{before:?}");
            h.sync(&f, T0, None).await.unwrap();
            let src = Gated::new(SourceKind::Embed, &id);
            fill_history(&h, &mut chain_of(&id, &src), &mut Cursor::default(), &cache).await;
            h.hold(&cache, T0 * 1000 + 1).await.unwrap();
            cache.collect(0).await.unwrap();
            assert!(
                has_message(&cache, "first words").await
                    && has_message(&cache, "second words").await,
                "the messages have vectors"
            );
            let has = cache.has(KeyKind::Chunk, &diff).await.unwrap();
            assert!(has.iter().all(|x| *x), "the diff vector is still there");
            let held = cache.referenced(KeyKind::Chunk, &diff).await.unwrap();
            assert!(held.iter().all(|x| *x), "and still held");
            let none = cache.has(KeyKind::Chunk, &other).await.unwrap();
            assert!(none.iter().all(|x| !x), "no other diff piece has a vector");
            let after = h.commits(&q, Some((&cache, &vector))).await.unwrap();
            assert_eq!(after[0].sha, first, "the same order");
            assert!(after[0].routes.contains(&"vector"), "{after:?}");
        })
    })
    .unwrap()
}

/// A message over the model's tokens is sent one time: the refusal is kept, over a restart too.
#[test]
fn a_message_that_is_too_long_for_the_engine_is_asked_once() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let caches = Caches::shared(state.path());
            let r = Repo::new(b);
            r.file(b, "a.txt", "one\n", "long words");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            let id = ident("main");
            let src = Gated::refusing(SourceKind::Embed, &id, "long words");
            let cache = quiet_cache(&caches, &id).await;
            let (mut chain, mut cursor) = (chain_of(&id, &src), Cursor::default());
            for _ in 0..3 {
                fill_history(&h, &mut chain, &mut cursor, &cache).await;
            }
            h.close().await;
            let h = open_history(b, &r, state.path());
            fill_history(&h, &mut chain_of(&id, &src), &mut Cursor::default(), &cache).await;
            assert_eq!(src.texts(), ["long words"]);
        })
    })
    .unwrap()
}

/// A text that broke the model is asked again after its wait, and not one millisecond before.
#[test]
fn a_poison_message_is_asked_again_after_its_wait() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let caches = Caches::shared(state.path());
            let r = Repo::new(b);
            r.file(b, "a.txt", "one\n", "poison words");
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            let id = ident("main");
            let src = Gated::new(SourceKind::Embed, &id);
            let cache = quiet_cache(&caches, &id).await;
            let at = T0 * 1000;
            let key = hrafn::chunk_key("poison words");
            h.refuse(
                cache.fp_hex(),
                &[(KeyKind::Chunk, key, SkipReason::Poison)],
                at,
            )
            .await
            .unwrap();
            let due = at + i64::try_from(POISON_RETRY.as_millis()).unwrap();
            let mut cursor = Cursor::default();
            let early = cursor.next(&h, &cache, 8, due - 1).await.unwrap();
            assert!(early.is_empty(), "not before its wait");
            let items = cursor.next(&h, &cache, 8, due).await.unwrap();
            assert_eq!(items.len(), 1, "at its wait");
            chain_of(&id, &src)
                .fill(&cache, &items, eykt::clock::now())
                .await;
            assert_eq!(src.texts(), ["poison words"]);
        })
    })
    .unwrap()
}

/// The newest refused messages do not stop the older ones: a window of refusals only is left behind.
#[test]
fn sixty_four_refused_messages_do_not_stop_the_older_ones() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let caches = Caches::shared(state.path());
            let r = Repo::new(b);
            for i in 0..65 {
                let message = if i == 0 {
                    "the oldest words".to_string()
                } else {
                    format!("long words {i}")
                };
                let args = ["commit", "--allow-empty", "-q", "-m", &message];
                assert!(r.git_at(b, EPOCH + 60 * i, &args));
            }
            let (h, f) = (open_history(b, &r, state.path()), filter(b, &r));
            h.sync(&f, T0, None).await.unwrap();
            let id = ident("main");
            let src = Gated::refusing(SourceKind::Embed, &id, "long words");
            let cache = quiet_cache(&caches, &id).await;
            fill_history(&h, &mut chain_of(&id, &src), &mut Cursor::default(), &cache).await;
            assert!(has_message(&cache, "the oldest words").await);
        })
    })
    .unwrap()
}

/// The messages that a stop left are filled when the project opens again, with no question.
#[test]
fn the_fill_goes_on_after_a_restart_with_no_question() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let permits = Arc::new(Semaphore::new(1000));
            let none = Path::new("/nonexistent");
            let p = project(b, home.path(), state.path(), Vec::new(), none, &permits).await;
            let root = home.path().join("src/p");
            for i in 0..7 {
                let message = format!("history row {i}");
                git_plain(b, &root, &["commit", "-q", "--allow-empty", "-m", &message]);
            }
            p.history_sync().await.unwrap();
            p.close().await;
            drop(p);
            let id = ident("tei");
            let tei = Gated::new(SourceKind::Embed, &id);
            let never = Some(urdr::pressure::Limits::never_moved());
            let p = open_project(
                b,
                home.path(),
                state.path(),
                (vec![tei.clone() as Arc<dyn Source>], none, &permits),
                never,
            )
            .await;
            p.start_tier2();
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            let texts = tei.texts();
            for i in 0..7 {
                let message = format!("history row {i}");
                assert!(texts.contains(&message), "{message}: {texts:?}");
            }
            for message in ["add alpha", "add beta", "add gamma"] {
                assert!(texts.iter().any(|t| t == message), "{message}: {texts:?}");
            }
        })
    })
    .unwrap()
}

/// A commit that is read after the fill ended is newer than the place the fill reached: its message is sent too.
#[test]
fn a_commit_read_after_the_fill_is_sent() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let permits = Arc::new(Semaphore::new(1000));
            let none = Path::new("/nonexistent");
            let p = project(b, home.path(), state.path(), Vec::new(), none, &permits).await;
            let root = home.path().join("src/p");
            p.history_sync().await.unwrap();
            p.close().await;
            drop(p);
            let tei = Gated::new(SourceKind::Embed, &ident("tei"));
            let never = Some(urdr::pressure::Limits::never_moved());
            let sources = vec![tei.clone() as Arc<dyn Source>];
            let p = open_project(
                b,
                home.path(),
                state.path(),
                (sources, none, &permits),
                never,
            )
            .await;
            p.start_tier2();
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            let message = "read after the fill";
            git_plain(b, &root, &["commit", "-q", "--allow-empty", "-m", message]);
            p.history_sync().await.unwrap();
            let filled = async {
                while p.history_status().await.unwrap().missing > 0 {
                    tokio::task::yield_now().await;
                }
            };
            stund::real::timeout(LIMIT, filled)
                .await
                .expect("the new message is not sent");
            assert!(tei.texts().iter().any(|t| t == message));
        })
    })
    .unwrap()
}

/// A commit that is read while older messages still wait goes before them: the newest first.
#[test]
fn a_commit_read_during_the_fill_goes_before_the_older_messages() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let permits = Arc::new(Semaphore::new(1000));
            let none = Path::new("/nonexistent");
            let p = project(b, home.path(), state.path(), Vec::new(), none, &permits).await;
            let root = home.path().join("src/p");
            // more than three requests of messages (8 keys each), older than every other commit and a minute apart
            for i in 0..30 {
                let message = format!("older message {i:02}");
                let date = format!("@{} +0000", 1_600_000_000 + 60 * i);
                git_plain(
                    b,
                    &root,
                    &[
                        "commit",
                        "-q",
                        "--allow-empty",
                        "--date",
                        &date,
                        "-m",
                        &message,
                    ],
                );
            }
            p.history_sync().await.unwrap();
            p.close().await;
            drop(p);
            let tei = Gated::new(SourceKind::Embed, &ident("tei"));
            *saman::lock(&tei.holds) = Some("older message");
            let never = Some(urdr::pressure::Limits::never_moved());
            let sources = vec![tei.clone() as Arc<dyn Source>];
            let p = open_project(
                b,
                home.path(),
                state.path(),
                (sources, none, &permits),
                never,
            )
            .await;
            // opens the history (no commit is new)
            p.history_sync().await.unwrap();
            p.start_tier2();
            stund::real::timeout(LIMIT, tei.held.notified())
                .await
                .expect("no message is sent");
            let message = "read during the fill";
            git_plain(b, &root, &["commit", "-q", "--allow-empty", "-m", message]);
            p.history_sync().await.unwrap();
            *saman::lock(&tei.holds) = None;
            tei.gate.add_permits(1);
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            let texts = tei.texts();
            let at = |want: &str| texts.iter().position(|t| t.trim() == want);
            let (new, oldest) = (at(message), at("older message 00"));
            assert!(new.is_some() && new < oldest, "{texts:?}");
        })
    })
    .unwrap()
}

/// With the setting off no message is sent, the vectors that exist stay, and the words still find a commit. On again,
/// the fill goes on in the same project.
#[test]
fn the_setting_off_sends_nothing_and_keeps_the_vectors() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let permits = Arc::new(Semaphore::new(1000));
            let none = Path::new("/nonexistent");
            let p = project(b, home.path(), state.path(), Vec::new(), none, &permits).await;
            let root = home.path().join("src/p");
            p.history_sync().await.unwrap();
            p.close().await;
            drop(p);
            let tei = Gated::new(SourceKind::Embed, &ident("tei"));
            let never = Some(urdr::pressure::Limits::never_moved());
            let sources = vec![tei.clone() as Arc<dyn Source>];
            let p = open_project(
                b,
                home.path(),
                state.path(),
                (sources, none, &permits),
                never,
            )
            .await;
            p.start_tier2();
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            assert_eq!(p.history_status().await.unwrap().missing, 0);

            p.set_history_vectors(false);
            let message = "written while the setting is off";
            git_plain(b, &root, &["commit", "-q", "--allow-empty", "-m", message]);
            p.history_sync().await.unwrap();
            // a new file makes tier 2 run a round, which ends with the history's turn
            eitri::fs::write_async(root.join("core/delta.el"), "(defun delta-run () 4)\n")
                .await
                .unwrap();
            p.refresh_now().await.unwrap();
            let sent = |tei: &Gated, what: &str| tei.texts().iter().any(|t| t.contains(what));
            until(&p, "sent the new file", |_| sent(&tei, "delta-run")).await;
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            assert!(!sent(&tei, message), "{:?}", tei.texts());
            // the messages that are left are no work of an `index now`: it ends
            p.index_now().await.unwrap();
            let ended = async {
                while p.index_now_runs() {
                    tokio::task::yield_now().await;
                }
            };
            stund::real::timeout(LIMIT, ended)
                .await
                .expect("`index now` does not end while the setting is off");
            let st = p.history_status().await.unwrap();
            assert_eq!((st.needed, st.missing), (4, 1), "{st:?}");

            p.set_history_vectors(true);
            until(&p, "sent the message", |_| sent(&tei, message)).await;
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            assert_eq!(p.history_status().await.unwrap().missing, 0);
        })
    })
    .unwrap()
}

/// The setting goes off while the history's batch waits to go out: it is not sent.
#[test]
fn the_setting_off_stops_the_batch_that_waits() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let permits = Arc::new(Semaphore::new(1000));
            let none = Path::new("/nonexistent");
            let tei = Gated::new(SourceKind::Embed, &ident("tei"));
            *saman::lock(&tei.waits) = Some("add alpha");
            let p = project(
                b,
                home.path(),
                state.path(),
                vec![tei.clone()],
                none,
                &permits,
            )
            .await;
            p.history_sync().await.unwrap();
            p.start_tier2();
            stund::real::timeout(LIMIT, tei.held.notified())
                .await
                .expect("no history batch was asked for");
            p.set_history_vectors(false);
            tei.gate.add_permits(1000);
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            let texts = tei.texts();
            assert!(!texts.iter().any(|t| t.contains("add alpha")), "{texts:?}");
        })
    })
    .unwrap()
}

/// The status and the fill count the same messages: one a source refused is refused and not missing, and `index now`
/// ends.
#[test]
fn status_commits_and_index_now_give_one_number() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let permits = Arc::new(Semaphore::new(1000));
            let none = Path::new("/nonexistent");
            let p = project(b, home.path(), state.path(), Vec::new(), none, &permits).await;
            p.history_sync().await.unwrap();
            let st = p.history_status().await.unwrap();
            assert_eq!((st.needed, st.missing, st.refused), (3, 3, 0), "{st:?}");
            p.close().await;
            drop(p);
            let tei = Gated::refusing(SourceKind::Embed, &ident("tei"), "add beta");
            let never = Some(urdr::pressure::Limits::never_moved());
            let sources = vec![tei.clone() as Arc<dyn Source>];
            let p = open_project(
                b,
                home.path(),
                state.path(),
                (sources, none, &permits),
                never,
            )
            .await;
            p.start_tier2();
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            let st = p.history_status().await.unwrap();
            assert_eq!((st.needed, st.missing, st.refused), (3, 0, 1), "{st:?}");
            p.index_now().await.unwrap();
            until(&p, "idle after index now", |t| *t == Tier2::Idle).await;
            assert_eq!(p.history_status().await.unwrap().missing, 0);
        })
    })
    .unwrap()
}

/// A history of the number before keeps its rows and gets the empty table of the refused keys.
#[test]
fn the_step_keeps_every_row() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let state = tempfile::tempdir().unwrap();
            let db = state.path().join("history.db");
            {
                let c = urdr::open_fixture(&db).unwrap();
                c.execute_batch(
                    "create table meta(key text primary key, value text not null);
                     insert into meta values ('schema', '4');",
                )
                .unwrap();
                c.execute_batch(include_str!("../schema/history_id.db/4.sql"))
                    .unwrap();
                c.execute_batch(
                    "insert into commits values ('aa', '', 5, 'a', 'first words', '', 0, 0, x'01', null);
                     insert into hunks values (1, 'aa', 0, 'a.txt', 1, 1, '+one', x'02');
                     insert into fts values ('first words', 'aa', 0);",
                )
                .unwrap();
            }
            let h = History::open(
                b,
                &db,
                Path::new("/nonexistent"),
                muninn::parse_worker::test_parsers(b),
            )
            .unwrap();
            let counts = h.counts().await.unwrap();
            assert_eq!((counts.commits, counts.hunks), (1, 1));
            h.close().await;
            let c = urdr::open_fixture(&db).unwrap();
            let count = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
            assert_eq!(
                count("select count(*) from sqlite_schema where name = 'key_state'"),
                1,
                "the step made the table"
            );
            assert_eq!(count("select count(*) from key_state"), 0);
            assert_eq!(count("select count(*) from fts where fts match 'first'"), 1);
        })
    })
    .unwrap()
}

/// A project that nobody asked about its commits makes no history file and sends no message.
#[test]
fn a_project_with_no_history_file_makes_none() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let permits = Arc::new(Semaphore::new(1000));
            let tei = Gated::new(SourceKind::Embed, &ident("tei"));
            let p = project(
                b,
                home.path(),
                state.path(),
                vec![tei.clone()],
                Path::new("/nonexistent"),
                &permits,
            )
            .await;
            p.start_tier2();
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            assert!(
                !eitri::fs::present_async(&state.path().join("history")).await,
                "no history file"
            );
            let texts = tei.texts();
            assert!(!texts.iter().any(|t| t.starts_with("add ")), "{texts:?}");
        })
    })
    .unwrap()
}

/// A window of messages that the source refuses, each one, does not end the fill: the older messages get theirs.
#[test]
fn a_refused_window_does_not_end_the_fill() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let permits = Arc::new(Semaphore::new(1000));
            let none = Path::new("/nonexistent");
            let p = project(b, home.path(), state.path(), Vec::new(), none, &permits).await;
            let root = home.path().join("src/p");
            for i in 0..8 {
                let message = format!("refused row {i}");
                git_plain(b, &root, &["commit", "-q", "--allow-empty", "-m", &message]);
            }
            p.history_sync().await.unwrap();
            p.close().await;
            drop(p);
            let tei = Gated::refusing(SourceKind::Embed, &ident("tei"), "refused row");
            let never = Some(urdr::pressure::Limits::never_moved());
            let sources = vec![tei.clone() as Arc<dyn Source>];
            let p = open_project(
                b,
                home.path(),
                state.path(),
                (sources, none, &permits),
                never,
            )
            .await;
            p.start_tier2();
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            let st = p.history_status().await.unwrap();
            assert_eq!((st.needed, st.missing, st.refused), (11, 0, 8), "{st:?}");
        })
    })
    .unwrap()
}

/// A message with no text, or with blank characters only, is not sent and is not wanted.
#[test]
fn an_empty_message_is_not_sent_and_not_wanted() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let permits = Arc::new(Semaphore::new(1000));
            let none = Path::new("/nonexistent");
            let p = project(b, home.path(), state.path(), Vec::new(), none, &permits).await;
            let root = home.path().join("src/p");
            for message in ["", "   "] {
                let how = [
                    "commit",
                    "-q",
                    "--allow-empty",
                    "--allow-empty-message",
                    "--cleanup=verbatim",
                    "-m",
                    message,
                ];
                git_plain(b, &root, &how);
            }
            p.history_sync().await.unwrap();
            let st = p.history_status().await.unwrap();
            assert_eq!((st.needed, st.missing), (3, 3), "{st:?}");
            p.close().await;
            drop(p);
            let tei = Gated::new(SourceKind::Embed, &ident("tei"));
            let never = Some(urdr::pressure::Limits::never_moved());
            let sources = vec![tei.clone() as Arc<dyn Source>];
            let p = open_project(
                b,
                home.path(),
                state.path(),
                (sources, none, &permits),
                never,
            )
            .await;
            p.start_tier2();
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            let st = p.history_status().await.unwrap();
            assert_eq!((st.needed, st.missing), (3, 0), "{st:?}");
            let texts = tei.texts();
            assert!(texts.iter().all(|t| !t.trim().is_empty()), "{texts:?}");
        })
    })
    .unwrap()
}

/// How a [`Faulty`] source fails.
#[derive(Clone, Copy)]
enum Fault {
    /// A request with a text that holds "bad" fails, as when the engine ends at it and is started again.
    AtBad,
    /// Each request with a text of the user fails; a control text is answered.
    AllReal,
    /// Like `AtBad`, and after the first request that it answers, it ends for good.
    Ends,
    /// Each request fails, and the source knows that no text is the cause (no connection, a spent quota).
    Certain,
    /// Each request fails, with no word of why.
    Down,
}

/// What a test does in the middle of a request.
type Meanwhile = Box<dyn FnOnce() + Send>;

struct Faulty {
    ident: Identity,
    fault: Fault,
    requests: Mutex<Vec<usize>>,
    answered: AtomicUsize,
    /// What happens while the request with this number (from 1) is answered.
    meanwhile: Mutex<Option<(usize, Meanwhile)>>,
}

impl Faulty {
    fn new(fault: Fault) -> Arc<Faulty> {
        Arc::new(Faulty {
            ident: ident("faulty"),
            fault,
            requests: Mutex::default(),
            answered: AtomicUsize::new(0),
            meanwhile: Mutex::default(),
        })
    }
    fn answer(&self, items: &[Item]) -> Result<Vec<Vec<f32>>, EmbedError> {
        let n = {
            let mut requests = saman::lock(&self.requests);
            requests.push(items.len());
            requests.len()
        };
        let happens = saman::lock(&self.meanwhile).take_if(|(at, _)| *at == n);
        if let Some((_, happens)) = happens {
            happens();
        }
        let bad = items.iter().any(|(_, _, t)| t.contains("bad"));
        let control = items.iter().all(|(_, _, t)| t.starts_with("control "));
        let fails = match self.fault {
            Fault::AtBad => bad,
            Fault::AllReal => !control,
            Fault::Ends => bad || self.answered.load(Ordering::SeqCst) > 0,
            Fault::Certain | Fault::Down => true,
        };
        if fails {
            return Err(EmbedError("the engine died twice in one request".into()));
        }
        self.answered.fetch_add(1, Ordering::SeqCst);
        Ok(vec![vec![0.5; DIMS]; items.len()])
    }
}

impl Source for Faulty {
    fn id(&self) -> &str {
        "f"
    }
    fn kind(&self) -> SourceKind {
        SourceKind::Embed
    }
    fn identity(&self) -> Option<Identity> {
        Some(self.ident.clone())
    }
    fn may_send_text(&self) -> bool {
        true
    }
    fn max_batch(&self) -> usize {
        32
    }
    fn lookup<'a>(
        &'a self,
        _kind: KeyKind,
        keys: &'a [[u8; 32]],
        _gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Option<QuantRow>>, EmbedError>> {
        Box::pin(async move { Ok(vec![None; keys.len()]) })
    }
    fn embed<'a>(
        &'a self,
        items: &'a [Item],
        _overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move {
            let _permit = gate.may().await.map_err(|held| EmbedError(held.0))?;
            self.answer(items)
        })
    }
    fn embed_marked<'a>(
        &'a self,
        items: &'a [Item],
        _overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, Failed>> {
        Box::pin(async move {
            let _permit = gate.may().await.map_err(|held| EmbedError(held.0))?;
            self.answer(items).map_err(|error| Failed {
                error,
                not_the_text: matches!(self.fault, Fault::Certain),
            })
        })
    }
    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>> {
        Box::pin(async move { Ok(self.ident.clone()) })
    }
}

/// One fill of TEXTS through a chain over a source that fails as FAULT says: the outcome, the keys that it records as
/// the text's fault, whether the source is still asked, and the size of each request.
async fn faulty_fill(
    fault: Fault,
    texts: &[String],
) -> (FillOutcome, Vec<String>, bool, Vec<usize>) {
    let state = tempfile::tempdir().unwrap();
    let caches = Caches::shared(state.path());
    let source = Faulty::new(fault);
    let cache = quiet_cache(&caches, &source.ident).await;
    let items: Vec<Item> = texts
        .iter()
        .map(|t| (KeyKind::Chunk, hrafn::chunk_key(t), t.clone()))
        .collect();
    let mut chain = chain_over(&source.ident, source.clone());
    let out = chain.fill(&cache, &items, eykt::clock::now()).await;
    let skipped = chain
        .take_skipped()
        .into_iter()
        .map(|(_, key, why)| {
            assert_eq!(why, SkipReason::Poison);
            texts
                .iter()
                .find(|t| hrafn::chunk_key(t) == key)
                .unwrap()
                .clone()
        })
        .collect();
    let requests = saman::lock(&source.requests).clone();
    (out, skipped, chain.ready(eykt::clock::now()), requests)
}

fn words(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("good {i}")).collect()
}

/// A lone text at which the engine ends is that text's fault once a control text is answered and it fails again.
#[test]
fn a_lone_text_that_ends_the_engine_is_recorded_as_bad() {
    saman::block_on_current(async {
        let bad = vec!["bad text".to_string()];
        let (_, skipped, ready, requests) = faulty_fill(Fault::AtBad, &bad).await;
        assert_eq!(skipped, bad, "{requests:?}");
        assert!(ready, "the source is not down");
        assert_eq!(requests, [1, 1, 1]);
    });
}

/// One bad text of 32: the others get vectors, the bad one is recorded, with one control text.
#[test]
fn one_bad_text_of_32_costs_one_control_and_one_more_try() {
    saman::block_on_current(async {
        let mut texts = words(32);
        texts[5] = "bad text".into();
        let (out, skipped, ready, requests) = faulty_fill(Fault::AtBad, &texts).await;
        assert!(matches!(out, FillOutcome::Filled { n: 31, .. }), "{out:?}");
        assert_eq!(skipped, ["bad text"]);
        assert!(ready);
        // the batch, 5 cuts in halves, the control and the bad text once more
        assert_eq!(requests.len(), 13, "{requests:?}");
    });
}

/// A bad text in each half of the first cut: the control text says that the source is up, once, and each bad text is
/// found. The work behind them goes on.
#[test]
fn a_bad_text_in_each_half_does_not_mark_the_source_down() {
    saman::block_on_current(async {
        let mut texts = words(32);
        texts[5] = "bad text".into();
        texts[20] = "worse bad text".into();
        let (out, mut skipped, ready, requests) = faulty_fill(Fault::AtBad, &texts).await;
        assert!(matches!(out, FillOutcome::Filled { n: 30, .. }), "{out:?}");
        skipped.sort();
        assert_eq!(skipped, ["bad text", "worse bad text"]);
        assert!(ready, "{requests:?}");
    });
}

/// A window of two, both bad: the control text answers, so each is its own failure.
#[test]
fn a_window_of_two_bad_texts_records_both() {
    saman::block_on_current(async {
        let texts = vec!["bad one".to_string(), "bad two".to_string()];
        let (_, skipped, ready, requests) = faulty_fill(Fault::AtBad, &texts).await;
        assert_eq!(skipped, texts, "{requests:?}");
        assert!(ready, "the source is not down");
        // the batch, its two halves, one control, and each once more
        assert_eq!(requests, [2, 1, 1, 1, 1, 1]);
    });
}

/// A source that answers the control and no text of the user is at fault: nothing is recorded as a bad text.
#[test]
fn a_source_that_answers_no_real_text_records_nothing() {
    saman::block_on_current(async {
        let (out, skipped, ready, requests) = faulty_fill(Fault::AllReal, &words(8)).await;
        assert_eq!(out, FillOutcome::AllDown, "{requests:?}");
        assert!(skipped.is_empty(), "{skipped:?}");
        assert!(!ready, "the source is down");
    });
}

/// A lone text at a source that is down, with no word of why: one control, nothing recorded.
#[test]
fn a_lone_text_at_a_down_source_costs_one_control() {
    saman::block_on_current(async {
        let text = vec!["good one".to_string()];
        let (out, skipped, ready, requests) = faulty_fill(Fault::Down, &text).await;
        assert_eq!(out, FillOutcome::AllDown);
        assert!(skipped.is_empty() && !ready, "{skipped:?}");
        assert_eq!(requests, [1, 1]);
    });
}

/// The control text and the text that is sent once more are requests too: a list that moves before one of them stops it.
/// Nothing is recorded then.
#[test]
fn a_list_that_moves_stops_the_control_text_and_the_text_sent_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            // the list moves during the first request (the text), then during the second (the control)
            for during in [1, 2] {
                let state = tempfile::tempdir().unwrap();
                let source = Faulty::new(Fault::AtBad);
                let cache = quiet_cache(&Caches::shared(state.path()), &source.ident).await;
                let deny = SharedDeny::empty();
                let sends = Arc::new(Sends::new(deny.clone(), deny.held().now()));
                let other = norn::deny::DenyList::load(b, state.path(), state.path());
                let saves = move || deny.set(Arc::new(other));
                *saman::lock(&source.meanwhile) = Some((during, Box::new(saves)));
                let mut chain = SourceChain::new(
                    source.ident.fp,
                    vec![source.clone() as Arc<dyn Source>],
                    sends,
                );
                let text = "bad text".to_owned();
                let items = [(KeyKind::Chunk, hrafn::chunk_key(&text), text)];
                let out = chain.fill(&cache, &items, eykt::clock::now()).await;
                assert_eq!(out, FillOutcome::ListMoved, "request {during}");
                assert_eq!(saman::lock(&source.requests).len(), during);
                assert!(chain.take_skipped().is_empty());
            }
        })
    })
    .unwrap()
}

/// A source that ends after it answered a part records no text as bad, and keeps what it answered.
#[test]
fn a_source_that_ends_in_a_batch_records_nothing() {
    saman::block_on_current(async {
        let texts: Vec<String> = ["good a", "good b", "bad c", "bad d"]
            .map(String::from)
            .into();
        let (out, skipped, ready, requests) = faulty_fill(Fault::Ends, &texts).await;
        assert!(skipped.is_empty(), "{skipped:?} {requests:?}");
        assert!(
            !ready,
            "the source is down, and the rest is asked again later"
        );
        assert!(matches!(out, FillOutcome::Filled { n: 2, .. }), "{out:?}");
    });
}

/// A failure that is known not to be the text's gets no control text and no cut.
#[test]
fn a_certain_failure_gets_no_control_text() {
    saman::block_on_current(async {
        let (out, skipped, ready, requests) = faulty_fill(Fault::Certain, &words(8)).await;
        assert_eq!(out, FillOutcome::AllDown);
        assert!(skipped.is_empty() && !ready, "{skipped:?}");
        assert_eq!(requests, [8]);
    });
}
