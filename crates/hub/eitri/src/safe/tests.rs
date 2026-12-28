//! The safe write under other programs and crashes.
//!
//! test-pattern: the other program and the crash are put at the write's own steps ([`At`]), so an order is forced, not
//! raced; the random test draws the steps from a seeded generator.

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;

use super::*;

mod orders;

const OLD: &[u8] = b"old\n";
const NEW: &[u8] = b"new\n";

/// A checkout (a folder with `.git`) with `a.txt` holding [`OLD`].
struct Repo {
    dir: tempfile::TempDir,
    file: PathBuf,
}

fn repo() -> Repo {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    let file = dir.path().join("a.txt");
    fs::write(&file, OLD).unwrap();
    Repo { dir, file }
}

fn request<'a>(path: &'a Path, expected: Option<&[u8]>, new: Option<&'a [u8]>) -> Request<'a> {
    Request {
        path,
        expected: expected.map(id),
        new,
        mode: None,
        op: "op-1",
        root: None,
    }
}

/// Every file below DIR.
fn files_below(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let p = e.path();
        if e.file_type().unwrap().is_dir() {
            out.extend(files_below(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// The files that a write left: everything but the file itself, the lock files and the kept texts.
fn side_files(dir: &Path, file: &Path) -> Vec<PathBuf> {
    files_below(dir)
        .into_iter()
        .filter(|p| p != file)
        .filter(|p| p.extension().is_none_or(|x| x != "lock"))
        .filter(|p| !p.components().any(|c| c.as_os_str() == "kept"))
        .collect()
}

/// The texts of the kept files below DIR.
fn kept_texts(dir: &Path) -> Vec<Vec<u8>> {
    files_below(dir)
        .into_iter()
        .filter(|p| p.components().any(|c| c.as_os_str() == "kept"))
        .map(|p| fs::read(p).unwrap())
        .collect()
}

/// A write that answered "the new text is in the file" and did not end: its recovery puts back a text that came at the
/// write, and the new text, which the caller takes for saved, is kept.
#[test]
fn a_recovery_that_undoes_a_landed_write_keeps_its_text() {
    saman::entry(|b| {
        let r = repo();
        let refused = write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
            if at == At::Compare {
                fs::write(&r.file, "theirs\n").unwrap();
            }
            // the displaced file is looked at neither by the write nor by its end
            if at == At::Swap || at == At::Look {
                return Flow::Fail;
            }
            Flow::Go
        })
        .expect_err("the steps failed");
        assert!(refused.written, "{refused}");
        recover(b, &r.file, None).unwrap();
        assert_eq!(fs::read(&r.file).unwrap(), b"theirs\n");
        assert_eq!(kept_texts(r.dir.path()), vec![NEW.to_vec()]);
    })
    .unwrap();
}

#[test]
fn a_text_that_came_after_the_compare_is_put_back_and_no_text_is_lost() {
    saman::entry(|b| {
        // one other program, between the compare and the exchange: a write and a removal
        for new in [Some(NEW), None] {
            let r = repo();
            let refused = write_at(b, &request(&r.file, Some(OLD), new), &mut |at| {
                if at == At::Compare {
                    fs::write(&r.file, "theirs\n").unwrap();
                }
                Flow::Go
            })
            .expect_err("another text came");
            assert_eq!(fs::read(&r.file).unwrap(), b"theirs\n", "new={new:?}");
            assert_eq!(refused.why, Why::ChangedAtTheWrite);
            assert_eq!(refused.expected, Some(id(OLD)));
            assert_eq!(refused.found, Some(id(b"theirs\n")));
            assert!(refused.to_string().contains("a.txt"), "{refused}");
            assert_eq!(side_files(r.dir.path(), &r.file), Vec::<PathBuf>::new());
            assert_eq!(kept_texts(r.dir.path()), Vec::<Vec<u8>>::new());
        }
        // a second program while the first text is put back: the newest one is at the path, the first one is kept
        let r = repo();
        let mut wrote = false;
        let refused = write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
            match at {
                At::Compare => fs::write(&r.file, "theirs\n").unwrap(),
                At::Back if !wrote => {
                    wrote = true;
                    fs::write(&r.file, "third\n").unwrap();
                }
                _ => {}
            }
            Flow::Go
        })
        .expect_err("another text came");
        assert!(wrote, "the write put no text back");
        assert_eq!(fs::read(&r.file).unwrap(), b"third\n");
        assert_eq!(kept_texts(r.dir.path()), vec![b"theirs\n".to_vec()]);
        assert_eq!(refused.found, Some(id(b"third\n")));
        assert_eq!(refused.kept.len(), 1, "{refused}");
    })
    .unwrap();
}

