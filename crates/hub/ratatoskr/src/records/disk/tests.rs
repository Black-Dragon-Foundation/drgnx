//! The records' bytes on the disk register: both sources, against a temp state folder and a temp git repository.

use super::*;
use crate::runners::disk::{DiskRegister, DiskSource};
use forseti::disk::{Evicted, ItemKind, Why};
use sleipnir::sync::guard::{self, Df};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

const DAY: u64 = 24 * 3600;

fn now() -> u64 {
    crate::clock::wall_secs() as u64
}

/// PATH's modification time set to SECS ago (a directory's too).
fn age(path: &Path, secs: u64) {
    let t = SystemTime::UNIX_EPOCH + Duration::from_secs(now() - secs);
    File::open(path).unwrap().set_modified(t).unwrap();
}

fn put(b: &saman::Blocking, path: &Path, bytes: usize) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    eitri::fs::write(b, path, vec![b'x'; bytes]).unwrap();
}

/// A disk below the stop floor (20 GB of 1 TB): everything not active is planned.
fn low() -> Df {
    Df {
        total: 1000 * guard::GB,
        avail: 10 * guard::GB,
    }
}

fn run(b: &saman::Blocking, reg: &mut DiskRegister) -> Vec<Evicted> {
    pass(b, reg, low())
}

/// A pass of the hub's sources at DF, under the hub's own policy, with no job running.
fn pass(b: &saman::Blocking, reg: &mut DiskRegister, df: Df) -> Vec<Evicted> {
    let policy = reg.hub_policy(df.total, None);
    reg.run_sources(b, df, &policy, &std::collections::BTreeSet::new(), now())
}

struct Fx {
    _tmp: tempfile::TempDir,
    hub: PathBuf,
    backup: PathBuf,
    outside: PathBuf,
}

impl Fx {
    fn new() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let hub = tmp.path().join("state/hub");
        let backup = tmp.path().join("data/backup");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&hub).unwrap();
        std::fs::create_dir_all(&backup).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        Fx {
            _tmp: tmp,
            hub,
            backup,
            outside,
        }
    }

    fn source(&self) -> RecordsSource {
        RecordsSource::new(self.hub.clone(), self.backup.clone())
    }

    /// A records backup `<hub>/records-backup/NAME/` holding two files, AGE_S old.
    fn records_backup(&self, b: &saman::Blocking, name: &str, age_s: u64) -> PathBuf {
        let d = self.hub.join("records-backup").join(name);
        put(b, &d.join("plans/a.org"), 20_000);
        put(b, &d.join("outside/specs/b.org"), 20_000);
        age(&d, age_s);
        d
    }

    /// A nightly copy `<backup>/work-DATE.db`, AGE_S old.
    fn nightly(&self, b: &saman::Blocking, date: &str, age_s: u64) -> PathBuf {
        let f = self.backup.join(format!("work-{date}.db"));
        put(b, &f, 50_000);
        age(&f, age_s);
        f
    }
}

// [D] a temp state folder
#[test]
fn backups_report_as_register_items_with_their_sizes() {
    saman::entry(|b2| {
        let fx = Fx::new();
        fx.records_backup(b2, "2026-11-20", 5 * DAY);
        fx.records_backup(b2, "2026-11-21-2", 4 * DAY);
        fx.nightly(b2, "20261120", 5 * DAY);
        put(b2, &fx.backup.join("notes.txt"), 100);
        let mut items = fx.source().items(b2, now()).unwrap();
        items.sort_by(|a, b| a.id.cmp(&b.id));
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "records-backup/2026-11-20",
                "records-backup/2026-11-21-2",
                "store-backup/work-20261120.db"
            ],
            "other files are not the source's"
        );
        assert_eq!(items[0].kind, ItemKind::RecordsBackup);
        assert_eq!(items[2].kind, ItemKind::StoreBackup);
        assert!(items.iter().all(|i| i.owner == "records"));
        assert!(
            items[0].bytes >= 40_000,
            "two files of 20 000: {}",
            items[0].bytes
        );
        assert!(items[2].bytes >= 50_000, "{}", items[2].bytes);
        assert!(items[0].last_used <= now() - 5 * DAY + 5);
        // a state folder with nothing in it reports nothing
        let empty = Fx::new();
        assert!(empty.source().items(b2, now()).unwrap().is_empty());
    })
    .unwrap();
}

