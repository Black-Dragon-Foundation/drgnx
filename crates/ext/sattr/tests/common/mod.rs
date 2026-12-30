//! The tests' setup: the real editor behind the API, on the standards' crates, shared by the hosts.

use std::path::Path;
use std::sync::{Arc, Mutex};

use bod::{ArgSpec, Command, CommandId, Exposure, Origin, SourceLoc, handler};
use sattr::editor::Editor;
use sattr::ports::{AgentAct, DocFacts, Facts};
use sattr::{Limits, Place};
use serde_json::json;

pub const LIMITS: Limits = Limits {
    steps: 1_000_000,
    memory_bytes: 8 << 20,
    ticks: 2_000,
    table_elements: 10_000,
    max_list: 256,
    handles: 4096,
    failures: 3,
};

/// No document, one window, and no right of an agent: what a test that is about something else needs.
struct Plain;

impl Facts for Plain {
    fn document(&self, _doc: u64) -> Option<DocFacts> {
        None
    }

    fn view_document(&self, _view: u64) -> Option<u64> {
        None
    }

    fn open_documents(&self, _project: &Path) -> Vec<u64> {
        Vec::new()
    }

    fn window_of(&self, _tile: u64) -> Option<u64> {
        Some(1)
    }

    fn agent_may(&self, _agent: &str, _act: AgentAct<'_>) -> bool {
        false
    }

    fn scope(&self, _place: &Place) -> skipan::Scope {
        skipan::Scope::default()
    }
}

/// An editor with a few settings and commands, behind the lock the hosts share.
pub fn editor() -> (Arc<Mutex<Editor>>, Arc<saman::Executor>) {
    let ex = Arc::new(saman::Executor::new(1).expect("a pool"));
    let mut e = Editor::new(Arc::clone(&ex), None);
    e.settings
        .define("editor.theme", skipan::Kind::Str, json!("light"))
        .expect("defines");
    for (id, exposure) in [
        ("buffer.save", Exposure::Palette),
        ("agent.echo", Exposure::Agent),
        ("ext.ping", Exposure::Extension),
    ] {
        e.change_registry(|r| {
            r.register(
                Command {
                    id: CommandId::from(id),
                    title: "A title".to_string(),
                    doc: "A doc.".to_string(),
                    args: ArgSpec::NONE,
                    source: SourceLoc {
                        file: file!().to_string(),
                        line: line!(),
                    },
                    exposure,
                    needs: Some(Vec::new()),
                    group: None,
                },
                handler(|_, _| Ok(json!("ran"))),
            )
        })
        .expect("registers");
    }
    e.set_facts(Arc::new(Plain));
    (Arc::new(Mutex::new(e)), ex)
}

pub fn user() -> Origin {
    Origin::User
}