#[test]
fn a_kept_file_is_never_written_over() {
    saman::entry(|b| {
        let r = repo();
        for late in [true, false] {
            fs::write(&r.file, OLD).unwrap();
            let mut wrote = false;
            let refused = write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
                match at {
                    At::Compare => fs::write(&r.file, "theirs\n").unwrap(),
                    At::Back if !wrote => {
                        wrote = true;
                        fs::write(&r.file, "third\n").unwrap();
                    }
                    _ => {}
                }
                Flow::Go
            })
            .expect_err("another text came");
            if late {
                // a program that still has the kept file open writes into it
                fs::write(&refused.kept[0], "theirs, then more\n").unwrap();
            }
        }
        let mut kept = kept_texts(r.dir.path());
        kept.sort();
        assert_eq!(
            kept,
            vec![b"theirs\n".to_vec(), b"theirs, then more\n".to_vec()]
        );
    })
    .unwrap();
}

#[test]
fn two_writes_to_one_path_never_mix() {
    saman::entry(|b| {
        let r = repo();
        let mut second = None;
        let (tx, rx) = channel();
        let done = write_at(b, &request(&r.file, Some(OLD), Some(b"one\n")), &mut |at| {
            if at == At::Compare {
                let (file, tx) = (r.file.clone(), tx.clone());
                let thread = saman::spawn_thread("second-write", move |b| {
                    write_at(b, &request(&file, Some(OLD), Some(b"two\n")), &mut |at| {
                        tx.send(at).unwrap();
                        Flow::Go
                    })
                })
                .unwrap();
                second = Some(thread);
                // the second one waits for the lock of the path, which this one holds
                assert_eq!(saman::recv(b, &rx), Ok(At::Busy));
            }
            Flow::Go
        });
        let second = second.expect("the first write passed no compare");
        let refused = saman::join(b, second)
            .unwrap()
            .expect_err("the first text is there");
        assert!(done.is_ok(), "{done:?}");
        assert_eq!(refused.why, Why::ChangedBefore);
        assert_eq!(refused.found, Some(id(b"one\n")));
        assert_eq!(fs::read(&r.file).unwrap(), b"one\n");
    })
    .unwrap();
}

#[test]
fn a_crash_at_each_step_ends_done_or_refused_and_leaves_no_side_file() {
    saman::entry(|b| {
        for crash in [
            At::Lock,
            At::Side,
            At::Intent,
            At::Compare,
            At::Swap,
            At::Check,
            At::Clean,
        ] {
            let r = repo();
            let mut reached = false;
            write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
                if at == crash {
                    reached = true;
                    return Flow::Crash;
                }
                Flow::Go
            })
            .expect_err("a write that died is not done");
            assert!(reached, "{crash:?} is not a step of the write");
            let ended = recover(b, &r.file, None).unwrap().map(|r| r.ended);
            let text = fs::read(&r.file).unwrap();
            match crash {
                At::Lock => assert_eq!((ended, &*text), (None, OLD), "{crash:?}"),
                // the new text is in no file of the project, so it is kept
                At::Side | At::Intent | At::Compare => {
                    assert_eq!(
                        (ended, &*text),
                        (Some(Recovered::Refused), OLD),
                        "{crash:?}"
                    );
                }
                _ => assert_eq!((ended, &*text), (Some(Recovered::Done), NEW), "{crash:?}"),
            }
            // a side file of a write that died before its intent goes with the next write of the path
            let now = fs::read(&r.file).unwrap();
            let done = write(b, &request(&r.file, Some(&now), Some(b"next\n"))).unwrap();
            assert_eq!(done.into_parts().1, Vec::<PathBuf>::new(), "{crash:?}");
            assert_eq!(fs::read(&r.file).unwrap(), b"next\n", "{crash:?}");
            assert_eq!(
                side_files(r.dir.path(), &r.file),
                Vec::<PathBuf>::new(),
                "{crash:?}"
            );
        }
        // a crash that left another program's text in the side file: at the exchange, and while it was put back
        for crash in [At::Swap, At::Back] {
            let r = repo();
            let mut reached = false;
            write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
                if at == At::Compare {
                    fs::write(&r.file, "theirs\n").unwrap();
                }
                if at == crash {
                    reached = true;
                    return Flow::Crash;
                }
                Flow::Go
            })
            .expect_err("a write that died is not done");
            assert!(reached, "{crash:?} is not a step of the write");
            assert_eq!(
                recover(b, &r.file, None).unwrap().map(|r| r.ended),
                Some(Recovered::Refused)
            );
            assert_eq!(fs::read(&r.file).unwrap(), b"theirs\n", "{crash:?}");
            assert_eq!(side_files(r.dir.path(), &r.file), Vec::<PathBuf>::new());
        }
    })
    .unwrap();
}

