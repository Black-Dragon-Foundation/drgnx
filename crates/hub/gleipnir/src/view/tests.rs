//! The view's rows, without a mount. test-pattern: a temp folder, and a rule that the test holds: the names of secrets of
//! the crate stig and a set of paths that the test changes.

use super::*;
use proptest::prelude::*;
use std::collections::BTreeSet;
use std::sync::Mutex;

/// What the test does inside one judgement, with the path that is judged.
type During = Box<dyn Fn(&Path) + Send>;

#[derive(Default)]
struct Fake {
    listed: Mutex<BTreeSet<PathBuf>>,
    number: AtomicU64,
    during: Mutex<Option<During>>,
}

impl Fake {
    fn list(&self, paths: &[&Path]) {
        *saman::lock(&self.listed) = paths.iter().map(|p| p.to_path_buf()).collect();
        self.number.fetch_add(1, Ordering::SeqCst);
    }

    fn keeps(&self, path: &Path) -> bool {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let listed = saman::lock(&self.listed);
        stig::secret::named(&name) || path.ancestors().any(|p| listed.contains(p))
    }
}

impl Rule for Arc<Fake> {
    fn refuses(&self, path: PathBuf) -> Answer<'_> {
        if let Some(during) = saman::lock(&self.during).take() {
            during(&path);
        }
        let why = self.keeps(&path).then(|| "kept".to_owned());
        Box::pin(async move { why })
    }

    fn number(&self) -> u64 {
        self.number.load(Ordering::SeqCst)
    }
}

struct Fx {
    _dir: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
    rule: Arc<Fake>,
    view: View<Arc<Fake>>,
}

impl Fx {
    async fn new(b: &saman::Blocking) -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let base = eitri::fs::canonicalize(b, dir.path()).unwrap();
        let root = base.join("project");
        eitri::fs::create_dir_all(b, &root).unwrap();
        let rule = Arc::new(Fake::default());
        let view = View::new(root.clone(), rule.clone()).await.unwrap();
        Fx {
            _dir: dir,
            base,
            root,
            rule,
            view,
        }
    }

    fn at(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// A save as many editors make it: a new file, renamed over the name.
    fn save(&self, b: &saman::Blocking, name: &str, text: &str) {
        eitri::replace_file(b, &self.at(name), text.as_bytes()).unwrap();
    }

    async fn text(&self, name: &str) -> Result<String, Refused> {
        let opened = self.view.open(Path::new(name)).await?;
        self.rest(&opened).await
    }

    async fn rest(&self, opened: &Opened) -> Result<String, Refused> {
        let bytes = self.view.read(opened, 0, 4096).await?;
        Ok(String::from_utf8(bytes).unwrap())
    }
}

fn private<T: std::fmt::Debug>(got: Result<T, Refused>) {
    assert!(matches!(got, Err(Refused::Private(_))), "{got:?}");
}

fn run(test: impl AsyncFnOnce(&saman::Blocking)) {
    saman::entry(|b| saman::block_on_current(test(b))).unwrap();
}

#[test]
fn a_private_name_is_listed_and_not_opened() {
    run(async |b| {
        let f = Fx::new(b).await;
        f.save(b, ".env", "made-up");
        f.save(b, "main.rs", "code");
        let names = f.view.list(Path::new("")).await.unwrap();
        let file = |n: &str| (OsString::from(n), Entry::File);
        assert_eq!(names, [file(".env"), file("main.rs")]);
        assert_eq!(f.view.attr(Path::new(".env")).await.unwrap().size, 7);
        private(f.view.open(Path::new(".env")).await);
        assert_eq!(f.text("main.rs").await.unwrap(), "code");
    });
}

#[test]
fn a_save_by_rename_stays_hidden_and_a_new_private_file_is_hidden() {
    run(async |b| {
        let f = Fx::new(b).await;
        f.save(b, ".env", "old");
        private(f.text(".env").await);
        f.save(b, ".env", "new");
        private(f.text(".env").await);
        f.save(b, "new.key", "made later");
        private(f.text("new.key").await);
    });
}

