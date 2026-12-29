//! What History says: of a change, of a time, on its buttons, and the times that the search field reads. Nothing here reads
//! a clock: the time now is given.

use skjal::history::{Did, Gap};
use skra::Made;
use skra::history::{Gone, Why};

use crate::clipboard::rows::date;
use crate::parts::{ENTER, Says, plural};

const MINUTE: u64 = 60_000;
const DAY: u64 = 1440;

/// Who made a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Who {
    You,
    /// Another program wrote the file.
    Program,
    /// An agent, with its name when the hub said it.
    Agent(Option<String>),
}

impl Who {
    /// The word at the start of a row.
    pub fn name(&self) -> &str {
        match self {
            Who::You => "you",
            Who::Program => "another program",
            Who::Agent(name) => name.as_deref().unwrap_or("an agent"),
        }
    }

    /// `your`, `Claude's`.
    fn whose(&self) -> String {
        match self {
            Who::You => "your".to_owned(),
            Who::Program => "the other program\u{2019}s".to_owned(),
            Who::Agent(Some(name)) => format!("{name}\u{2019}s"),
            Who::Agent(None) => "the agent\u{2019}s".to_owned(),
        }
    }
}

/// What the user does with the selected change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Mode {
    #[default]
    GoBack,
    TakeOut,
    Compare,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::GoBack, Mode::TakeOut, Mode::Compare];

    pub fn word(self) -> &'static str {
        match self {
            Mode::GoBack => "Go back",
            Mode::TakeOut => "Take out",
            Mode::Compare => "Compare",
        }
    }
}

/// What the selected row is, as the title and the button say it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Of {
    Change {
        who: Who,
        undone: bool,
    },
    Saved,
    Commit,
    /// Another moment between two changes.
    Moment,
}

/// The day of the time MS on the clock of this machine, and its time as `14:31`.
pub(super) fn clock(ms: u64) -> (i64, String) {
    let at = stund::local(ms / 1000);
    let time = format!("{:02}:{:02}", at.minute / 60, at.minute % 60);
    (at.day, time)
}

/// The heading over the rows of the day of MS: none over those of today.
pub(super) fn heading(ms: u64, now: u64) -> String {
    let (day, today) = (clock(ms).0, clock(now).0);
    match today - day {
        0 => String::new(),
        1 => "Yesterday".to_owned(),
        _ => date(day, today),
    }
}

/// `14:31`, and with its day when that is not today: `yesterday, 14:31`.
pub(super) fn when(ms: u64, now: u64) -> String {
    let (_, time) = clock(ms);
    match heading(ms, now).as_str() {
        "" => time,
        "Yesterday" => format!("yesterday, {time}"),
        day => format!("{day}, {time}"),
    }
}

/// What WHO did to the text: `deleted 9 lines`. A part of one line is counted in characters.
pub(super) fn did_words(who: &Who, made: &Made, did: &Did) -> String {
    match made {
        Made::GoneBack => return "went back to an older text".to_owned(),
        Made::TakenOut => return "took out an older change".to_owned(),
        _ => {}
    }
    let (put, took) = (did.put, did.took);
    let you = *who == Who::You;
    let (verb, text, of) = match (put.chars > 0, took.chars > 0) {
        (true, false) if you && *made == Made::Pasted => ("pasted", &did.came, put),
        (true, false) if you => ("typed", &did.came, put),
        (false, true) if you && *made == Made::Cut => ("cut", &did.went, took),
        (false, true) if you => ("deleted", &did.went, took),
        _ => {
            let lines = put.lines.max(took.lines).max(1);
            return format!("changed {}", plural(lines, "line"));
        }
    };
    if text.contains('\n') {
        format!("{verb} {}", plural(of.lines, "line"))
    } else {
        format!("{verb} {}", plural(of.chars, "character"))
    }
}

/// The words of a time of which nothing is known.
pub(super) fn gap_words(gap: &Gap, now: u64) -> String {
    let (from, to) = (when(gap.from_ms, now), when(gap.to_ms, now));
    match gap.why {
        Some(Why::TooLarge) => format!("A change of {to} was too large to keep."),
        _ if from == to => format!("Nothing was kept at {to}."),
        _ => format!("Nothing was kept from {from} to {to}."),
    }
}

/// The row of such a time in the list, where the time that it ends at stands before it.
pub(super) fn gap_row(gap: &Gap, now: u64) -> String {
    let from = when(gap.from_ms, now);
    match gap.why {
        Some(Why::TooLarge) => "a change was too large to keep".to_owned(),
        _ if from == when(gap.to_ms, now) => "nothing was kept".to_owned(),
        _ => format!("nothing kept since {from}"),
    }
}