/// What `git clean -fdx` does in a checkout: every untracked file beside the tracked one goes.
fn clean(dir: &Path, tracked: &Path) {
    for p in files_below(dir) {
        if p != tracked && !p.components().any(|c| c.as_os_str() == ".git") {
            fs::remove_file(p).unwrap();
        }
    }
}

#[test]
fn git_clean_during_a_write_loses_nothing() {
    saman::entry(|b| {
        for step in [At::Side, At::Intent, At::Compare, At::Swap] {
            let r = repo();
            let mut cleaned = false;
            let done = write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
                if at == step {
                    cleaned = true;
                    clean(r.dir.path(), &r.file);
                }
                Flow::Go
            });
            assert!(cleaned, "{step:?} is not a step of the write");
            assert!(done.is_ok(), "{step:?}: {done:?}");
            assert_eq!(fs::read(&r.file).unwrap(), NEW, "{step:?}");
        }
        // with no git folder the side file is beside the file: the write is refused and the file is as it was
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        fs::write(&file, OLD).unwrap();
        let mut cleaned = false;
        let refused = write_at(b, &request(&file, Some(OLD), Some(NEW)), &mut |at| {
            if at == At::Compare {
                cleaned = true;
                clean(dir.path(), &file);
            }
            Flow::Go
        })
        .expect_err("the new text is gone");
        assert!(cleaned);
        assert!(matches!(refused.why, Why::Io(_)), "{refused}");
        assert_eq!(fs::read(&file).unwrap(), OLD);
    })
    .unwrap();
}

/// The inode of `a.txt`.
fn inode_of(path: &Path) -> u64 {
    inode(path).expect("a file")
}

fn appending(path: &Path) -> fs::File {
    OpenOptions::new().append(true).open(path).unwrap()
}

/// The texts of every file below DIR.
fn all_texts(dir: &Path) -> Vec<Vec<u8>> {
    files_below(dir)
        .into_iter()
        .map(|p| fs::read(p).unwrap())
        .collect()
}

#[test]
fn a_file_that_a_program_has_open_for_writing_is_refused_and_not_changed() {
    saman::entry(|b| {
        for new in [Some(NEW), None] {
            let r = repo();
            // it never closes while the write runs
            let mut held = appending(&r.file);
            let before = inode_of(&r.file);
            let refused = write(b, &request(&r.file, Some(OLD), new))
                .expect_err("a program has the file open");
            assert_eq!(refused.why, Why::OpenForWriting, "{refused}");
            assert_eq!(inode_of(&r.file), before);
            assert_eq!(fs::read(&r.file).unwrap(), OLD);
            assert_eq!(side_files(r.dir.path(), &r.file), Vec::<PathBuf>::new());
            assert_eq!(kept_texts(r.dir.path()), Vec::<Vec<u8>>::new());
            held.write_all(b"late\n").unwrap();
            assert_eq!(fs::read(&r.file).unwrap(), b"old\nlate\n");
        }
    })
    .unwrap();
}

#[test]
fn a_writer_that_came_after_the_compare_gets_the_same_file_back() {
    saman::entry(|b| {
        for new in [Some(NEW), None] {
            let r = repo();
            let before = inode_of(&r.file);
            let mut held = None;
            let refused = write_at(b, &request(&r.file, Some(OLD), new), &mut |at| {
                if at == At::Compare {
                    held = Some(appending(&r.file));
                }
                Flow::Go
            })
            .expect_err("a program has the file open");
            assert_eq!(refused.why, Why::OpenForWriting, "{refused}");
            assert_eq!(inode_of(&r.file), before, "not a copy: {new:?}");
            held.unwrap().write_all(b"late\n").unwrap();
            assert_eq!(fs::read(&r.file).unwrap(), b"old\nlate\n");
            assert_eq!(side_files(r.dir.path(), &r.file), Vec::<PathBuf>::new());
            assert_eq!(kept_texts(r.dir.path()), Vec::<Vec<u8>>::new());
        }
    })
    .unwrap();
}

#[test]
fn a_text_that_a_program_writes_over_the_file_as_it_is_written_stays() {
    saman::entry(|b| {
        let r = repo();
        let refused = write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
            if at == At::Compare {
                // open for reading and writing, emptied, written, closed
                let mut f = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&r.file)
                    .unwrap();
                f.set_len(0).unwrap();
                f.write_all(b"theirs\n").unwrap();
            }
            Flow::Go
        })
        .expect_err("another text came");
        assert_eq!(refused.why, Why::ChangedAtTheWrite, "{refused}");
        assert_eq!(fs::read(&r.file).unwrap(), b"theirs\n");
        assert_eq!(side_files(r.dir.path(), &r.file), Vec::<PathBuf>::new());
    })
    .unwrap();
}