// [D] a temp state folder, the register with a source
#[test]
fn a_backup_older_than_3_days_goes_only_through_the_source() {
    saman::entry(|b| {
        let fx = Fx::new();
        let old = fx.records_backup(b, "2026-11-01", 4 * DAY);
        let young = fx.records_backup(b, "2026-11-24", 3600);
        let mut reg = DiskRegister::new();
        reg.add_source(Arc::new(fx.source()));
        let done = run(b, &mut reg);
        // below the stop floor every backup is planned (no `min-age` there); only the source removes one, and it keeps
        // its newest
        assert!(!old.exists(), "below the stop floor: removed");
        assert!(young.exists(), "the source keeps its newest backup");
        assert_eq!(done.len(), 2, "{done:?}");
        assert_eq!(done[1].id, "records-backup/2026-11-24");
        assert_eq!(done[1].refused.as_deref(), Some("records keeps it"));
        assert_eq!(done[0].id, "records-backup/2026-11-01");
        assert!(done[0].refused.is_none());
        assert!(done[0].bytes >= 40_000, "the bytes freed are reported");
        assert_eq!(done[0].why, Why::Floor);
        // above the floor nothing goes
        let old2 = fx.records_backup(b, "2026-11-02", 9 * DAY);
        let high = Df {
            total: 1000 * guard::GB,
            avail: 500 * guard::GB,
        };
        assert!(pass(b, &mut reg, high).is_empty());
        assert!(old2.exists());
    })
    .unwrap();
}

// [D] a temp state folder, the register with a source (runner disk spec §12): the engine reports the backups, with
// their sizes, and never removes one at any free space (urdr's backup policy rotates them); the source itself refuses
#[test]
fn the_engine_never_removes_a_backup() {
    saman::entry(|b| {
        let fx = Fx::new();
        let old = fx.records_backup(b, "2026-11-01", 40 * DAY);
        let nightly: Vec<PathBuf> = ["20261001", "20261002", "20261003"]
            .iter()
            .enumerate()
            .map(|(n, d)| fx.nightly(b, d, (40 + n as u64) * DAY))
            .collect();
        let src = fx.source();
        assert!(src.reports_only());
        for id in ["records-backup/2026-11-01", "store-backup/work-20261003.db"] {
            let e = src.remove(b, id).unwrap_err();
            assert_eq!(e.kind(), villa::Kind::Refused, "{id}: {e}");
        }
        let mut reg = DiskRegister::new();
        reg.add_source(Arc::new(src));
        let done = run(b, &mut reg);
        assert!(done.is_empty(), "below the stop floor too: {done:?}");
        assert!(old.exists() && nightly.iter().all(|p| p.exists()));
        let hub = reg.machine(crate::runners::disk::HUB_MACHINE).unwrap();
        let mut ids: Vec<&str> = hub.items.keys().map(String::as_str).collect();
        ids.sort_unstable();
        assert_eq!(
            ids,
            [
                "records-backup/2026-11-01",
                "store-backup/work-20261001.db",
                "store-backup/work-20261002.db",
                "store-backup/work-20261003.db"
            ]
        );
        assert!(hub.items.values().all(|i| i.bytes > 0));
    })
    .unwrap();
}

// [D] a temp state folder, the register with a source (RF2)
#[test]
fn the_newest_two_nightlies_are_never_removed() {
    saman::entry(|b| {
        let fx = Fx::new();
        let newest = fx.nightly(b, "20261110", 5 * DAY);
        let second = fx.nightly(b, "20261109", 6 * DAY);
        let third = fx.nightly(b, "20261108", 7 * DAY);
        let src = fx.source();
        assert!(src.live(b, "store-backup/work-20261110.db"));
        assert!(src.live(b, "store-backup/work-20261109.db"));
        assert!(!src.live(b, "store-backup/work-20261108.db"));
        // the source's own refusal, whoever asks
        let e = src.remove(b, "store-backup/work-20261110.db").unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Refused, "{e}");
        assert!(newest.exists());
        let mut reg = DiskRegister::new();
        reg.add_source(Arc::new(src));
        let done = run(b, &mut reg);
        assert!(newest.exists() && second.exists(), "the newest two stay");
        assert!(!third.exists(), "the third goes");
        let mut refused: Vec<&str> = done
            .iter()
            .filter(|e| e.refused.is_some())
            .map(|e| e.id.as_str())
            .collect();
        refused.sort_unstable();
        assert_eq!(
            refused,
            [
                "store-backup/work-20261109.db",
                "store-backup/work-20261110.db"
            ],
            "both refusals are recorded by the register"
        );
    })
    .unwrap();
}

