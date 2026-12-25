//! The project table is in the hub's `work.db`: the runners' registry reads and names projects through it over the
//! link. A read has a bound; a write ends with the link.

use super::compose::Inner;
use hattr::host::Boxed;
use leidangr::port::{ProjectAt, ProjectForget, ProjectRegister, hub};
use leidangr::runners::projects::ProjectTable;
use norn::project::{Identity, Info, Placed};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

pub(super) struct HubProjects(pub(super) Arc<Inner>);

impl ProjectTable for HubProjects {
    fn projects(&self) -> Boxed<'_, villa::Result<Vec<Info>>> {
        Box::pin(self.0.read(hub::PROJECTS, Value::Null))
    }

    fn identify<'a>(&'a self, dir: &'a Path) -> Boxed<'a, villa::Result<Identity>> {
        let asked = json!(ProjectAt {
            dir: dir.to_path_buf()
        });
        Box::pin(self.0.ask(hub::PROJECT_IDENTIFY, asked))
    }

    fn register_name<'a>(&'a self, id: &'a str, name: &'a str) -> Boxed<'a, villa::Result<()>> {
        let asked = json!(ProjectRegister {
            id: id.to_string(),
            name: name.to_string(),
        });
        Box::pin(self.0.ask(hub::PROJECT_REGISTER, asked))
    }

    fn forget_name<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<()>> {
        let asked = json!(ProjectForget { id: id.to_string() });
        Box::pin(self.0.ask(hub::PROJECT_FORGET, asked))
    }

    fn place<'a>(&'a self, worktree: &'a Path) -> Boxed<'a, villa::Result<Placed>> {
        let asked = json!(ProjectAt {
            dir: worktree.to_path_buf()
        });
        Box::pin(self.0.ask(hub::PROJECT_PLACE, asked))
    }
}