#[test]
fn a_writer_open_over_a_crash_loses_nothing() {
    saman::entry(|b| {
        for moved_on in [false, true] {
            let r = repo();
            let mut held = None;
            write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
                match at {
                    At::Compare => held = Some(appending(&r.file)),
                    At::Swap => return Flow::Crash,
                    _ => {}
                }
                Flow::Go
            })
            .expect_err("a write that died is not done");
            if moved_on {
                let tmp = r.dir.path().join("a.swp");
                fs::write(&tmp, "third\n").unwrap();
                fs::rename(&tmp, &r.file).unwrap();
            }
            let ended = recover(b, &r.file, None)
                .unwrap()
                .expect("a write to recover");
            assert_eq!(ended.ended, Recovered::Refused);
            held.unwrap().write_all(b"late\n").unwrap();
            if moved_on {
                assert_eq!(fs::read(&r.file).unwrap(), b"third\n");
                assert_eq!(ended.kept.len(), 1, "{ended:?}");
                assert_eq!(fs::read(&ended.kept[0]).unwrap(), b"old\nlate\n");
            } else {
                assert_eq!(fs::read(&r.file).unwrap(), b"old\nlate\n");
            }
            assert_eq!(side_files(r.dir.path(), &r.file), Vec::<PathBuf>::new());
        }
    })
    .unwrap();
}

#[test]
fn an_error_after_the_exchange_loses_no_text_and_says_what_is_at_the_path() {
    saman::entry(|b| {
        for (fail, theirs) in [
            (At::Swap, true),
            (At::Swap, false),
            (At::Sync, true),
            (At::Sync, false),
            (At::Check, false),
            (At::Back, true),
            (At::Clean, true),
            (At::Clean, false),
        ] {
            let case = (fail, theirs);
            let r = repo();
            let mut reached = false;
            let refused = write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
                if theirs && at == At::Compare {
                    fs::write(&r.file, "theirs\n").unwrap();
                }
                if at == fail {
                    reached = true;
                    return Flow::Fail;
                }
                Flow::Go
            })
            .expect_err("the step failed");
            assert!(reached, "{case:?}");
            let now = fs::read(&r.file).unwrap();
            assert_eq!(refused.written, now == NEW, "{case:?}: {refused}");
            assert_eq!(
                refused.to_string().contains("the new text is in the file"),
                now == NEW,
                "{case:?}: {refused}"
            );
            if theirs {
                assert!(
                    all_texts(r.dir.path()).contains(&b"theirs\n".to_vec()),
                    "{case:?}"
                );
            }
            recover(b, &r.file, None).unwrap();
            if theirs {
                assert!(
                    all_texts(r.dir.path()).contains(&b"theirs\n".to_vec()),
                    "{case:?}"
                );
            }
            let now = fs::read(&r.file).unwrap();
            write(b, &request(&r.file, Some(&now), Some(b"next\n")))
                .unwrap()
                .into_parts();
            assert_eq!(
                side_files(r.dir.path(), &r.file),
                Vec::<PathBuf>::new(),
                "{case:?}"
            );
        }
    })
    .unwrap();
}

#[test]
fn a_folder_that_cannot_be_synced_after_the_exchange_is_told_truly() {
    saman::entry(|b| {
        for theirs in [false, true] {
            let r = repo();
            let sub = r.dir.path().join("sub");
            fs::create_dir(&sub).unwrap();
            let file = sub.join("a.txt");
            fs::write(&file, OLD).unwrap();
            // entries are reached and renamed, and the folder cannot be opened to sync it
            fs::set_permissions(&sub, fs::Permissions::from_mode(0o300)).unwrap();
            let refused = write_at(b, &request(&file, Some(OLD), Some(NEW)), &mut |at| {
                if theirs && at == At::Compare {
                    fs::write(&file, "theirs\n").unwrap();
                }
                Flow::Go
            });
            fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();
            let refused = refused.expect_err("the sync failed");
            if theirs {
                assert!(!refused.written, "{refused}");
                assert!(
                    all_texts(r.dir.path()).contains(&b"theirs\n".to_vec()),
                    "{refused}"
                );
            } else {
                assert!(refused.written, "{refused}");
                assert_eq!(fs::read(&file).unwrap(), NEW);
            }
        }
    })
    .unwrap();
}

#[test]
fn the_unfinished_writes_of_a_checkout_are_ended_together() {
    saman::entry(|b| {
        let r = repo();
        write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
            if at == At::Swap {
                Flow::Crash
            } else {
                Flow::Go
            }
        })
        .expect_err("a write that died is not done");
        let ended = recover_checkout(b, r.dir.path());
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert_eq!(ended[0].1.ended, Recovered::Done);
        assert_eq!(side_files(r.dir.path(), &r.file), Vec::<PathBuf>::new());
    })
    .unwrap();
}

