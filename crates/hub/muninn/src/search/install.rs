//! A model's install: the built-in model's files, or the engine's GGUF with this machine's engine assets. Its one store
//! is a `kv` row of `runtime.db` per model ([`Install`]), and its one writer is [`Installs::apply`], which holds
//! one lock per model, so a download and an import (or two of either) never run at once. Whether a model may be used is
//! the row's, never whether its files are there: files are only what an `Installed` row describes, and a reader that
//! finds one of them gone moves the row to [`Install::NotInstalled`] through the same transition.
//!
//! The restart story, per state: `Installing` of an earlier hub run has failed (`Interrupted`; a download asked again
//! resumes its parts), one of this run goes on; `Installed`, `Failed` and `NotInstalled` stay as they are.

use hrafn_embed::ModelFile;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A model's install row.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Install {
    /// A download or an import runs (BY), since STARTED (seconds since the epoch), in the hub run RUN.
    Installing { started: u64, run: String, by: By },
    /// Verified: SHA is the sum of what was verified (the model's revision, or the GGUF's sum); ASSETS the engine assets
    /// installed with it (their ids; none for the built-in model).
    Installed {
        sha: String,
        #[serde(default)]
        assets: Vec<String>,
    },
    /// It ended without the model.
    Failed { reason: InstallFailure },
    /// It was installed, and a file it describes is gone: a download or an import installs it again.
    NotInstalled { reason: Gone },
}

/// What installs a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum By {
    /// `search/model-download`.
    Download,
    /// `search/model-import`.
    Import,
}

impl By {
    pub fn name(self) -> &'static str {
        match self {
            By::Download => "download",
            By::Import => "import",
        }
    }
}

/// Why an install failed.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum InstallFailure {
    /// The hub ended while it ran.
    Interrupted,
    /// The download failed, and how.
    Download { detail: String },
    /// The import failed, and how.
    Import { detail: String },
}

/// Why an installed model is no longer.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Gone {
    /// FILE (its path) is missing or not its size.
    FileGone { file: String },
    /// The user stopped its download; what came stays.
    Stopped,
}

impl Install {
    /// What it says, in words.
    pub fn text(&self) -> String {
        match self {
            Install::Installing { by, .. } => format!("its {} runs", by.name()),
            Install::Installed { .. } => "installed".into(),
            Install::Failed { reason } => match reason {
                InstallFailure::Interrupted => "its install was cut off when the hub ended".into(),
                InstallFailure::Download { detail } => format!("its download failed: {detail}"),
                InstallFailure::Import { detail } => format!("its import failed: {detail}"),
            },
            Install::NotInstalled {
                reason: Gone::FileGone { file },
            } => format!("{file} is gone: download or import it again"),
            Install::NotInstalled {
                reason: Gone::Stopped,
            } => "its download was stopped".into(),
        }
    }
}

/// What happens to an install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A download or an import begins.
    Start(By),
    /// It verified SHA, with the engine ASSETS.
    Done { sha: String, assets: Vec<String> },
    /// It failed, and how.
    Fail { detail: String },
    /// The user stopped its download.
    Stop,
    /// The hub started (the restart story).
    HubStart,
    /// A reader found FILE of an installed model gone.
    FileGone { file: String },
}

/// Why a transition was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// An install of this model runs in this hub (BY): a second one joins it, never runs beside it.
    Running(By),
    /// An end with no install of this run to end.
    NotRunning,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Running(by) => write!(f, "its {} runs", by.name()),
            Refused::NotRunning => write!(f, "no install of it runs"),
        }
    }
}

/// The transition of ROW under EV, in the hub run RUN at NOW (seconds since the epoch): the row after it (none: there
/// was none and there is none), or why it is refused.
pub fn step(
    row: Option<&Install>,
    ev: &Event,
    run: &str,
    now: u64,
) -> Result<Option<Install>, Refused> {
    let ours = |r: &str| r == run;
    match (row, ev) {
        (Some(Install::Installing { run: r, by, .. }), Event::Start(_)) if ours(r) => {
            Err(Refused::Running(*by))
        }
        (_, Event::Start(by)) => Ok(Some(Install::Installing {
            started: now,
            run: run.to_owned(),
            by: *by,
        })),
        (Some(Install::Installing { run: r, .. }), Event::Done { sha, assets }) if ours(r) => {
            Ok(Some(Install::Installed {
                sha: sha.clone(),
                assets: assets.clone(),
            }))
        }
        (Some(Install::Installing { run: r, by, .. }), Event::Fail { detail }) if ours(r) => {
            let detail = detail.clone();
            Ok(Some(Install::Failed {
                reason: match by {
                    By::Download => InstallFailure::Download { detail },
                    By::Import => InstallFailure::Import { detail },
                },
            }))
        }
        (Some(Install::Installing { run: r, .. }), Event::Stop) if ours(r) => {
            Ok(Some(Install::NotInstalled {
                reason: Gone::Stopped,
            }))
        }
        (_, Event::Done { .. } | Event::Fail { .. } | Event::Stop) => Err(Refused::NotRunning),
        (Some(Install::Installing { run: r, .. }), Event::HubStart) if !ours(r) => {
            Ok(Some(Install::Failed {
                reason: InstallFailure::Interrupted,
            }))
        }
        (Some(Install::Installed { .. }), Event::FileGone { file }) => {
            Ok(Some(Install::NotInstalled {
                reason: Gone::FileGone { file: file.clone() },
            }))
        }
        (_, Event::HubStart | Event::FileGone { .. }) => Ok(row.cloned()),
    }
}