/// The question before the history of NAME goes, a file or with FILES all files of a folder. ALL is how many changes it has
/// and in how many files, when that is known.
pub(super) fn forget(name: &str, files: bool, all: Option<(usize, usize)>) -> Says {
    let what = if files {
        format!("Delete the history of all files of {name}?")
    } else {
        format!("Delete the history of {name}?")
    };
    let goes = match all.filter(|(n, _)| *n > 0) {
        Some((1, _)) => "Its one change goes".to_owned(),
        Some((n, of)) if files => format!("All {n} changes in {} go", plural(of, "file")),
        Some((n, _)) => format!("All {n} changes go"),
        None => "All its changes go".to_owned(),
    };
    let stays = if files {
        "The files and their unsaved text stay."
    } else {
        "The file and its unsaved text stay."
    };
    let more = format!("{goes}, and there is no way back. {stays}");
    Says::asks(what, more)
}

pub(super) fn gone_words(gone: Gone) -> String {
    match gone {
        Gone::Days(days) => format!("Older changes are gone: {days} days."),
        Gone::Size => "Older changes are gone: the history is at its size limit.".to_owned(),
    }
}

/// The name of the branch BRANCH without the words of git before it.
pub(super) fn branch_name(branch: &str) -> &str {
    branch.strip_prefix("refs/heads/").unwrap_or(branch)
}

/// What the text in the view is: `as it was before 14:31`.
pub(super) fn title(mode: Mode, of: &Of, time: &str) -> String {
    match (mode, of) {
        (Mode::GoBack, Of::Change { undone: false, .. }) => format!("as it was before {time}"),
        (Mode::GoBack, Of::Change { undone: true, .. }) => {
            format!("as it was with the change of {time}")
        }
        (Mode::GoBack, _) => format!("as it was at {time}"),
        (Mode::TakeOut, Of::Change { who, .. }) => {
            format!("without {} change of {time}", who.whose())
        }
        (Mode::TakeOut, _) => "as it is now".to_owned(),
        (Mode::Compare, Of::Change { undone: false, .. }) => format!("from before {time} to now"),
        (Mode::Compare, _) => format!("from {time} to now"),
    }
}

/// What shows when no text of the time is known: only what the change did.
pub(super) fn title_alone(time: &str) -> String {
    format!("the change of {time}")
}

/// The words of the button that does it; empty: this mode changes nothing.
pub(super) fn button(mode: Mode, of: &Of) -> String {
    match (mode, of) {
        (Mode::Compare, _) => String::new(),
        (Mode::TakeOut, Of::Change { who, .. }) if *who != Who::You => {
            format!("Take out {} change", who.whose())
        }
        (Mode::TakeOut, _) => "Take out this change".to_owned(),
        (Mode::GoBack, Of::Change { undone: true, .. }) => "Go back to this change".to_owned(),
        (Mode::GoBack, Of::Change { who: Who::You, .. }) => {
            "Go back to before this change".to_owned()
        }
        (Mode::GoBack, Of::Change { who, .. }) => {
            format!("Go back to before {} change", who.whose())
        }
        (Mode::GoBack, Of::Saved) => "Go back to this save".to_owned(),
        (Mode::GoBack, Of::Commit) => "Go back to this commit".to_owned(),
        (Mode::GoBack, Of::Moment) => "Go back to this moment".to_owned(),
    }
}

/// What the user has to know of lines that were found by a comparison of the texts.
pub(super) fn found_words(who: &Who) -> String {
    match who {
        Who::Agent(Some(name)) => format!(
            "drgnx found {name}\u{2019}s lines by a comparison of the texts. Look at each place."
        ),
        Who::Agent(None) => {
            "An agent wrote these lines. drgnx found them by a comparison of the texts.".to_owned()
        }
        _ => "Another program wrote these lines. drgnx found them by a comparison of the texts."
            .to_owned(),
    }
}

/// The word beside the older text of a place that waits for a choice.
pub(super) fn before(who: &Who) -> String {
    match who {
        Who::You => "before the change".to_owned(),
        who => format!("before {}", who.name()),
    }
}

/// Why LINE (from 1) waits for a choice: WHO changed it again at TIME.
pub(super) fn again_words(line: usize, who: &Who, time: &str) -> String {
    format!(
        "Line {line} was changed again at {time}, by {}.",
        who.name()
    )
}