#[test]
fn only_a_file_that_had_the_text_before_the_write_counts_as_saved() {
    saman::entry(|b| {
        let r = repo();
        fs::write(&r.file, NEW).unwrap();
        let before = write(b, &request(&r.file, Some(OLD), Some(NEW))).expect_err("another text");
        assert!(before.is_saved_already(id(NEW)), "{before}");
        fs::write(&r.file, OLD).unwrap();
        let at_the_write = write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
            if at == At::Compare {
                fs::write(&r.file, NEW).unwrap();
            }
            Flow::Go
        })
        .expect_err("another text came");
        assert!(!at_the_write.is_saved_already(id(NEW)), "{at_the_write}");
    })
    .unwrap();
}

#[test]
fn mode_and_link_are_the_same_after_a_write() {
    saman::entry(|b| {
        let r = repo();
        fs::set_permissions(&r.file, fs::Permissions::from_mode(0o750)).unwrap();
        let link = r.dir.path().join("link");
        symlink("a.txt", &link).unwrap();
        write(b, &request(&link, Some(OLD), Some(NEW)))
            .unwrap()
            .into_parts();
        assert_eq!(fs::read(&r.file).unwrap(), NEW);
        assert_eq!(fs::read_link(&link).unwrap(), Path::new("a.txt"));
        assert_eq!(
            fs::metadata(&r.file).unwrap().permissions().mode() & 0o7777,
            0o750
        );
        // a link that leaves the folder is not followed
        let outside = tempfile::tempdir().unwrap();
        let other = outside.path().join("other");
        fs::write(&other, OLD).unwrap();
        let out = r.dir.path().join("out");
        symlink(&other, &out).unwrap();
        write(b, &request(&out, Some(OLD), Some(NEW))).expect_err("outside the folder");
        assert_eq!(fs::read(&other).unwrap(), OLD);
        assert_eq!(fs::read_link(&out).unwrap(), other);
    })
    .unwrap();
}

#[test]
fn a_link_that_points_to_nothing_is_refused_and_stays() {
    saman::entry(|b| {
        let r = repo();
        let link = r.dir.path().join("dangling");
        symlink("nothing.txt", &link).unwrap();
        for expected in [Some(OLD), None] {
            let refused = write(b, &request(&link, expected, Some(NEW))).expect_err("no target");
            assert!(
                refused.to_string().contains("the link points to nothing"),
                "{refused}"
            );
            assert_eq!(fs::read_link(&link).unwrap(), Path::new("nothing.txt"));
            assert!(!r.dir.path().join("nothing.txt").exists());
        }
    })
    .unwrap();
}

#[test]
fn a_folder_link_is_followed_inside_the_project_only() {
    saman::entry(|b| {
        let r = repo();
        let sub = r.dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("a.txt"), OLD).unwrap();
        let inner = r.dir.path().join("inner");
        symlink("sub", &inner).unwrap();
        write(b, &request(&inner.join("a.txt"), Some(OLD), Some(NEW)))
            .unwrap()
            .into_parts();
        assert_eq!(fs::read(sub.join("a.txt")).unwrap(), NEW);
        assert_eq!(fs::read_link(&inner).unwrap(), Path::new("sub"));
        // a folder link that leaves the project is not followed
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("a.txt"), OLD).unwrap();
        let out = r.dir.path().join("away");
        symlink(outside.path(), &out).unwrap();
        write(b, &request(&out.join("a.txt"), Some(OLD), Some(NEW))).expect_err("outside");
        assert_eq!(fs::read(outside.path().join("a.txt")).unwrap(), OLD);
    })
    .unwrap();
}

#[test]
fn a_new_file_is_made_only_where_none_is() {
    saman::entry(|b| {
        let r = repo();
        let refused = write(b, &request(&r.file, None, Some(NEW))).expect_err("a file is there");
        assert_eq!(refused.found, Some(id(OLD)));
        assert_eq!(fs::read(&r.file).unwrap(), OLD);
        let fresh = r.dir.path().join("b.txt");
        write(b, &request(&fresh, None, Some(NEW)))
            .unwrap()
            .into_parts();
        assert_eq!(fs::read(&fresh).unwrap(), NEW);
        fs::remove_file(&fresh).unwrap();
        let gone = write(b, &request(&fresh, Some(NEW), Some(OLD))).expect_err("it is gone");
        assert_eq!((gone.why, gone.found), (Why::Gone, None));
        assert!(!fresh.exists());
        write(b, &request(&r.file, Some(OLD), None))
            .unwrap()
            .into_parts();
        assert!(!r.file.exists());
    })
    .unwrap();
}

// ---- random writers and crashes

