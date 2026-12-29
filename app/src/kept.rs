//! Kept texts (docs/guide/typing.md): the list of the texts that the user did not save and that left their window,
//! as rows of the palette's card. The folder beside the journals is the one store (`skra::KeptText`); the list is read off
//! the UI thread each time it opens, and nothing here deletes a text.

use skra::{KeptHead, KeptId, KeptList, KeptText, WhyKept};
use smidja::How;
use stund::Local;

use crate::explorer::file_icon;
use crate::frame::{App, Changed};
use crate::palette::{Entry, Mode};

/// The names of the months, as a row says the day of an older text.
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// The texts that the open list shows.
#[derive(Default)]
pub(crate) struct Kept {
    texts: Vec<(KeptId, KeptHead)>,
}

/// When a text was kept (AT), for a list that is read NOW: `today 14:32`, `26 Dec`, `26 Dec 2025`.
fn when_words(at: Local, now: Local) -> String {
    if at.day == now.day {
        return format!("today {:02}:{:02}", at.minute / 60, at.minute % 60);
    }
    let (year, month, day) = stund::civil_from_days(at.day);
    let (this, ..) = stund::civil_from_days(now.day);
    let month = MONTHS.get(month as usize - 1).copied().unwrap_or_default();
    if year == this {
        format!("{day} {month}")
    } else {
        format!("{day} {month} {year}")
    }
}

/// How large the text of HEAD is, and why it was kept.
fn what_words(head: &KeptHead) -> String {
    let lines = match head.lines {
        1 => "1 line".to_owned(),
        n => format!("{n} lines"),
    };
    let why = match head.why {
        WhyKept::KeptFile => "you kept the file".to_owned(),
        WhyKept::Deleted => "the file was deleted".to_owned(),
        WhyKept::ShowedFile => match head.head.as_ref().and_then(crate::strip::branch_words) {
            Some(branch) => format!("from {branch}"),
            None => "the branch changed".to_owned(),
        },
    };
    format!("{lines} \u{b7} {why}")
}

/// The row of the kept text ID, which HEAD says, in a list that is read NOW; it was kept AT.
pub(crate) fn row_of(id: &str, head: &KeptHead, at: Local, now: Local) -> Entry {
    let name = crate::strip::name_of(&head.path);
    Entry {
        path: id.to_owned(),
        icon: file_icon(&name).to_owned(),
        name,
        detail: what_words(head),
        dir: when_words(at, now),
        ..Entry::default()
    }
}

/// The rows of TEXTS in a list that is read NOW.
fn rows_of(texts: &[(KeptId, KeptHead)], now: Local) -> Vec<Entry> {
    let row = |(id, head): &(KeptId, KeptHead)| {
        row_of(id.as_str(), head, stund::local(head.time_ms / 1000), now)
    };
    texts.iter().map(row).collect()
}

/// The local time now.
fn now() -> Local {
    let now = stund::wall().duration_since(std::time::UNIX_EPOCH);
    stund::local(now.map_or(0, |d| d.as_secs()))
}

/// The line under the rows of LIST: what is not in them.
fn note_of(list: &KeptList) -> String {
    match (list.texts.len(), list.unread.len()) {
        (0, 0) => "There is no kept text.".to_owned(),
        (_, 0) => String::new(),
        (_, 1) => "1 more kept text cannot be read. Its file stays.".to_owned(),
        (_, n) => format!("{n} more kept texts cannot be read. Their files stay."),
    }
}

impl App {
    /// `file.show-kept`: the list opens over window OS, and its rows come when the folder is read.
    pub(crate) fn show_kept(&mut self, os: u64) -> villa::Result<Changed> {
        let root = self.unsaved.journals.clone().ok_or_else(|| {
            villa::Error::unavailable("The editor has no folder where it keeps texts.")
        })?;
        let changed = self.palette_open(os, Mode::Kept);
        self.work_then(
            "app:kept",
            move |b| KeptText::list(b, &root),
            move |app, got| app.kept_listed(os, got),
        );
        Ok(changed)
    }

