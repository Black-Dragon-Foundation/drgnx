//! The pages of the guide (docs/guide) that the editor opens itself, each in a tab that cannot be edited: a link such as
//! "How to sign in" goes to the part of a page that has the answer. The text is the page's file, which the build takes in:
//! there is no second copy of it, and nothing is read from a network.
//!
//! The tab is a buffer of the workbench with the page's id, so it comes back after a restart with the page that this
//! editor has.

use std::collections::BTreeMap;
use std::path::Path;

use skjal::{Document, LanguageId, ReadOnlyWhy};
use skra::DocId;
use smidja::{How, OpenOpts, Origin, Ref, TabFields};

use crate::frame::App;

/// What the user looks for in the page of an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Help {
    SignIn,
    Install,
}

/// A page of the guide.
pub(crate) struct Page {
    /// The id of its tab.
    id: &'static str,
    /// Its name in the tab.
    name: &'static str,
    /// Its file under `docs/guide`.
    file: &'static str,
    text: &'static str,
    /// The headings of the parts that say how to sign in, and how the program comes to the machine.
    sign_in: &'static str,
    install: &'static str,
}

impl Page {
    /// What its tab shows.
    pub(crate) fn tab(&self) -> Ref {
        Ref::Buffer {
            id: self.id.to_owned(),
            name: format!("Guide: {} (read only)", self.name),
        }
    }

    /// The line of the part HELP of it (from 0); the first one when the page has no such part.
    fn line(&self, help: Help) -> usize {
        let heading = match help {
            Help::SignIn => self.sign_in,
            Help::Install => self.install,
        };
        self.text.lines().position(|l| l == heading).unwrap_or(0)
    }
}

const CLAUDE: Page = Page {
    id: "guide:claude-code",
    name: "Claude Code",
    file: "claude-code.md",
    text: include_str!("../../docs/guide/claude-code.md"),
    sign_in: "## Sign in",
    install: "## Install",
};

const CODEX: Page = Page {
    id: "guide:codex",
    name: "Codex",
    file: "codex.md",
    text: include_str!("../../docs/guide/codex.md"),
    sign_in: "## A user-login profile",
    install: "## Where codex-acp comes from",
};

const ANTIGRAVITY: Page = Page {
    id: "guide:antigravity",
    name: "Antigravity",
    file: "antigravity.md",
    text: include_str!("../../docs/guide/antigravity.md"),
    sign_in: "## Sign in",
    install: "## Install",
};

const KIMI: Page = Page {
    id: "guide:kimi",
    name: "Kimi Code",
    file: "kimi.md",
    text: include_str!("../../docs/guide/kimi.md"),
    sign_in: "## A profile on your own sign-in",
    install: "## Install",
};

/// For an agent with no page of its own.
const PANEL: Page = Page {
    id: "guide:agents-panel",
    name: "Agents",
    file: "agents-panel.md",
    text: include_str!("../../docs/guide/agents-panel.md"),
    sign_in: "## When an agent cannot start",
    install: "## When an agent cannot start",
};

static PAGES: [Page; 5] = [CLAUDE, CODEX, ANTIGRAVITY, KIMI, PANEL];

/// The page about the agent with the sign SIGN.
pub(crate) fn page_of(sign: &str) -> &'static Page {
    let id = match sign {
        "C" => CLAUDE.id,
        "X" => CODEX.id,
        "A" => ANTIGRAVITY.id,
        "K" => KIMI.id,
        _ => PANEL.id,
    };
    page(id).unwrap_or(&PAGES[0])
}

/// The page of the tab with the id ID.
pub(crate) fn page(id: &str) -> Option<&'static Page> {
    PAGES.iter().find(|p| p.id == id)
}

/// The documents of the pages that tabs show.
#[derive(Default)]
pub(crate) struct Guides {
    docs: BTreeMap<&'static str, DocId>,
}

impl App {
    /// PAGE opens in window OS at its part HELP, with the keys.
    pub(crate) fn open_guide(
        &mut self,
        os: u64,
        page: &'static Page,
        help: Help,
    ) -> villa::Result<()> {
        let of = page.tab();
        let opened = self.intent(os, |d, w| {
            d.open(w, of, How::Pin, OpenOpts::default(), Origin::User)
        });
        opened.map_err(|r| villa::Error::refused(r.to_string()))?;
        let Some(tab) = self.current_tab(os) else {
            return Err(villa::Error::internal("The page of the guide has no tab."));
        };
        let fields = TabFields {
            icon: Some("file-text".to_owned()),
            ..TabFields::default()
        };
        let marked = self.intent(os, |d, _| d.update_tab(tab, fields).map(|_| ()));
        if let Err(why) = marked {
            tracing::debug!("the tab of the guide has no icon: {why}");
        }
        if let Some(view) = self.view_of_tab(tab) {
            let docs = self.docs.documents();
            docs.goto_line(&mut self.engine, view, page.line(help), 0);
        }
        self.keys_to(os, Some(tab));
        Ok(())
    }

    /// The document of PAGE: made when no tab shows it yet.
    pub(crate) fn guide_doc(&mut self, page: &'static Page) -> DocId {
        if let Some(doc) = self.guides.docs.get(page.id) {
            return *doc;
        }
        let path = Path::new("docs/guide").join(page.file);
        let why = Some(ReadOnlyWhy::Guide);
        let mut doc = Document::open_bytes(&path, page.text.as_bytes(), why);
        doc.language = LanguageId("markdown".to_owned());
        let doc = self.docs.documents().open_text(doc);
        self.guides.docs.insert(page.id, doc);
        doc
    }

    /// The document of PAGE, while a tab shows it.
    pub(crate) fn guide_text(&self, page: &'static Page) -> Option<DocId> {
        self.guides.docs.get(page.id).copied()
    }

    /// No tab shows PAGE any more: its text goes.
    pub(crate) fn end_guide(&mut self, page: &'static Page) {
        if let Some(doc) = self.guides.docs.remove(page.id) {
            let doc = self.docs.documents().close_text(doc);
            self.drop_later(Box::new(doc));
        }
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: every page of the table.

    use super::*;

    // Proves: each link goes to a part that its page has, so nobody lands at the top of a long page.
    #[test]
    fn each_page_has_the_parts_that_the_links_go_to() {
        for p in &PAGES {
            for help in [Help::SignIn, Help::Install] {
                assert_ne!(p.line(help), 0, "{} has no part for {help:?}", p.id);
            }
        }
    }

    // Proves: an agent with no page of its own has the general one.
    #[test]
    fn each_agent_has_a_page() {
        let id = |sign: &str| page_of(sign).id;
        assert_eq!(id("C"), "guide:claude-code");
        assert_eq!(id("X"), "guide:codex");
        assert_eq!(id("A"), "guide:antigravity");
        assert_eq!(id("K"), "guide:kimi");
        assert_eq!(id("O"), "guide:agents-panel");
        assert_eq!(id(""), "guide:agents-panel");
    }
}