/// An installed model as a reader sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ready {
    pub sha: String,
    pub assets: Vec<String>,
    /// The row as stored: another install (or another row) is another version.
    pub version: String,
}

/// A file an install row describes: its path and, when the table knows it, its size.
pub type Described = (PathBuf, Option<u64>);

/// The installs' owner: the rows' one writer.
pub struct Installs {
    db: urdr::Handle,
    /// This hub run: an `Installing` row of another run was cut off.
    run: String,
    /// Told after each row that [`apply`](Self::apply) stored.
    stored: tokio::sync::watch::Sender<u64>,
}

/// Runs of this process, so two owners made in the same microsecond are two runs.
static RUNS: AtomicU64 = AtomicU64::new(0);

impl Installs {
    /// The owner over DB, for a new hub run.
    pub fn new(db: urdr::Handle) -> Installs {
        let micros = (crate::clock::wall_secs().max(0.0) * 1e6) as u64;
        Installs {
            db,
            run: format!(
                "{}-{micros}-{}",
                std::process::id(),
                RUNS.fetch_add(1, Ordering::Relaxed)
            ),
            stored: tokio::sync::watch::channel(0).0,
        }
    }

    /// Changes when a row changed: a model may be ready now, or gone.
    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.stored.subscribe()
    }

    /// MODEL's row; none: never asked for.
    pub async fn row(&self, model: &str) -> Option<Install> {
        let text = super::kept::install(&self.db, model).await?;
        serde_json::from_str(&text).ok()
    }

    /// The one writer: MODEL's row under EV, read and written as one job of the store's writer, so two events never
    /// read the same row. The row after it, or why not. The transition itself is [`step`], a plain `fn`; this is the
    /// store round trip around it.
    pub async fn apply(&self, model: &str, ev: Event) -> Result<Option<Install>, Refused> {
        let run = self.run.clone();
        let now = crate::clock::wall_secs().max(0.0) as u64;
        let name = model.to_owned();
        let (stored, out) = super::kept::change_install(&self.db, model, move |old| {
            let row: Option<Install> = old.and_then(|text| serde_json::from_str(&text).ok());
            match step(row.as_ref(), &ev, &run, now) {
                Err(refused) => (None, (false, Err(refused))),
                Ok(next) => {
                    let body = match &next {
                        Some(n) if next != row => match serde_json::to_string(n) {
                            Ok(text) => Some(text),
                            Err(e) => {
                                tracing::warn!("the install of {name} does not encode: {e}");
                                None
                            }
                        },
                        _ => None,
                    };
                    let stored = body.is_some();
                    (body, (stored, Ok(next)))
                }
            }
        })
        .await
        .unwrap_or((false, Ok(None)));
        if stored {
            self.stored.send_modify(|n| *n += 1);
        }
        out
    }

    /// The restart story for MODELS: an install cut off by the hub's end has failed.
    pub async fn at_start(&self, models: &[&str]) {
        for m in models {
            annall::done(self.apply(m, Event::HubStart).await, "search: install");
        }
    }

    /// MODEL as installed, when its row says so and every file FILES gives for its assets is there at its size; a file
    /// that is not moves the row to `NotInstalled` (and none is ready).
    pub async fn ready(
        &self,
        model: &str,
        files: impl FnOnce(&[String]) -> Vec<Described>,
    ) -> Option<Ready> {
        let row = self.row(model).await?;
        let Install::Installed { sha, assets } = &row else {
            return None;
        };
        let described = files(assets);
        let gone = saman::blocking::FS
            .run("muninn-install-files", move |b| {
                described.into_iter().find_map(|(p, size)| {
                    let there = eitri::fs::metadata(b, &p)
                        .is_ok_and(|m| m.is_file() && size.is_none_or(|s| s == m.len()));
                    (!there).then(|| p.display().to_string())
                })
            })
            .await;
        let gone = match gone {
            Ok(g) => g,
            Err(e) => {
                tracing::warn!("search: {model}: its files were not checked: {e}");
                return None;
            }
        };
        if let Some(file) = gone {
            tracing::warn!("search: {model}: {file} is gone");
            annall::done(
                self.apply(model, Event::FileGone { file }).await,
                "search: install",
            );
            return None;
        }
        Some(Ready {
            sha: sha.clone(),
            assets: assets.clone(),
            version: serde_json::to_string(&row).unwrap_or_default(),
        })
    }
}