#[test]
fn a_normal_file_saved_by_rename_shows_its_new_text() {
    run(async |b| {
        let f = Fx::new(b).await;
        f.save(b, "a.txt", "one");
        assert_eq!(f.text("a.txt").await.unwrap(), "one");
        f.save(b, "a.txt", "two");
        assert_eq!(f.text("a.txt").await.unwrap(), "two");
        let part = f.view.open(Path::new("a.txt")).await.unwrap();
        assert_eq!(f.view.read(&part, 1, 9).await.unwrap(), b"wo");
    });
}

#[test]
fn a_changed_list_holds_at_the_next_open_and_stops_reads_of_an_open_file() {
    run(async |b| {
        let f = Fx::new(b).await;
        eitri::fs::create_dir_all(b, f.at("conf")).unwrap();
        f.save(b, "conf/x.txt", "text");
        f.save(b, "other.txt", "other");
        let open = f.view.open(Path::new("conf/x.txt")).await.unwrap();
        let other = f.view.open(Path::new("other.txt")).await.unwrap();
        f.rule.list(&[&f.at("conf")]);
        private(f.rest(&open).await);
        private(f.text("conf/x.txt").await);
        private(f.view.list(Path::new("conf")).await);
        assert_eq!(f.rest(&other).await.unwrap(), "other");
        // the open file stays refused when the list lets its path go again
        f.rule.list(&[]);
        private(f.rest(&open).await);
        assert_eq!(f.text("conf/x.txt").await.unwrap(), "text");
    });
}

#[test]
fn no_link_is_followed() {
    run(async |b| {
        let f = Fx::new(b).await;
        eitri::replace_file(b, &f.base.join("outside.txt"), b"outside").unwrap();
        eitri::fs::create_dir_all(b, f.base.join("away")).unwrap();
        eitri::replace_file(b, &f.base.join("away/in.txt"), b"away").unwrap();
        f.save(b, ".env", "made-up");
        eitri::fs::symlink(b, f.base.join("outside.txt"), f.at("out")).unwrap();
        eitri::fs::symlink(b, f.base.join("away"), f.at("dir")).unwrap();
        eitri::fs::symlink(b, ".env", f.at("env")).unwrap();
        for name in ["out", "dir/in.txt", "env", "../outside.txt"] {
            let got = f.view.open(Path::new(name)).await;
            assert!(matches!(got, Err(Refused::Disk(_))), "{name}: {got:?}");
        }
        assert!(f.view.list(Path::new("dir")).await.is_err());
        assert_eq!(
            f.view.link(Path::new("env")).await.unwrap(),
            Path::new(".env")
        );
        assert_eq!(
            f.view.attr(Path::new("env")).await.unwrap().kind,
            Entry::Link
        );
    });
}

#[test]
fn a_file_swapped_for_a_link_during_the_judgement_never_gives_the_text_behind_it() {
    run(async |b| {
        let f = Fx::new(b).await;
        f.save(b, ".env", "made-up");
        f.save(b, "a.txt", "normal");
        let (at, env) = (f.at("a.txt"), f.at(".env"));
        *saman::lock(&f.rule.during) = Some(Box::new(move |_| {
            let (at, env) = (at.clone(), env.clone());
            // the judgement runs on the async side, so the swap is made on a thread of its own
            let swap = saman::spawn_blocking("test-swap", move |b| {
                eitri::fs::remove_file(b, &at).unwrap();
                eitri::fs::symlink(b, &env, &at).unwrap();
            });
            while !swap.is_finished() {
                std::hint::spin_loop();
            }
        }));
        // the judged file is the opened one: its own text, or a refusal, never the text behind the link
        match f.text("a.txt").await {
            Ok(text) => assert_eq!(text, "normal"),
            Err(e) => assert!(matches!(e, Refused::Disk(_)), "{e:?}"),
        }
        assert!(f.text("a.txt").await.is_err());
    });
}