/// Numbers from a seed (xorshift).
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// An in-place writer between its open and its close.
struct Held {
    file: fs::File,
    text: Vec<u8>,
}

/// The other programs on one file, and every text that must still be somewhere.
struct World {
    rng: Rng,
    file: PathBuf,
    texts: u64,
    /// Every complete text a program wrote.
    wrote: Vec<(Vec<u8>, u64)>,
    /// Texts that a program itself wrote over or removed: lost without drgnx too.
    excused: Vec<Vec<u8>>,
    /// The inodes that a program removed or replaced by name.
    unlinked: Vec<u64>,
    held: Option<Held>,
    /// The write under way passed its check.
    landed: bool,
}

fn inode(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).ok().map(|m| m.ino())
}

impl World {
    fn text(&mut self) -> Vec<u8> {
        self.texts += 1;
        format!("program {}\n", self.texts).into_bytes()
    }

    /// The text at the path is written over by a program.
    fn excuse_present(&mut self) {
        if let Ok(now) = fs::read(&self.file) {
            self.excused.push(now);
        }
    }

    fn act(&mut self) {
        if self.held.is_some() {
            if self.rng.below(2) == 0 {
                self.finish();
            }
            return;
        }
        match self.rng.below(4) {
            // a new file renamed over the path
            0 => {
                let text = self.text();
                self.excuse_present();
                self.unlinked.extend(inode(&self.file));
                let tmp = self.file.with_extension("swp");
                fs::write(&tmp, &text).unwrap();
                fs::rename(&tmp, &self.file).unwrap();
                let at = inode(&self.file).unwrap();
                self.wrote.push((text, at));
            }
            // written in place, closed later
            1 => {
                let text = self.text();
                self.excuse_present();
                let mut file = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&self.file)
                    .unwrap();
                file.write_all(&text[..4]).unwrap();
                self.held = Some(Held { file, text });
            }
            // removed and made again
            2 => {
                let text = self.text();
                self.excuse_present();
                self.unlinked.extend(inode(&self.file));
                if self.file.exists() {
                    fs::remove_file(&self.file).unwrap();
                }
                fs::write(&self.file, &text).unwrap();
                let at = inode(&self.file).unwrap();
                self.wrote.push((text, at));
            }
            _ => clean(self.file.parent().unwrap(), &self.file),
        }
    }

    /// The in-place writer writes its second half and closes.
    fn finish(&mut self) {
        use std::os::unix::fs::MetadataExt;
        if let Some(mut held) = self.held.take() {
            held.file.seek(SeekFrom::Start(4)).unwrap();
            held.file.write_all(&held.text[4..]).unwrap();
            let at = held.file.metadata().unwrap().ino();
            self.wrote.push((held.text, at));
        }
    }

    fn lost(&self, dir: &Path, drgnx_saw: &[Vec<u8>]) -> Vec<String> {
        let present: Vec<Vec<u8>> = files_below(dir)
            .into_iter()
            .map(|p| {
                let mut out = Vec::new();
                fs::File::open(p).unwrap().read_to_end(&mut out).unwrap();
                out
            })
            .collect();
        self.wrote
            .iter()
            .filter(|(text, at)| {
                !present.contains(text)
                    && !self.excused.contains(text)
                    && !self.unlinked.contains(at)
                    && !drgnx_saw.contains(text)
            })
            .map(|(text, _)| String::from_utf8_lossy(text).into_owned())
            .collect()
    }
}

/// A form of the write: the safe one, or one of the two old ones that a test must show to lose a text.
#[derive(Clone, Copy, Debug)]
enum Form {
    Safe,
    /// Writes over what is there.
    Blind,
    /// Compares, then writes.
    CompareFirst,
}