// [D] a temp state folder; the excise guard is process-wide (nextest runs each row in its own process)
#[test]
fn no_backup_is_removed_during_an_excise() {
    saman::entry(|b| {
        let fx = Fx::new();
        fx.nightly(b, "20261110", 5 * DAY);
        fx.nightly(b, "20261109", 6 * DAY);
        let third = fx.nightly(b, "20261108", 7 * DAY);
        let src = fx.source();
        assert!(!src.live(b, "store-backup/work-20261108.db"));
        let excise = crate::backup_timer::excising();
        assert!(
            src.live(b, "store-backup/work-20261108.db"),
            "an excise runs"
        );
        assert_eq!(
            src.remove(b, "store-backup/work-20261108.db")
                .unwrap_err()
                .kind(),
            villa::Kind::Refused
        );
        assert!(third.exists());
        drop(excise);
        assert!(!src.live(b, "store-backup/work-20261108.db"));
        assert!(src.remove(b, "store-backup/work-20261108.db").unwrap() >= 50_000);
        assert!(!third.exists());
    })
    .unwrap();
}

// [D] a temp state folder: today's backup stays
#[test]
fn a_records_backup_made_today_is_live() {
    saman::entry(|b| {
        let fx = Fx::new();
        let today = fx.records_backup(b, "2026-11-24", 600);
        let old = fx.records_backup(b, "2026-11-01", 4 * DAY);
        let src = fx.source();
        assert!(src.live(b, "records-backup/2026-11-24"));
        assert!(!src.live(b, "records-backup/2026-11-01"));
        assert_eq!(
            src.remove(b, "records-backup/2026-11-24")
                .unwrap_err()
                .kind(),
            villa::Kind::Refused
        );
        assert!(today.exists());
        assert!(src.remove(b, "records-backup/2026-11-01").unwrap() >= 40_000);
        assert!(!old.exists());
    })
    .unwrap();
}

// [D] a temp state folder with links (RF2)
#[test]
fn a_link_out_of_the_root_is_never_followed() {
    saman::entry(|b2| {
        let fx = Fx::new();
        let precious = fx.outside.join("precious.txt");
        put(b2, &precious, 1000);
        let inner = fx.outside.join("dir/inner.txt");
        put(b2, &inner, 1000);
        // a backup holding links out of the root: they are removed as links, never followed
        let b = fx.records_backup(b2, "2026-11-01", 4 * DAY);
        std::os::unix::fs::symlink(&precious, b.join("plans/link-to-file")).unwrap();
        std::os::unix::fs::symlink(fx.outside.join("dir"), b.join("link-to-dir")).unwrap();
        age(&b, 4 * DAY); // the links touched it
        let src = fx.source();
        src.remove(b2, "records-backup/2026-11-01").unwrap();
        assert!(!b.exists(), "the backup is gone");
        assert!(
            precious.exists() && inner.exists(),
            "what the links named is untouched"
        );
        // a backup that is itself a link out: not an item, and refused
        let linked = fx.hub.join("records-backup/2026-11-02");
        std::os::unix::fs::symlink(fx.outside.join("dir"), &linked).unwrap();
        assert!(
            src.items(b2, now())
                .unwrap()
                .iter()
                .all(|i| i.id != "records-backup/2026-11-02"),
            "a link is not an item"
        );
        let e = src.remove(b2, "records-backup/2026-11-02").unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Refused, "{e}");
        assert!(inner.exists());
        // ids that climb out of the root, or name more than one component
        for id in [
            "records-backup/../../outside/precious.txt",
            "records-backup/a/b",
            "records-backup/",
            "store-backup/../x",
            "elsewhere/x",
        ] {
            let e = src.remove(b2, id).unwrap_err();
            assert_eq!(e.kind(), villa::Kind::Refused, "{id}: {e}");
        }
        assert!(precious.exists());
    })
    .unwrap();
}

// ----------------------------------------------------------------------------------------------- recordings

