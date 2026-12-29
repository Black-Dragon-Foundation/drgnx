//! Every order of one write, another program and two recoveries of one file.
//!
//! test-pattern: each step of the write and of the recoveries is one place in an order. An order names the places where a
//! step fails, the process dies or another program acts; a run of an order finds how many places it has, so every order
//! within the budget is run.

use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom};

use super::*;

/// What happens at one place of an order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Turn {
    /// The system refuses what the step does.
    Fail,
    /// The process dies.
    Crash,
    /// Another program renames a new file over the path.
    Rename,
    /// Another program writes the file in place and closes it.
    InPlace,
    /// Another program opens the file and writes a part of its text.
    Open,
    /// That program writes the rest and closes.
    Close,
}

/// The most faults of one order.
const FAULTS: usize = 3;

type Order = Vec<(usize, Turn)>;

const THEIRS: &[u8] = b"theirs\n";

/// The other program of one order.
#[derive(Default)]
struct Program {
    held: Option<File>,
    /// Its text is in a file.
    wrote: bool,
}

/// The texts that a program wrote over.
fn take_over(file: &Path, over: &mut Vec<Vec<u8>>) {
    over.extend(fs::read(file).ok());
}

impl Program {
    fn act(&mut self, turn: Turn, file: &Path, over: &mut Vec<Vec<u8>>) {
        match turn {
            Turn::Rename => {
                take_over(file, over);
                let new = file.with_extension("swp");
                fs::write(&new, THEIRS).unwrap();
                fs::rename(&new, file).unwrap();
                self.wrote = true;
            }
            Turn::InPlace => {
                take_over(file, over);
                fs::write(file, THEIRS).unwrap();
                self.wrote = true;
            }
            Turn::Open => {
                take_over(file, over);
                let mut held = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(file)
                    .unwrap();
                held.write_all(&THEIRS[..3]).unwrap();
                self.held = Some(held);
            }
            Turn::Close => self.close(),
            Turn::Fail | Turn::Crash => {}
        }
    }

    fn close(&mut self) {
        if let Some(mut held) = self.held.take() {
            held.seek(SeekFrom::Start(3)).unwrap();
            held.write_all(&THEIRS[3..]).unwrap();
            self.wrote = true;
        }
    }
}

/// One run of ORDER with a write of NEW_TEXT over [`OLD`]: the places that it had, and what was lost.
fn run(b: &Blocking, new_text: Option<&[u8]>, order: &Order) -> (usize, Option<String>) {
    let r = repo();
    let mut program = Program::default();
    let mut over = Vec::new();
    let mut places = 0;
    let mut step = |program: &mut Program, over: &mut Vec<Vec<u8>>| {
        let place = places;
        places += 1;
        match order
            .iter()
            .find(|(i, _)| *i == place)
            .map(|(_, turn)| *turn)
        {
            Some(Turn::Fail) => Flow::Fail,
            Some(Turn::Crash) => Flow::Crash,
            Some(turn) => {
                program.act(turn, &r.file, over);
                Flow::Go
            }
            None => Flow::Go,
        }
    };
    let answer = write_at(b, &request(&r.file, Some(OLD), new_text), &mut |_| {
        step(&mut program, &mut over)
    });
    // whether a caller was told that the new text is in the file
    let mut told = match &answer {
        Ok(_) => true,
        Err(refused) => refused.written && refused.why != Why::Io(std::io::ErrorKind::Interrupted),
    };
    drop(answer);
    for _ in 0..2 {
        let recovered = recover_at(b, &r.file, None, &mut |_| step(&mut program, &mut over));
        told |= recovered.is_ok_and(|x| x.is_some_and(|x| x.ended == Recovered::Done));
    }
    // the recovery that ends it, with the other program's file still open
    recover(b, &r.file, None).unwrap();
    program.close();

    let at_path = fs::read(&r.file).ok();
    let mut present = kept_texts(r.dir.path());
    present.extend(at_path.clone());
    let lost = |text: &[u8]| !present.iter().any(|p| p == text) && !over.iter().any(|p| p == text);
    let fault = if program.wrote && lost(THEIRS) {
        Some("the other program's text is lost")
    } else if told && new_text.is_some_and(lost) {
        Some("a text that the caller was told is written is lost")
    } else if at_path.is_none() && new_text.is_some() {
        Some("the file is absent")
    } else if new_text
        .is_some_and(|new| at_path.as_deref() != Some(new) && !over.iter().any(|o| o == new))
        && lost(OLD)
    {
        // a program that wrote over the new text saw the write land, so the old text was free to go
        Some("the old text is lost and the new one is not at the path")
    } else if !side_files(r.dir.path(), &r.file).is_empty() {
        Some("a side file or a record stays")
    } else {
        None
    };
    (places, fault.map(str::to_owned))
}