/// One order: two writes of drgnx with other programs and crashes at their steps; what was lost.
fn order(b: &Blocking, form: Form, seed: u64) -> Vec<String> {
    let r = repo();
    let mut w = World {
        rng: Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
        file: r.file.clone(),
        texts: 0,
        wrote: Vec::new(),
        excused: Vec::new(),
        unlinked: Vec::new(),
        held: None,
        landed: false,
    };
    let mut saw = vec![OLD.to_vec()];
    for turn in 0..2 {
        let seen = fs::read(&r.file).ok();
        let new = format!("drgnx {turn}\n").into_bytes();
        if w.rng.below(3) == 0 {
            w.act();
        }
        let step = |at: At, w: &mut World, faults: bool| {
            // the write found the expected text in the displaced file: it is done, whatever comes after
            if at == At::Check {
                w.landed = true;
            }
            if w.rng.below(3) == 0 {
                w.act();
            }
            if faults && w.rng.below(40) == 0 {
                return Flow::Crash;
            }
            if faults && w.rng.below(25) == 0 {
                return Flow::Fail;
            }
            Flow::Go
        };
        let done = match form {
            Form::Safe => {
                let request = request(&r.file, seen.as_deref(), Some(&new));
                match write_at(b, &request, &mut |at| step(at, &mut w, true)) {
                    Ok(_) => true,
                    // a write that died answers nobody: only its recovery says how it ended
                    Err(refused) => {
                        refused.written && refused.why != Why::Io(std::io::ErrorKind::Interrupted)
                    }
                }
            }
            Form::Blind => {
                step(At::Compare, &mut w, true) == Flow::Go && fs::write(&r.file, &new).is_ok()
            }
            Form::CompareFirst => {
                fs::read(&r.file).ok() == seen
                    && step(At::Compare, &mut w, true) == Flow::Go
                    && fs::write(&r.file, &new).is_ok()
            }
        };
        // a writer may still have its file open here: it stays open over the crash and its recovery
        let recovered = match form {
            Form::Safe => recover_at(b, &r.file, None, &mut |at| step(at, &mut w, false)).unwrap(),
            _ => None,
        };
        // a done write wrote over the text that the caller saw, and no other; its own text must be at the path now, or
        // written over by a program. A write that died after its check is done, though its recovery finds another text
        // at the path and cannot tell.
        let landed = std::mem::take(&mut w.landed);
        if done || landed || recovered.is_some_and(|r| r.ended == Recovered::Done) {
            saw.extend(seen);
            w.wrote.push((new, u64::MAX));
        }
    }
    w.finish();
    w.lost(r.dir.path(), &saw)
}

#[test]
fn random_writers_and_crashes_lose_no_text() {
    saman::entry(|b| {
        const ORDERS: u64 = 600;
        for old in [Form::Blind, Form::CompareFirst] {
            let losses = (1..=ORDERS)
                .filter(|seed| !order(b, old, *seed).is_empty())
                .count();
            assert!(
                losses > 0,
                "{old:?} lost no text: the test cannot find a loss"
            );
        }
        for seed in 1..=ORDERS {
            let lost = order(b, Form::Safe, seed);
            assert!(lost.is_empty(), "order {seed} lost {lost:?}");
        }
    })
    .unwrap();
}

/// The side file of the write under way below DIR.
fn side_of(dir: &Path) -> PathBuf {
    files_below(dir)
        .into_iter()
        .find(|p| p.extension().is_some_and(|x| x == "side"))
        .expect("a side file")
}

#[test]
fn a_text_written_into_the_displaced_file_between_the_look_and_the_read_stays() {
    saman::entry(|b| {
        // the first look is that of the check after the exchange, the second that of the removal
        for nth in [1u32, 2] {
            let r = repo();
            let mut looks = 0;
            let done = write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
                if at == At::Look {
                    looks += 1;
                    if looks == nth {
                        let mut f = appending(&side_of(r.dir.path()));
                        f.write_all(b"more\n").unwrap();
                    }
                }
                Flow::Go
            });
            assert!(looks >= nth, "look {nth} is no step of the write");
            assert!(
                all_texts(r.dir.path()).contains(&b"old\nmore\n".to_vec()),
                "look {nth}: {done:?}"
            );
            if nth == 2 {
                let (_, kept) = done.expect("the write was done").into_parts();
                assert_eq!(kept.len(), 1, "{kept:?}");
            }
        }
    })
    .unwrap();
}

#[test]
fn a_side_file_with_no_record_that_a_program_writes_is_not_removed() {
    saman::entry(|b| {
        let r = repo();
        write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
            if at == At::Side {
                return Flow::Crash;
            }
            Flow::Go
        })
        .expect_err("a write that died is not done");
        let mut held = appending(&side_of(r.dir.path()));
        recover(b, &r.file, None).unwrap();
        held.write_all(b"more\n").unwrap();
        assert!(all_texts(r.dir.path()).contains(&b"new\nmore\n".to_vec()));
    })
    .unwrap();
}

#[test]
fn a_file_that_a_program_writes_is_moved_not_removed() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("spare");
        let to = dir.path().join("aside");
        let moved = Disposed::Moved {
            to: to.clone(),
            told: true,
        };
        fs::write(&at, "spare\n").unwrap();
        let mut held = appending(&at);
        let done = dispose(b, &at, &mut |_| true, &mut |_, _| Ok(to.clone())).unwrap();
        assert_eq!(done, moved);
        held.write_all(b"more\n").unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"spare\nmore\n");
        drop(held);
        // a text that the caller does not spare moves with no program on it
        fs::write(&at, "other\n").unwrap();
        let done = dispose(b, &at, &mut |_| false, &mut |_, _| Ok(to.clone())).unwrap();
        assert_eq!(done, moved);
        // a spared text that no program writes goes
        fs::write(&at, "spare\n").unwrap();
        let done = dispose(b, &at, &mut |_| true, &mut |_, _| Ok(to.clone())).unwrap();
        assert_eq!(done, Disposed::Removed);
        assert!(!at.exists());
    })
    .unwrap();
}