/// Why an import did not install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportError {
    /// FILE is not in the folder.
    Missing { file: String },
    /// FILE does not match its sum.
    Corrupt { file: String },
    /// The disk failed.
    Io(String),
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ImportError::Missing { file } => write!(f, "{file} is not in the folder"),
            ImportError::Corrupt { file } => write!(f, "{file} does not match its sum"),
            ImportError::Io(e) => write!(f, "{e}"),
        }
    }
}

/// One phase of an import in the hub's log, with how long it took since BEGUN; the next phase's start. A slow import says
/// which part was slow.
pub(super) fn phase(name: &str, what: &str, begun: stund::Instant) -> stund::Instant {
    let now = crate::clock::now();
    let ms = now.saturating_duration_since(begun).as_millis() as u64;
    tracing::info!(phase = name, what, ms, "search: import phase");
    now
}

/// FILE from the folder FROM into DIR under NAME (the file's own name when none): its sum checked first, then linked
/// (a hard link, on the same filesystem) or copied (across filesystems; a copy is checked again), and it lands under
/// its real name only whole.
pub fn place(
    b: &saman::Blocking,
    from: &Path,
    dir: &Path,
    file: &ModelFile,
) -> Result<PathBuf, ImportError> {
    let io = |e: std::io::Error| ImportError::Io(format!("{}: {e}", file.name));
    let source = from.join(file.name);
    if !eitri::fs::is_file(b, &source) {
        return Err(ImportError::Missing {
            file: file.name.to_string(),
        });
    }
    let corrupt = || ImportError::Corrupt {
        file: file.name.to_string(),
    };
    let sum = |p: &Path| hrafn_embed::cache::sha256_file(b, p).map_err(io);
    let begun = crate::clock::now();
    if eitri::fs::metadata(b, &source).map_err(io)?.len() != file.bytes
        || sum(&source)? != file.sha256
    {
        return Err(corrupt());
    }
    let begun = phase("sum-source", file.name, begun);
    let dest = dir.join(file.name);
    if let Some(parent) = dest.parent() {
        eitri::fs::create_dir_all(b, parent).map_err(io)?;
    }
    let part = dir.join(format!("{}.import", file.name));
    if eitri::fs::present(b, &part) {
        eitri::fs::remove_file(b, &part).map_err(io)?;
    }
    if eitri::fs::hard_link(b, &source, &part).is_err() {
        eitri::fs::copy(b, &source, &part).map_err(io)?;
        let begun = phase("copy", file.name, begun);
        if sum(&part)? != file.sha256 {
            annall::done(eitri::fs::remove_file(b, &part), "std::fs::remove_file");
            return Err(corrupt());
        }
        phase("sum-copy", file.name, begun);
    }
    let begun = crate::clock::now();
    eitri::rename_file(b, &part, &dest).map_err(|e| ImportError::Io(e.to_string()))?;
    phase("place", file.name, begun);
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(f: impl std::future::Future<Output = ()>) {
        saman::block_on_current(f)
    }

    /// F7: the restart story is the row's: an install of an earlier run has failed (cut off), one of this run goes on,
    /// an installed one stays; a second hub start changes nothing more.
    #[test]
    fn a_restart_fails_only_an_earlier_runs_install() {
        run(async {
            let dir = tempfile::tempdir().unwrap();
            {
                let (store, db) = crate::search::kept::open_test(dir.path()).await;
                let first = Installs::new(db);
                assert_eq!(first.row("m").await, None);
                first.apply("m", Event::Start(By::Download)).await.unwrap();
                first.apply("n", Event::Start(By::Import)).await.unwrap();
                first
                    .apply(
                        "n",
                        Event::Done {
                            sha: "ab".into(),
                            assets: Vec::new(),
                        },
                    )
                    .await
                    .unwrap();
                // joined before the file is opened again (a dropped store only queues its stop)
                drop(first);
                crate::search::kept::end_test(store).await;
            }
            let (_store, db) = crate::search::kept::open_test(dir.path()).await;
            let next = Installs::new(db);
            next.apply("o", Event::Start(By::Download)).await.unwrap();
            for _ in 0..2 {
                next.at_start(&["m", "n", "o"]).await;
                assert_eq!(
                    next.row("m").await,
                    Some(Install::Failed {
                        reason: InstallFailure::Interrupted
                    })
                );
                assert_eq!(
                    next.row("n").await,
                    Some(Install::Installed {
                        sha: "ab".into(),
                        assets: Vec::new()
                    })
                );
                assert!(
                    matches!(next.row("o").await, Some(Install::Installing { .. })),
                    "this run's install goes on"
                );
            }
        })
    }

    /// F7: a download begun before the hub's start story runs (configure spawns it) is this run's: the story leaves it,
    /// a second download joins it, and its end makes one install.
    #[test]
    fn a_download_before_the_start_story_is_one_install() {
        run(async {
            let dir = tempfile::tempdir().unwrap();
            let (_store, db) = crate::search::kept::open_test(dir.path()).await;
            let i = Installs::new(db);
            i.apply("m", Event::Start(By::Download)).await.unwrap();
            i.at_start(&["m"]).await;
            assert_eq!(
                i.apply("m", Event::Start(By::Download)).await,
                Err(Refused::Running(By::Download)),
                "joined"
            );
            let done = i
                .apply(
                    "m",
                    Event::Done {
                        sha: "r".into(),
                        assets: Vec::new(),
                    },
                )
                .await
                .unwrap();
            assert_eq!(
                done,
                Some(Install::Installed {
                    sha: "r".into(),
                    assets: Vec::new()
                })
            );
        })
    }

    /// F7: a second install of a model while one runs joins it (refused, typed), whichever began first; one that
    /// ends with no install running is refused too.
    #[test]
    fn one_install_at_a_time_per_model() {
        run(async {
            let dir = tempfile::tempdir().unwrap();
            let (_store, db) = crate::search::kept::open_test(dir.path()).await;
            let i = Installs::new(db);
            i.apply("m", Event::Start(By::Download)).await.unwrap();
            assert_eq!(
                i.apply("m", Event::Start(By::Import)).await,
                Err(Refused::Running(By::Download))
            );
            assert_eq!(
                i.apply("m", Event::Start(By::Download)).await,
                Err(Refused::Running(By::Download))
            );
            i.apply("m", Event::Fail { detail: "x".into() })
                .await
                .unwrap();
            assert_eq!(
                i.apply("m", Event::Fail { detail: "y".into() }).await,
                Err(Refused::NotRunning)
            );
            assert!(i.apply("m", Event::Start(By::Import)).await.is_ok());
        })
    }

    /// F7: a reader finds an installed model's file gone: the row moves to `NotInstalled` with the file, and nothing is
    /// ready until it is installed again.
    #[test]
    fn a_gone_file_moves_the_row() {
        run(async {
            let dir = tempfile::tempdir().unwrap();
            let (_store, db) = crate::search::kept::open_test(dir.path()).await;
            let i = Installs::new(db);
            let file = dir.path().join("w.bin");
            eitri::fs::write_async(&file, b"four").await.unwrap();
            i.apply("m", Event::Start(By::Import)).await.unwrap();
            i.apply(
                "m",
                Event::Done {
                    sha: "s".into(),
                    assets: vec!["a".into()],
                },
            )
            .await
            .unwrap();
            let files = |assets: &[String]| {
                assert_eq!(assets, ["a".to_string()]);
                vec![(file.clone(), Some(4))]
            };
            let ready = i.ready("m", files).await.unwrap();
            assert_eq!((ready.sha.as_str(), ready.assets.len()), ("s", 1));
            eitri::fs::remove_file_async(&file).await.unwrap();
            assert_eq!(i.ready("m", files).await, None);
            assert_eq!(
                i.row("m").await,
                Some(Install::NotInstalled {
                    reason: Gone::FileGone {
                        file: file.display().to_string()
                    }
                })
            );
        })
    }

    /// An import checks the sum before it links or copies, and a wrong or missing file leaves nothing.
    #[test]
    fn place_checks_the_sum_first() {
        saman::entry(|b| {
            let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            eitri::fs::write(b, from.path().join("f"), b"abc").unwrap();
            let good = ModelFile {
                name: "f",
                sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                bytes: 3,
            };
            let bad = ModelFile {
                sha256: "00",
                ..good
            };
            assert_eq!(
                place(b, from.path(), to.path(), &bad),
                Err(ImportError::Corrupt { file: "f".into() })
            );
            assert!(!eitri::fs::present(b, to.path().join("f")));
            assert_eq!(
                place(b, from.path(), to.path(), &ModelFile { name: "g", ..good }),
                Err(ImportError::Missing { file: "g".into() })
            );
            let dest = place(b, from.path(), to.path(), &good).unwrap();
            assert_eq!(eitri::fs::read_to_string(b, dest).unwrap(), "abc");
        })
        .unwrap();
    }
}
