//! What the `extensions` scenes show: a made list of languages and made questions, set by hand. No hub is asked.

use crate::frame::App;

use super::Language;
use super::rows::{Stands, Tab};
use super::sheet::{Offer, Offered};

/// Where drgnx's languages come from: each has a repository of its own.
const HOME: &str = "github.com/black-dragon-foundation/drgnx-ext-";

fn language(id: &str, name: &str, about: &str, stands: Stands, files: u32) -> Language {
    Language {
        id: id.to_owned(),
        name: name.to_owned(),
        version: "1.2".to_owned(),
        about: about.to_owned(),
        address: format!("{HOME}{id}"),
        signed: true,
        stands,
        files,
        license: "MIT".to_owned(),
        commit: "4f1c2ab".to_owned(),
        ..Language::default()
    }
}

fn pairs(of: &[(&str, &str)]) -> Vec<(String, String)> {
    of.iter()
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect()
}

fn languages() -> Vec<Language> {
    let mut rust = language(
        "rust",
        "Rust",
        "Colours, folding, definitions and rust-analyzer.",
        Stands::Installed,
        214,
    );
    rust.parts = [
        (
            "Grammar",
            "Colours, folding and the search for definitions.",
        ),
        ("Language server", "rust-analyzer, on this machine."),
        ("Formatter", "rustfmt."),
    ]
    .iter()
    .map(|(a, b)| ((*a).to_owned(), (*b).to_owned(), true))
    .collect();
    rust.reach = pairs(&[
        ("Files", "Reads this project."),
        ("Internet", "Nothing."),
        ("Programs", "rust-analyzer, cargo, rustfmt."),
    ]);
    rust.versions = pairs(&[("1.2", "Runs now."), ("1.1", "Kept on this machine.")]);
    let mut typescript = language(
        "typescript",
        "TypeScript",
        "Colours, folding and vtsls.",
        Stands::AsksMore,
        96,
    );
    typescript.next = "1.3".to_owned();
    typescript.reach = pairs(&[("Internet", "New in 1.3: downloads type packages.")]);
    let mut python = language(
        "python",
        "Python",
        "Colours, folding and pyright.",
        Stands::Update,
        41,
    );
    python.next = "1.3".to_owned();
    let mut zig = language("zig", "Zig", "Colours and folding.", Stands::Installed, 0);
    zig.signed = false;
    zig.address = "example.org/someone/zig-colours".to_owned();
    vec![
        rust,
        typescript,
        python,
        zig,
        language(
            "c",
            "C",
            "Colours, folding and clangd.",
            Stands::Available,
            6,
        ),
        language(
            "go",
            "Go",
            "Colours, folding and gopls.",
            Stands::Available,
            17,
        ),
        language(
            "kotlin",
            "Kotlin",
            "Colours and folding.",
            Stands::Available,
            0,
        ),
    ]
}

fn line(name: &str, state: &str, size: &str) -> Offered {
    Offered {
        name: name.to_owned(),
        state: state.to_owned(),
        size: size.to_owned(),
        ..Offered::default()
    }
}

fn chosen(name: &str, files: &str, size: &str, server: &str, server_size: &str) -> Offered {
    Offered {
        on: Some(true),
        server: server.to_owned(),
        server_size: server_size.to_owned(),
        server_on: (!server_size.is_empty()).then_some(true),
        ..line(name, files, size)
    }
}

fn coming(name: &str, state: &str, size: &str, done: u32, of: u32) -> Offered {
    Offered {
        done,
        of,
        ..line(name, state, size)
    }
}

fn late(name: &str, state: &str, size: &str) -> Offered {
    Offered {
        warn: true,
        ..line(name, state, size)
    }
}

fn offer(state: &str) -> Option<Offer> {
    let offer = match state {
        "first" => Offer {
            kind: "first",
            title: "Install the languages of this project?".to_owned(),
            lead: "One answer for all 4. A language gives colours, folding and the search for definitions. A language server adds errors and completion.".to_owned(),
            lines: vec![
                chosen("Rust", "214 files", "1.1 MB", "rust-analyzer", "on this machine"),
                chosen("TypeScript", "96 files", "2.9 MB", "vtsls", "24 MB"),
                chosen("Python", "41 files", "0.5 MB", "pyright", "19 MB"),
                chosen("Java", "28 files", "0.4 MB", "none", ""),
            ],
            note: "From github.com, checked with the signature of drgnx. Nothing is downloaded before you press Install.".to_owned(),
            primary: "Install all \u{b7} 48 MB".to_owned(),
            close: "Not now".to_owned(),
        },
        "progress" => Offer {
            kind: "progress",
            title: "Languages for relay".to_owned(),
            lead: "2 of 5 are ready.".to_owned(),
            lines: vec![
                line("Rust", "ready", "1.1 MB"),
                line("Python", "ready", "0.5 MB"),
                coming("TypeScript", "1.8 of 2.9 MB", "", 18, 29),
                coming("C++", "0.7 of 3.5 MB", "", 7, 35),
                line("Java", "waits for its turn", ""),
            ],
            note: "Each file gets its colours when its language is ready.".to_owned(),
            primary: String::new(),
            close: "Stop".to_owned(),
        },
        "offline" => Offer {
            kind: "offline",
            title: "3 languages are not installed".to_owned(),
            lead: "drgnx got no answer from github.com. It does not try again by itself. Python and Go are ready. Nothing is half installed.".to_owned(),
            lines: vec![
                late("Rust", "not downloaded", "1.1 MB"),
                late("TypeScript", "stopped, starts again from zero", "2.9 MB"),
                late("C++, C, Java", "not downloaded", "4.5 MB"),
            ],
            note: "You can edit, save and search text. The search for definitions tells you, and tells each agent, that it does not know these languages.".to_owned(),
            primary: "Try again".to_owned(),
            close: "Close".to_owned(),
        },
        _ => return None,
    };
    Some(offer)
}

impl App {
    /// The state of the scene `extensions-STATE`: the page in window OS, with a made list.
    pub(crate) fn hold_extensions(&mut self, os: u64, state: &str) -> villa::Result<()> {
        self.open_extensions(os)?;
        let x = &mut self.extensions;
        x.all = languages();
        x.source = "List of 28 December, signed by drgnx".to_owned();
        x.tab = match state {
            "available" => Tab::Available,
            "updates" => Tab::Updates,
            _ => Tab::Installed,
        };
        x.picked = match state {
            "page" | "narrow" => "rust",
            "more" => "typescript",
            "unchecked" => "zig",
            _ => "",
        }
        .to_owned();
        x.offer = offer(state);
        // picture 6: the card of a newer version that asks for more
        x.card = (state == "more").then(|| {
            let download = super::card::Reach {
                kind: "download".to_owned(),
                name: "vtsls".to_owned(),
                value: "registry.example.org".to_owned(),
            };
            super::card::Card {
                id: "typescript".to_owned(),
                name: "TypeScript".to_owned(),
                summary: "Colours, folding, definitions and vtsls.".to_owned(),
                version: "1.3".to_owned(),
                license: "MIT".to_owned(),
                commit: "4f1c2ab".to_owned(),
                address: format!("{HOME}typescript"),
                hash: "made".to_owned(),
                ours: true,
                installed: Some("1.2".to_owned()),
                reach: vec![
                    super::card::Reach {
                        kind: "program".to_owned(),
                        name: "vtsls".to_owned(),
                        value: "vtsls --stdio".to_owned(),
                    },
                    download.clone(),
                ],
                added: vec![download],
                ..super::card::Card::default()
            }
        });
        // the opening drew the page before there was a list
        self.draw_extensions();
        Ok(())
    }
}