/// The time that the words of the search field name (`@10m`, `@2h`, `@14:30`, `@yesterday`), up to the end of its minute;
/// none for a text to look for, and for a time that is not all typed.
pub(super) fn time_of(words: &str, now: u64, minute: u32) -> Option<u64> {
    let time = words.trim().strip_prefix('@')?;
    let start = now - now % MINUTE;
    let back = |minutes: u64| Some(start.checked_sub(minutes * MINUTE)? + MINUTE - 1);
    let minute = u64::from(minute);
    if time == "yesterday" {
        return back(minute + 1);
    }
    if let Some((h, m)) = time.split_once(':') {
        let (h, m): (u64, u64) = (h.parse().ok()?, (m.len() == 2).then(|| m.parse().ok())??);
        let at = (h < 24 && m < 60).then_some(h * 60 + m)?;
        // a time that is still to come today was yesterday
        return back((minute + DAY - at) % DAY);
    }
    let number = |unit: char| time.strip_suffix(unit)?.parse::<u64>().ok();
    if let Some(minutes) = number('m') {
        return now.checked_sub(minutes.checked_mul(MINUTE)?);
    }
    now.checked_sub(number('h')?.checked_mul(60 * MINUTE)?)
}

/// Whether the words of the search field name a time, or start to.
pub(super) fn is_time(words: &str) -> bool {
    words.trim_start().starts_with('@')
}

/// The key KEY of the keymap as a button shows it.
pub(super) fn shown_key(key: &str) -> String {
    key.replace("Enter", ENTER).replace("Escape", "Esc")
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D).

    use skjal::history::Amount;

    use super::*;

    fn did(came: &str, went: &str) -> Did {
        let amount = |t: &str| Amount {
            chars: t.chars().count(),
            lines: t.lines().count(),
        };
        Did {
            put: amount(came),
            took: amount(went),
            came: came.to_owned(),
            went: went.to_owned(),
        }
    }

    // Proves: a row says what was done, in lines or in characters.
    #[test]
    fn a_row_says_what_was_done() {
        let you = |made, came: &str, went: &str| did_words(&Who::You, &made, &did(came, went));
        assert_eq!(you(Made::Typed, "a\nb\n", ""), "typed 2 lines");
        assert_eq!(you(Made::Typed, "x", ""), "typed 1 character");
        assert_eq!(you(Made::Killed, "", "abc"), "deleted 3 characters");
        assert_eq!(you(Made::Cut, "", "a\nb\n"), "cut 2 lines");
        assert_eq!(you(Made::Pasted, "a\n", ""), "pasted 1 line");
        assert_eq!(you(Made::Typed, "a", "b\nc\n"), "changed 2 lines");
        let agent = Who::Agent(Some("Claude".into()));
        assert_eq!(
            did_words(&agent, &Made::Other, &did("a\nb\n", "")),
            "changed 2 lines"
        );
    }

    // Proves: `the_time_after_the_at_sign`: each form of a time gives the end of its minute, and half a time gives none.
    #[test]
    fn the_time_after_the_at_sign() {
        // 15:10:30 of some day
        let now = 1_000_000 * MINUTE + 30_000;
        let of = |words: &str| time_of(words, now, 15 * 60 + 10);
        let end = |back: u64| Some((1_000_000 - back) * MINUTE + MINUTE - 1);
        assert_eq!(of("@14:30"), end(40));
        assert_eq!(of("@15:20"), end(DAY - 10), "it was yesterday");
        assert_eq!(of("@yesterday"), end(15 * 60 + 11));
        assert_eq!(of("@10m"), Some(now - 10 * MINUTE));
        assert_eq!(of(" @2h "), Some(now - 120 * MINUTE));
        for half in ["@", "@14", "@14:3", "@25:00", "@yest", "14:30", "@x"] {
            assert_eq!(of(half), None, "{half}");
        }
    }

    // Proves: the button says whose change it is, and what a mark is.
    #[test]
    fn the_button_says_where_it_goes() {
        let of = |who| Of::Change { who, undone: false };
        let claude = of(Who::Agent(Some("Claude".into())));
        assert_eq!(
            button(Mode::GoBack, &of(Who::You)),
            "Go back to before this change"
        );
        assert_eq!(
            button(Mode::GoBack, &claude),
            "Go back to before Claude\u{2019}s change"
        );
        assert_eq!(
            button(Mode::TakeOut, &claude),
            "Take out Claude\u{2019}s change"
        );
        assert_eq!(button(Mode::GoBack, &Of::Saved), "Go back to this save");
        assert_eq!(button(Mode::Compare, &claude), "");
        assert_eq!(
            title(Mode::TakeOut, &claude, "14:05"),
            "without Claude\u{2019}s change of 14:05"
        );
    }

    // Proves: the question before a delete says how much goes and that there is no way back, also when nothing was counted.
    #[test]
    fn the_question_says_how_much_goes() {
        let more = |files, all| forget("a.rs", files, all).more;
        let one = more(false, Some((8, 1)));
        assert!(one.starts_with("All 8 changes go, and there is no way back."));
        let many = more(true, Some((9, 1)));
        assert!(many.starts_with("All 9 changes in 1 file go, and there is no way back."));
        for all in [None, Some((0, 0)), Some((1, 1))] {
            assert!(more(false, all).contains("there is no way back"), "{all:?}");
        }
    }
}