/// A write of FILE that died at STEP.
fn cut(b: &Blocking, file: &Path, step: At) {
    let mut reached = false;
    write_at(b, &request(file, Some(OLD), Some(NEW)), &mut |at| {
        if at == step {
            reached = true;
            return Flow::Crash;
        }
        Flow::Go
    })
    .expect_err("a write that died is not done");
    assert!(reached, "{step:?} is not a step of the write");
}

#[test]
fn recovery_finds_the_checkout_from_a_folder_below_it() {
    saman::entry(|b| {
        let r = repo();
        let below = r.dir.path().join("src/deep");
        fs::create_dir_all(&below).unwrap();
        cut(b, &r.file, At::Swap);
        let ended = recover_checkout(b, &below);
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert_eq!(ended[0].1.ended, Recovered::Done);
        assert_eq!(side_files(r.dir.path(), &r.file), Vec::<PathBuf>::new());
    })
    .unwrap();
}

#[test]
fn recovery_finds_the_records_beside_files_where_there_is_no_git() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let below = dir.path().join("src/deep");
        fs::create_dir_all(&below).unwrap();
        let file = below.join("a.txt");
        fs::write(&file, OLD).unwrap();
        cut(b, &file, At::Compare);
        let ended = recover_checkout(b, dir.path());
        assert_eq!(ended.len(), 1, "{ended:?}");
        // the new text of the dead write is kept
        let mut left = ended[0].1.kept.clone();
        assert_eq!(left.len(), 1, "{ended:?}");
        left.push(file.clone());
        left.sort();
        assert_eq!(files_below(dir.path()), left);
        assert_eq!(fs::read(&file).unwrap(), OLD);
    })
    .unwrap();
}

#[test]
fn a_name_with_a_line_break_or_that_is_no_text_is_recovered() {
    use std::os::unix::ffi::OsStrExt;
    saman::entry(|b| {
        for name in [&b"a\nb.txt"[..], b"a\xffb.txt"] {
            let r = repo();
            let file = r.dir.path().join(std::ffi::OsStr::from_bytes(name));
            fs::write(&file, OLD).unwrap();
            cut(b, &file, At::Swap);
            let ended = recover_checkout(b, r.dir.path());
            assert_eq!(ended.len(), 1, "{name:?}: {ended:?}");
            assert_eq!(ended[0].0, file, "{name:?}");
        }
    })
    .unwrap();
}

#[test]
fn a_git_folder_that_takes_no_record_does_not_stop_the_write() {
    saman::entry(|b| {
        let r = repo();
        // drgnx's folder in it cannot be made
        fs::write(r.dir.path().join(".git/drgnx"), "").unwrap();
        write(b, &request(&r.file, Some(OLD), Some(NEW)))
            .unwrap()
            .into_parts();
        assert_eq!(fs::read(&r.file).unwrap(), NEW);
    })
    .unwrap();
}

#[test]
fn a_text_that_cannot_go_back_leaves_the_answer_saying_what_is_at_the_path() {
    saman::entry(|b| {
        let r = repo();
        let refused = write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
            match at {
                At::Compare => fs::write(&r.file, "theirs\n").unwrap(),
                // the exchange back then fails
                At::Back => fs::remove_file(side_of(r.dir.path())).unwrap(),
                _ => {}
            }
            Flow::Go
        })
        .expect_err("another text came");
        assert_eq!(fs::read(&r.file).unwrap(), NEW);
        assert!(refused.written, "{refused}");
        assert!(
            refused.to_string().contains("the new text is in the file"),
            "{refused}"
        );
    })
    .unwrap();
}

#[test]
fn the_record_stays_when_a_folder_cannot_be_synced() {
    saman::entry(|b| {
        let r = repo();
        write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
            if at == At::Sync {
                return Flow::Fail;
            }
            Flow::Go
        })
        .expect_err("the sync failed");
        let ended = recover(b, &r.file, None).unwrap().map(|r| r.ended);
        assert_eq!(ended, Some(Recovered::Done));
        assert_eq!(side_files(r.dir.path(), &r.file), Vec::<PathBuf>::new());
    })
    .unwrap();
}

#[test]
fn a_kept_file_is_told_in_words() {
    assert_eq!(kept_note(&[]), None);
    let note = kept_note(&[PathBuf::from("/p/kept/x")]).unwrap_or_default();
    assert!(note.contains("/p/kept/x"), "{note}");
}
