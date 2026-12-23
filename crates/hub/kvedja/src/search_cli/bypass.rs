//! `ratatoskr search bypass-deny [--off]`: the user lets the search go on past a problem of their deny file
//! (`search/bypass-deny`). It shows the problem and what a bypass opens, and asks at a terminal; there is no `--yes`,
//! because only a person can say it.

use runstav::methods::search as w;
use spurn::terminal::{Confirm, ask, confirm};
use std::io::{BufRead, Write};

/// What a bypass of the problem of S does, for the question.
fn terms(s: &w::DenyListStatus) -> String {
    let holds = match s.holds {
        Some(w::DenyListHolds::GoodEntries) => {
            "the built-in entries and the good entries of the file"
        }
        Some(w::DenyListHolds::LastWhole) => {
            "the built-in entries and your last list that had no problem"
        }
        Some(w::DenyListHolds::BuiltIns) | None => "only the built-in entries, none of yours",
    };
    format!(
        "The search is stopped, because your deny-list has a problem:\n  {}\n\nIf you let it go on:\n\
         - What still holds: {holds}.\n\
         - Other files that you keep out can show in answers, also to agents. What an agent reads now cannot be taken back.\n\
         - Nothing gets a new vector, and no pack is written.\n\
         - It ends when the file changes, when the hub restarts, or with `ratatoskr search bypass-deny --off`.\n",
        s.problem.as_deref().unwrap_or("?")
    )
}

/// What S says after the command did its part.
fn outcome(s: &w::DenyListStatus) -> String {
    let problem = s.problem.as_deref().unwrap_or("?");
    match s.state {
        w::DenyListState::InForce => {
            "The deny-list has no problem: the search holds to all of it.\n".into()
        }
        w::DenyListState::Stopped => format!("The search is stopped: {problem}\n"),
        w::DenyListState::Bypassed => {
            format!("The search goes on past the problem ({problem}) until the file changes.\n")
        }
    }
}

fn say(out: &mut impl Write, text: &str) {
    annall::done(out.write_all(text.as_bytes()), "search bypass-deny: write");
}

/// The command, with CALL as the hub: its exit code. A problem that came after the one that the user saw is shown, and asked
/// about, as the first one was.
pub(super) fn go(
    off: bool,
    tty: bool,
    mut call: impl FnMut(w::BypassDenyParams) -> Result<w::DenyListStatus, String>,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> i32 {
    let mut params = w::BypassDenyParams {
        accept: None,
        off: off.then_some(true),
    };
    loop {
        let now = match call(params) {
            Ok(now) => now,
            Err(e) => {
                say(out, &format!("ratatoskr search: {e}\n"));
                return 1;
            }
        };
        if off || now.state != w::DenyListState::Stopped {
            say(out, &outcome(&now));
            return 0;
        }
        say(out, &terms(&now));
        if confirm(false, tty) != Confirm::Ask {
            say(
                out,
                "This is not a terminal: only you can say yes to this.\n",
            );
            return 1;
        }
        if !ask("Let the search go on?", input, out) {
            return 1;
        }
        params = w::BypassDenyParams {
            accept: now.mark,
            off: None,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stopped(mark: &str) -> w::DenyListStatus {
        w::DenyListStatus {
            state: w::DenyListState::Stopped,
            problem: Some(format!("problem {mark}")),
            mark: Some(mark.into()),
            holds: Some(w::DenyListHolds::GoodEntries),
        }
    }

    /// Runs the command against a hub whose file has the problems of MARKS in turn, one for each question: the exit code,
    /// what it said and what the hub was asked.
    fn run(
        marks: &[&str],
        off: bool,
        tty: bool,
        typed: &str,
    ) -> (i32, String, Vec<Option<String>>) {
        let (mut asked, mut said) = (Vec::new(), Vec::new());
        let code = go(
            off,
            tty,
            |p| {
                let now = stopped(marks[asked.len().min(marks.len() - 1)]);
                let seen = p.accept.is_some() && p.accept == now.mark;
                asked.push(p.accept);
                Ok(w::DenyListStatus {
                    state: if seen {
                        w::DenyListState::Bypassed
                    } else {
                        now.state
                    },
                    ..now
                })
            },
            &mut typed.as_bytes(),
            &mut said,
        );
        (code, String::from_utf8(said).unwrap(), asked)
    }

    #[test]
    fn a_bypass_shows_the_problem_and_starts_only_at_a_yes_from_a_terminal() {
        let (code, said, asked) = run(&["a"], false, true, "y\n");
        assert_eq!((code, asked), (0, vec![None, Some("a".into())]));
        assert!(said.contains("problem a") && said.contains("cannot be taken back"));
        for (tty, typed) in [(true, "n\n"), (true, ""), (false, "y\n")] {
            let (code, _, asked) = run(&["a"], false, tty, typed);
            assert_eq!((code, asked), (1, vec![None]), "{tty} {typed:?}");
        }
    }

    /// The file changed between the question and the yes: the new problem is shown, and the yes was not for it.
    #[test]
    fn a_problem_that_the_user_has_not_seen_is_shown_and_asked_about() {
        let (code, said, asked) = run(&["a", "b"], false, true, "y\nn\n");
        assert_eq!((code, asked), (1, vec![None, Some("a".into())]));
        assert!(said.contains("problem a") && said.contains("problem b"));
        let (code, _, asked) = run(&["a", "b", "b"], false, true, "y\ny\n");
        assert_eq!(code, 0);
        assert_eq!(asked, vec![None, Some("a".into()), Some("b".into())]);
    }

    #[test]
    fn off_asks_nothing() {
        let (code, said, asked) = run(&["a"], true, false, "");
        assert_eq!((code, asked), (0, vec![None]));
        assert!(said.contains("stopped"), "{said}");
    }
}