/// What can happen next in an order that has ORDER so far.
fn turns(order: &Order) -> Vec<Turn> {
    let has = |turn| order.iter().any(|(_, t)| *t == turn);
    let mut out = Vec::new();
    if order
        .iter()
        .filter(|(_, t)| matches!(t, Turn::Fail | Turn::Crash))
        .count()
        < FAULTS
    {
        out.extend([Turn::Fail, Turn::Crash]);
    }
    if !(has(Turn::Rename) || has(Turn::InPlace) || has(Turn::Open)) {
        out.extend([Turn::Rename, Turn::InPlace, Turn::Open]);
    } else if has(Turn::Open) && !has(Turn::Close) {
        out.push(Turn::Close);
    }
    out
}

/// Every order within the budget: the first of each fault, with the number of orders that had one.
fn all_orders(b: &Blocking, new_text: Option<&[u8]>) -> Vec<(String, Order, usize)> {
    let mut found: Vec<(String, Order, usize)> = Vec::new();
    let mut open = vec![Order::new()];
    while let Some(order) = open.pop() {
        let (places, fault) = run(b, new_text, &order);
        if let Some(fault) = fault {
            match found.iter_mut().find(|(f, ..)| *f == fault) {
                Some((.., n)) => *n += 1,
                None => found.push((fault, order.clone(), 1)),
            }
        }
        for place in order.last().map_or(0, |(i, _)| i + 1)..places {
            for turn in turns(&order) {
                let mut next = order.clone();
                next.push((place, turn));
                open.push(next);
            }
        }
    }
    found
}

#[test]
fn no_order_of_a_write_and_two_recoveries_loses_a_text() {
    saman::entry(|b| {
        assert_eq!(all_orders(b, Some(NEW)), Vec::new());
    })
    .unwrap();
}

#[test]
fn no_order_of_a_removal_and_two_recoveries_loses_a_text() {
    saman::entry(|b| {
        assert_eq!(all_orders(b, None), Vec::new());
    })
    .unwrap();
}

/// A landed write whose cleaning failed, a recovery that dies after it put the other text back, and a second recovery:
/// the new text, which the caller was told is in the file, is kept.
#[test]
fn a_second_recovery_keeps_the_landed_text() {
    saman::entry(|b| {
        let r = repo();
        let refused = write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
            if at == At::Compare {
                fs::write(&r.file, THEIRS).unwrap();
            }
            if at == At::Swap || at == At::Look {
                return Flow::Fail;
            }
            Flow::Go
        })
        .expect_err("the steps failed");
        assert!(refused.written, "{refused}");
        recover_at(b, &r.file, None, &mut |at| {
            if at == At::Sync {
                Flow::Crash
            } else {
                Flow::Go
            }
        })
        .expect_err("the recovery dies");
        recover(b, &r.file, None).unwrap();
        assert!(
            kept_texts(r.dir.path()).contains(&NEW.to_vec()) || fs::read(&r.file).unwrap() == NEW,
            "the landed text is lost"
        );
    })
    .unwrap();
}

/// The same with a program that holds the old file open: the put-back of the recovery, then its death.
#[test]
fn a_second_recovery_keeps_the_landed_text_with_an_open_writer() {
    saman::entry(|b| {
        let r = repo();
        let mut held = None;
        let mut looks = 0;
        let refused = write_at(b, &request(&r.file, Some(OLD), Some(NEW)), &mut |at| {
            if at == At::Compare {
                held = Some(OpenOptions::new().write(true).open(&r.file).unwrap());
            }
            if at == At::Look {
                looks += 1;
            }
            if at == At::Back || (at == At::Look && looks == 2) {
                return Flow::Fail;
            }
            Flow::Go
        })
        .expect_err("the steps failed");
        assert!(refused.written, "{refused}");
        let mut looks = 0;
        recover_at(b, &r.file, None, &mut |at| {
            if at == At::Look {
                looks += 1;
                if looks == 2 {
                    return Flow::Crash;
                }
            }
            Flow::Go
        })
        .expect_err("the recovery dies");
        recover(b, &r.file, None).unwrap();
        assert!(
            kept_texts(r.dir.path()).contains(&NEW.to_vec()) || fs::read(&r.file).unwrap() == NEW,
            "the landed text is lost"
        );
        drop(held);
    })
    .unwrap();
}

/// The words for a link out of the project name the link, the file that it points to and what to do.
#[test]
fn the_refusal_of_a_link_out_of_the_project_says_what_to_do() {
    saman::entry(|b| {
        let r = repo();
        let outside = tempfile::tempdir().unwrap();
        let target = fs::canonicalize(outside.path()).unwrap().join("dotfile");
        fs::write(&target, OLD).unwrap();
        let link = r.dir.path().join("linked");
        symlink(&target, &link).unwrap();
        let said = write(b, &request(&link, Some(OLD), Some(NEW)))
            .expect_err("outside the project")
            .to_string();
        for part in [
            link.display().to_string(),
            format!("a link to {}", target.display()),
            "outside the project".to_owned(),
            "open that file".to_owned(),
        ] {
            assert!(said.contains(&part), "{said}: {part}");
        }
        assert_eq!(fs::read(&target).unwrap(), OLD);
    })
    .unwrap();
}