    fn kept_listed(&mut self, os: u64, got: villa::Result<KeptList>) {
        if self.palette_mode(os) != Some(Mode::Kept) {
            return;
        }
        let (rows, note) = match got {
            Ok(list) => {
                let note = note_of(&list);
                self.kept.texts = list.texts;
                (rows_of(&self.kept.texts, now()), note)
            }
            Err(e) => (
                Vec::new(),
                format!("The kept texts cannot be read: {}", e.message()),
            ),
        };
        self.palette
            .set_entries(&mut self.engine, Mode::Kept, rows, true, note);
        self.all_dirty();
    }

    /// The kept text ID is read, and THEN has it with the file that it is of.
    fn with_kept(
        &mut self,
        id: &str,
        then: impl FnOnce(&mut App, KeptText) -> villa::Result<()> + Send + 'static,
    ) {
        let texts = self.kept.texts.iter();
        let id = texts.map(|(k, _)| k).find(|k| k.as_str() == id).cloned();
        let (Some(id), Some(root)) = (id, self.unsaved.journals.clone()) else {
            return;
        };
        self.work_then(
            "app:kept-text",
            move |b| KeptText::read(b, &root, &id),
            move |app, got| {
                if let Err(e) = got.and_then(|kept| then(app, kept)) {
                    app.command_failed("file.show-kept", &e);
                }
            },
        );
    }

    /// The user chose the kept text ID in window OS: the tab of its file compares the two.
    pub(crate) fn compare_kept(&mut self, os: u64, id: &str) -> Changed {
        self.with_kept(id, move |app, kept| {
            app.open_for_user(os, &kept.what.path, How::Pin)?;
            if let Some(tab) = app.current_tab(os) {
                app.start_compare(tab, Some(kept.text));
            }
            app.all_dirty();
            Ok(())
        });
        Changed::Nothing
    }

    /// The selected text of the list over window OS goes to the clipboard, as a copy from its file does. The list stays
    /// open.
    pub(crate) fn copy_kept(&mut self, os: u64) -> Changed {
        let docs = self.docs.docs();
        let row = docs.chosen_item(&mut self.engine, os, "palette");
        let id = self.palette.entry_of(&mut self.engine, row);
        if let Some(id) = id {
            self.with_kept(&id, move |app, kept| {
                let text = String::from_utf8(kept.text)
                    .map_err(|_| villa::Error::invalid("The kept text is no text."))?;
                app.copied_text(os, &kept.what.path, text);
                Ok(())
            });
        }
        Changed::Nothing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skra::Head;

    fn at(y: i64, m: i64, d: i64, minute: u32) -> Local {
        Local {
            day: stund::days_from_civil(y, m, d),
            minute,
        }
    }

    #[test]
    fn a_row_says_the_time_of_today_and_the_day_of_an_older_text() {
        let now = at(2026, 12, 28, 15 * 60);
        assert_eq!(
            when_words(at(2026, 12, 28, 14 * 60 + 5), now),
            "today 14:05"
        );
        assert_eq!(when_words(at(2026, 12, 26, 9 * 60), now), "26 Dec");
        assert_eq!(when_words(at(2025, 1, 3, 0), now), "3 Jan 2025");
    }

    #[test]
    fn a_row_says_how_large_the_text_is_and_why_it_was_kept() {
        let head = |why, lines| KeptHead {
            path: "/p/a.rs".into(),
            head: Some(Head {
                branch: Some("refs/heads/main".to_owned()),
                commit: None,
            }),
            why,
            time_ms: 0,
            lines,
            waits: false,
        };
        let all = [
            (WhyKept::KeptFile, 2, "2 lines \u{b7} you kept the file"),
            (WhyKept::Deleted, 14, "14 lines \u{b7} the file was deleted"),
            (WhyKept::ShowedFile, 1, "1 line \u{b7} from main"),
        ];
        for (why, lines, says) in all {
            assert_eq!(what_words(&head(why, lines)), says);
        }
    }

    #[test]
    fn the_list_says_what_it_does_not_show() {
        let list = |unread: usize| KeptList {
            texts: Vec::new(),
            unread: vec!["x".into(); unread],
        };
        assert_eq!(note_of(&list(0)), "There is no kept text.");
        assert!(note_of(&list(1)).starts_with("1 more kept text cannot"));
        assert!(note_of(&list(3)).starts_with("3 more kept texts cannot"));
    }
}