fn sh(b: &saman::Blocking, dir: &Path, script: &str) {
    let out = crate::proc::Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output(b)
        .unwrap();
    assert!(
        out.status.success(),
        "{script}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

struct Rx {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    root: PathBuf,
    pins: PathBuf,
}

impl Rx {
    /// A git repository whose `recordings/drgnx/` is the root.
    fn new(b: &saman::Blocking) -> Rx {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("org");
        std::fs::create_dir_all(&repo).unwrap();
        sh(
            b,
            &repo,
            "git init -q -b main && git config user.name t && git config user.email t@example.com \
             && git config commit.gpgsign false && printf 'x\\n' > README && git add . && git commit -q -m init",
        );
        let root = repo.join("recordings/drgnx");
        std::fs::create_dir_all(&root).unwrap();
        let pins = tmp.path().join("state/hub/recording-pins");
        Rx {
            _tmp: tmp,
            repo,
            root,
            pins,
        }
    }

    /// A recording NAME with the manifest's STATUS, committed, its folder AGE_S old.
    fn recording(&self, b: &saman::Blocking, name: &str, status: &str, age_s: u64) -> PathBuf {
        let d = self.root.join(name);
        let manifest = format!(
            "{{\"format\":\"drgnx-recording\",\"version\":1,\"status\":\"{status}\",\
             \"provenance\":\"live\",\"started\":\"2026-11-01T10:00:00Z\"}}\n"
        );
        std::fs::create_dir_all(&d).unwrap();
        eitri::fs::write(b, d.join("manifest.json"), manifest).unwrap();
        put(b, &d.join("llm.jsonl"), 30_000);
        sh(
            b,
            &self.repo,
            &format!("git add -A && git commit -q -m {name}"),
        );
        age(&d, age_s);
        d
    }

    fn source(&self, writing: Option<PathBuf>) -> RecordingsSource {
        let root = self.root.clone();
        RecordingsSource::new(
            Box::new(move || Some(root.clone())),
            Box::new(move || writing.clone()),
            self.pins.clone(),
        )
    }
}

// [D] a temp git repository
#[test]
fn a_recording_is_reported_with_its_size() {
    saman::entry(|b| {
        let rx = Rx::new(b);
        rx.recording(b, "2026-11-01-a", "complete", 2 * DAY);
        put(b, &rx.root.join("notes/readme.txt"), 100);
        let items = rx.source(None).items(b, now()).unwrap();
        assert_eq!(
            items.len(),
            1,
            "only a directory with a manifest is a recording"
        );
        let i = &items[0];
        assert_eq!(i.id, "recording/2026-11-01-a");
        assert_eq!(i.kind, ItemKind::Recording);
        assert_eq!(i.owner, "recordings");
        assert!(i.bytes >= 30_000, "{}", i.bytes);
        // no root set: no items, no error
        let none = RecordingsSource::new(Box::new(|| None), Box::new(|| None), rx.pins.clone());
        assert!(none.items(b, now()).unwrap().is_empty());
    })
    .unwrap();
}

// [D] a temp git repository, the register with a source
#[test]
fn a_recording_older_than_30_days_goes_through_the_source() {
    saman::entry(|b| {
        let rx = Rx::new(b);
        let old = rx.recording(b, "2026-10-01-old", "complete", 31 * DAY);
        let mid = rx.recording(b, "2026-11-10-mid", "complete", 10 * DAY);
        let mut reg = DiskRegister::new();
        reg.add_source(Arc::new(rx.source(None)));
        // a recording goes by its `max-age` (30 days) at any free space
        let high = Df {
            total: 1000 * guard::GB,
            avail: 500 * guard::GB,
        };
        let done = pass(b, &mut reg, high);
        assert!(!old.exists(), "unused 31 days: removed");
        assert!(mid.exists(), "10 days is not past the recording age");
        assert_eq!(done.len(), 1, "{done:?}");
        assert_eq!(done[0].id, "recording/2026-10-01-old");
        assert!(done[0].refused.is_none() && done[0].bytes >= 30_000);
    })
    .unwrap();
}

// [D] a temp git repository
#[test]
fn a_pinned_recording_is_never_removed() {
    saman::entry(|b| {
        let rx = Rx::new(b);
        let d = rx.recording(b, "2026-10-01-old", "complete", 40 * DAY);
        set_pin(&rx.pins, "2026-10-01-old", true).unwrap();
        let src = rx.source(None);
        assert!(src.live(b, "recording/2026-10-01-old"));
        assert_eq!(
            src.remove(b, "recording/2026-10-01-old")
                .unwrap_err()
                .kind(),
            villa::Kind::Refused
        );
        let mut reg = DiskRegister::new();
        reg.add_source(Arc::new(rx.source(None)));
        let done = run(b, &mut reg);
        assert!(d.exists(), "a pin keeps it");
        assert_eq!(done.len(), 1);
        assert!(done[0].refused.is_some(), "the refusal is recorded");
        // let go: it is past its age and clean, so it goes
        set_pin(&rx.pins, "2026-10-01-old", false).unwrap();
        assert!(!rx.source(None).live(b, "recording/2026-10-01-old"));
        let done = run(b, &mut reg);
        assert!(!d.exists());
        assert!(done.iter().any(|e| e.refused.is_none()));
    })
    .unwrap();
}

// [D] a temp git repository (RF2)
#[test]
fn a_recording_with_uncommitted_files_is_live() {
    saman::entry(|b| {
        let rx = Rx::new(b);
        let clean = rx.recording(b, "2026-10-01-clean", "complete", 40 * DAY);
        let added = rx.recording(b, "2026-10-02-added", "complete", 40 * DAY);
        let changed = rx.recording(b, "2026-10-03-changed", "complete", 40 * DAY);
        let staged = rx.recording(b, "2026-10-04-staged", "complete", 40 * DAY);
        put(b, &added.join("effects/1-1/new.txt"), 100); // untracked
        eitri::fs::write(b, changed.join("llm.jsonl"), "different bytes entirely\n").unwrap(); // modified
        eitri::fs::write(b, staged.join("llm.jsonl"), "staged bytes\n").unwrap();
        sh(b, &rx.repo, "git add recordings/drgnx/2026-10-04-staged"); // staged, not committed
        let src = rx.source(None);
        assert!(
            !src.live(b, "recording/2026-10-01-clean"),
            "committed and clean"
        );
        assert!(
            src.live(b, "recording/2026-10-02-added"),
            "an untracked file"
        );
        assert!(
            src.live(b, "recording/2026-10-03-changed"),
            "a changed file"
        );
        assert!(
            src.live(b, "recording/2026-10-04-staged"),
            "staged, not committed"
        );
        let e = src.remove(b, "recording/2026-10-02-added").unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Refused, "{e}");
        assert!(added.exists());
        // a root outside any repository: nothing is committed, so everything is live
        let tmp = tempfile::tempdir().unwrap();
        let loose = tmp.path().join("recs");
        put(b, &loose.join("r1/manifest.json"), 10);
        let root = loose.clone();
        let alone = RecordingsSource::new(
            Box::new(move || Some(root.clone())),
            Box::new(|| None),
            rx.pins.clone(),
        );
        assert!(alone.live(b, "recording/r1"));
        assert!(clean.exists());
    })
    .unwrap();
}

// [D] a temp git repository
#[test]
fn the_recording_being_written_is_live() {
    saman::entry(|b| {
        let rx = Rx::new(b);
        let written = rx.recording(b, "2026-10-01-now", "complete", 40 * DAY);
        let fresh = rx.recording(b, "2026-11-20-open", "incomplete", 2 * 3600);
        let stale = rx.recording(b, "2026-10-02-stale", "incomplete", 40 * DAY);
        let src = rx.source(Some(written.clone()));
        assert!(
            src.live(b, "recording/2026-10-01-now"),
            "the run being written"
        );
        assert!(
            src.live(b, "recording/2026-11-20-open"),
            "incomplete and younger than a day"
        );
        assert!(
            !src.live(b, "recording/2026-10-02-stale"),
            "an old incomplete one is a dead run"
        );
        assert_eq!(
            src.remove(b, "recording/2026-10-01-now")
                .unwrap_err()
                .kind(),
            villa::Kind::Refused
        );
        assert!(written.exists() && fresh.exists() && stale.exists());
    })
    .unwrap();
}

// [D] a temp git repository: what `recording list` shows
#[test]
fn recordings_list_with_their_state() {
    saman::entry(|b| {
        let rx = Rx::new(b);
        rx.recording(b, "2026-10-01-old", "complete", 40 * DAY);
        rx.recording(b, "2026-11-10-mid", "complete", 10 * DAY);
        set_pin(&rx.pins, "2026-11-10-mid", true).unwrap();
        let rows = rx.source(None).list(b, now()).unwrap();
        let got: Vec<(&str, &str, &str)> = rows
            .iter()
            .map(|r| (r.name.as_str(), r.status.as_str(), r.state))
            .collect();
        assert_eq!(
            got,
            [
                ("2026-10-01-old", "complete", "evictable"),
                ("2026-11-10-mid", "complete", "pinned")
            ]
        );
        assert_eq!(rows[0].provenance, "live");
        assert_eq!(rows[0].started, "2026-11-01T10:00:00Z");
        assert!(rows[0].bytes >= 30_000);
    })
    .unwrap();
}