#[test]
fn a_file_renamed_after_its_open_is_judged_by_both_names() {
    run(async |b| {
        let f = Fx::new(b).await;
        f.save(b, "a.txt", "text");
        let open = f.view.open(Path::new("a.txt")).await.unwrap();
        eitri::fs::rename(b, f.at("a.txt"), f.at("b.key")).unwrap();
        f.rule.list(&[]);
        private(f.rest(&open).await);

        f.save(b, "c.key", "was a key");
        eitri::fs::rename(b, f.at("c.key"), f.at("c.txt")).unwrap();
        assert_eq!(
            f.text("c.txt").await.unwrap(),
            "was a key",
            "the path of now decides"
        );
    });
}

#[test]
fn a_file_that_left_the_folder_or_lost_its_name_is_not_read() {
    run(async |b| {
        let f = Fx::new(b).await;
        f.save(b, "a.txt", "text");
        f.save(b, "b.txt", "text");
        let moved = f.view.open(Path::new("a.txt")).await.unwrap();
        let gone = f.view.open(Path::new("b.txt")).await.unwrap();
        eitri::fs::rename(b, f.at("a.txt"), f.base.join("a.txt")).unwrap();
        eitri::fs::remove_file(b, f.at("b.txt")).unwrap();
        f.rule.list(&[]);
        private(f.rest(&moved).await);
        assert!(matches!(f.rest(&gone).await, Err(Refused::Disk(_))));
    });
}

#[derive(Clone, Debug)]
enum Act {
    Save(usize),
    Rename(usize, usize),
    Link(usize, usize),
    List(Vec<usize>),
    Read(usize),
}

const NAMES: [&str; 6] = ["a.txt", "b.txt", ".env", "d.key", "sub/e.txt", "sub"];

fn act() -> impl Strategy<Value = Act> {
    let name = || 0..NAMES.len();
    prop_oneof![
        name().prop_map(Act::Save),
        (name(), name()).prop_map(|(a, b)| Act::Rename(a, b)),
        (name(), name()).prop_map(|(a, b)| Act::Link(a, b)),
        proptest::collection::vec(name(), 0..3).prop_map(Act::List),
        name().prop_map(Act::Read),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Writes, renames, links and changes of the list in any order: a read gives the text only when no part of its path
    /// is a link and the path is not private at this moment, and then the text of the file that has the path.
    #[test]
    fn no_read_gives_the_text_of_a_private_file(acts in proptest::collection::vec(act(), 1..40)) {
        run(async |b| {
            let f = Fx::new(b).await;
            eitri::fs::create_dir_all(b, f.at("sub")).unwrap();
            for (step, act) in acts.iter().enumerate() {
                match act {
                    Act::Save(n) => {
                        // a name that a folder has now is refused: the row goes on
                        let _made =
                            eitri::replace_file(b, &f.at(NAMES[*n]), step.to_string().as_bytes());
                    }
                    Act::Rename(from, to) => {
                        let _moved = eitri::fs::rename(b, f.at(NAMES[*from]), f.at(NAMES[*to]));
                    }
                    Act::Link(to, at) => {
                        let _linked = eitri::fs::symlink(b, f.at(NAMES[*to]), f.at(NAMES[*at]));
                    }
                    Act::List(names) => {
                        let paths: Vec<PathBuf> = names.iter().map(|n| f.at(NAMES[*n])).collect();
                        f.rule.list(&paths.iter().map(PathBuf::as_path).collect::<Vec<_>>());
                    }
                    Act::Read(n) => {
                        let path = f.at(NAMES[*n]);
                        let truly = eitri::fs::canonicalize(b, &path).ok();
                        let may = truly.as_deref() == Some(path.as_path()) && !f.rule.keeps(&path);
                        let disk = eitri::read_string(b, &path, 4096).ok().filter(|_| may);
                        let got = f.text(NAMES[*n]).await.ok();
                        assert_eq!(got, disk, "step {step} of {acts:?}");
                    }
                }
            }
        });
    }
}
