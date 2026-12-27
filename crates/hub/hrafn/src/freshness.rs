//! What an answer says about itself: exact, or where it lags (the cache rule, `AGENTS.md` "State: one owner, one
//! writer": a derived index that can lag must close the gap at read time or say that it lags).
//!
//! The project's gate (`muninn`'s `Project::view_for` and `fresh_for_query`) reads the stamp of the view at query time and
//! brings the rows up to it. What it could not bring up is a [`Lagging`], with the paths when it knows them. The hub puts
//! the same [`Freshness`] on the wire, and every tool prints it from there: no text says "current" without having looked.

/// Why an answer lags: a typed reason, never free text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LagWhy {
    /// The worktree's first rows are being made: the base answers.
    Seeding,
    /// The worktree's seed gave up after the overlay's `BASE_ROUNDS` rounds because the base kept moving paths it had
    /// found equal: the base answers, and the seed starts over at the next question.
    SeedBaseMoved,
    /// The worktree's check did not end within the gate's wait: its stored rows answer.
    Checking,
    /// Git holds `index.lock`: the base's pass for a git change waits until git lets go.
    GitLocked,
    /// The base's pass did not end, or failed: the rows are the last pass's.
    BasePass,
    /// Saved files whose symbols and chunks come with the next pass (their text is searched at once).
    Owed,
    /// Files changed since the rows were written, and not read at query time within the budget.
    Budget,
    /// Files that are there and cannot be read (their permissions, the disk): the index has the text of the last read, or
    /// nothing of a file that was never read (`unread.rs`).
    Unreadable,
    /// Tier 1 is behind (a pass is due, a save is owed) and the store thread says its disk is saturated
    /// (`urdr::pressure`): the pass goes on, and the rows come when the disk can take them.
    StoreBusy,
    /// A built-in pack's grammar is not built in this hub: the files of its language read as text, so a structural answer
    /// (symbols, outline, map, usages) has no definitions from them. The paths of the lag are the packs.
    NoGrammar,
    /// The unsaved text of the user's editor could not be read, or not in time: the saved text answers.
    EditorUnread,
    /// The hub does not know the editor's text of some files (they changed outside the editor): the saved text of those
    /// answers. The paths of the lag are those files.
    TextNotKnown,
}

impl LagWhy {
    /// The wire's name of the reason.
    pub fn as_str(self) -> &'static str {
        match self {
            LagWhy::Seeding => "seeding",
            LagWhy::SeedBaseMoved => "seed-base-moved",
            LagWhy::Checking => "checking",
            LagWhy::GitLocked => "git-locked",
            LagWhy::BasePass => "base-pass",
            LagWhy::Owed => "owed",
            LagWhy::Budget => "budget",
            LagWhy::Unreadable => "unreadable",
            LagWhy::StoreBusy => "store-busy",
            LagWhy::NoGrammar => "no-grammar",
            LagWhy::EditorUnread => "editor-unread",
            LagWhy::TextNotKnown => "text-not-known",
        }
    }
}

/// One thing that lags: why, and the paths it knows of (the first of them), with how many more.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lagging {
    pub why: LagWhy,
    pub files: Vec<String>,
    pub more: u32,
}

/// The paths a lag names at most; the rest are counted.
pub const LAG_FILES: usize = 8;

impl Lagging {
    /// A lag with no paths.
    pub fn of(why: LagWhy) -> Lagging {
        Lagging {
            why,
            files: Vec::new(),
            more: 0,
        }
    }

    /// The lag of the built-in packs of SET whose grammar is not built, named by pack; none when every grammar is built.
    pub fn no_grammar(set: &crate::chunk::ParserSet) -> Option<Lagging> {
        // every one is named (there are a dozen at most): the reader looks for the language it asks about
        let mut lag = Lagging::of(LagWhy::NoGrammar);
        lag.files = set
            .packs()
            .into_iter()
            .filter(|(_, built)| built.is_err())
            .map(|(pack, _)| pack.to_string())
            .collect();
        lag.files.sort();
        (!lag.files.is_empty()).then_some(lag)
    }

    /// [`Lagging::no_grammar`] for an answer from files of the languages LANGS: none when their grammars are built, or when
    /// they need none.
    pub fn no_grammar_for(
        set: &crate::chunk::ParserSet,
        langs: &std::collections::BTreeSet<String>,
    ) -> Option<Lagging> {
        // a pack that the hub chunks with is named as its language
        let mut lag = Lagging::no_grammar(set)?;
        lag.files.retain(|pack| langs.contains(pack));
        (!lag.files.is_empty()).then_some(lag)
    }

    /// A lag of FILES, sorted: the first [`LAG_FILES`] named, the rest counted.
    pub fn with_files(why: LagWhy, mut files: Vec<String>) -> Lagging {
        files.sort();
        files.dedup();
        let all = files.len();
        Lagging::of_first(why, files, all)
    }

    /// A lag of ALL files, of which FIRST, sorted, are the first.
    pub fn of_first(why: LagWhy, mut first: Vec<String>, all: usize) -> Lagging {
        first.truncate(LAG_FILES);
        let more = all.saturating_sub(first.len());
        Lagging {
            why,
            files: first,
            more: u32::try_from(more).unwrap_or(u32::MAX),
        }
    }
}

/// What a view says about its answer: the commits it was made at, and what lags. No lag: the answer is exact.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Freshness {
    /// The commit the worktree's HEAD was at when its rows were made (none for the base).
    pub at: Option<String>,
    /// The base's commit its rows were built from.
    pub base: Option<String>,
    pub lags: Vec<Lagging>,
    /// How many documents of the user's editor have unsaved text and no file that the hub knows: a new file, or the old
    /// journal of one that is gone. It is no lag: nobody can say that the answer misses anything.
    pub unplaced: u32,
}

impl Freshness {
    /// Whether the answer is exact.
    pub fn exact(&self) -> bool {
        self.lags.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] (the switch proof run of 2026-12-11: a symbols answer from a hub with no grammars said `exact`) a parser set
    /// whose grammars are not built is a lag that names the packs, and its wire name is `no-grammar`
    #[test]
    fn a_set_with_no_grammars_lags_by_name() {
        let lag = Lagging::no_grammar(&crate::chunk::ParserSet::text_only())
            .expect("a text-only set has no grammar");
        assert_eq!(lag.why, LagWhy::NoGrammar);
        assert_eq!(lag.why.as_str(), "no-grammar");
        // every pack is named, not the first of them: the reader looks for its own language
        let packs = crate::chunk::ParserSet::text_only().packs().len();
        assert_eq!(lag.files.len(), packs, "{lag:?}");
        assert_eq!(lag.more, 0);
        let f = Freshness {
            lags: vec![lag],
            ..Freshness::default()
        };
        assert!(!f.exact());
    }

    /// The answer from some files lags only when a grammar of their own languages is not built.
    #[test]
    fn a_files_answer_lags_for_its_own_language_alone() {
        let none = crate::chunk::ParserSet::text_only();
        let of = |lang: &str| Lagging::no_grammar_for(&none, &[lang.to_owned()].into());
        assert_eq!(of("rust").expect("no rust grammar").files, ["rust"]);
        assert_eq!(of("markdown"), None);
    }
}
