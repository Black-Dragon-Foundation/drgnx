//! The user's command links: each command the install ships (`ratatoskr`, `drgnx`, from the version's manifest) has a
//! link `<XDG bin folder>/NAME -> <data>/bin/NAME`, and that stable path leads through `current` ([`super::swap`]), so a
//! swap (an update, `update --back`) changes what the user's command runs and no link needs a change.
//!
//! The update is the one writer. A link that is ours stays. A file or a link that is not ours is never touched: it is
//! named, with the one command that would replace it. A folder that is not in the user's `PATH` is named with the line to
//! add; no shell profile is ever edited.

use std::path::{Path, PathBuf};

use runstav::paths::{self, Env};

use super::swap::{self, Layout};

/// What a command's place in the user's bin folder holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// Our link: it names the install's stable path.
    Ours,
    /// Nothing is there.
    Free,
    /// Not ours: what is there, in words.
    Foreign(String),
}

/// One command's link, as the check found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub name: String,
    /// The link's path in the user's bin folder.
    pub link: PathBuf,
    /// What it must name: `<data>/bin/NAME`.
    pub want: PathBuf,
    pub place: Place,
}

impl Command {
    /// The one command that makes the link ours (it replaces what is there).
    pub fn fix(&self) -> String {
        format!("ln -sfn {} {}", self.want.display(), self.link.display())
    }
}

/// The state of the user's commands.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Report {
    /// The user's bin folder; none when the environment has no home.
    pub dir: Option<PathBuf>,
    pub commands: Vec<Command>,
    /// The folder is not in `PATH`: the line that adds it.
    pub path_line: Option<String>,
    /// The links this call made.
    pub made: Vec<PathBuf>,
}

impl Report {
    /// The lines that need the user, each starting `WARNING`: a place that is not ours, a folder not in `PATH`.
    pub fn warnings(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .commands
            .iter()
            .filter_map(|c| match &c.place {
                Place::Foreign(what) => Some(format!(
                    "WARNING: {} is {what}, not drgnx's link; it is not changed. To make `{}` run drgnx's: {}",
                    c.link.display(),
                    c.name,
                    c.fix()
                )),
                Place::Free => Some(format!(
                    "WARNING: {} is missing (`ratatoskr update` makes it). To make it now: {}",
                    c.link.display(),
                    c.fix()
                )),
                Place::Ours => None,
            })
            .collect();
        if let Some(line) = &self.path_line {
            out.push(format!(
                "WARNING: {} is not in your PATH, so `ratatoskr` is not found by name. Add this line to your shell profile: {line}",
                self.dir.as_deref().map_or_else(String::new, |d| d.display().to_string())
            ));
        }
        out
    }
}

fn place_of(b: &saman::Blocking, link: &Path, want: &Path) -> Place {
    match eitri::fs::symlink_metadata(b, link) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Place::Free,
        Err(e) => Place::Foreign(format!("not readable ({e})")),
        Ok(m) if m.file_type().is_symlink() => match eitri::fs::read_link(b, link) {
            Ok(to) if to == want => Place::Ours,
            Ok(to) => Place::Foreign(format!("a link to {}", to.display())),
            Err(e) => Place::Foreign(format!("a link that is not readable ({e})")),
        },
        Ok(m) if m.is_dir() => Place::Foreign("a folder".to_string()),
        Ok(_) => Place::Foreign("a file".to_string()),
    }
}

/// The state of the user's command links for the version `current` names, read only (what `doctor` shows).
pub fn inspect(b: &saman::Blocking, env: &Env, layout: &Layout) -> Report {
    let Some(dir) = env.bin_home() else {
        return Report::default();
    };
    // an install with no `current` has no command yet; the folder's `PATH` is still said
    let names = layout
        .current_id(b)
        .map(|id| swap::commands_of(b, layout, &id))
        .unwrap_or_default();
    let commands = names
        .into_iter()
        .map(|name| {
            let (link, want) = (dir.join(&name), layout.root.join("bin").join(&name));
            let place = place_of(b, &link, &want);
            Command {
                name,
                link,
                want,
                place,
            }
        })
        .collect();
    let path_line =
        (!env.on_path(&dir)).then(|| format!("export PATH=\"{}:$PATH\"", dir.display()));
    Report {
        dir: Some(dir),
        commands,
        path_line,
        made: Vec::new(),
    }
}

/// [`inspect`], then each free place made our link. A place that is not ours stays as it is.
pub fn ensure(b: &saman::Blocking, env: &Env, layout: &Layout) -> villa::Result<Report> {
    let mut report = inspect(b, env, layout);
    let Some(dir) = report.dir.clone() else {
        return Ok(report);
    };
    for c in &mut report.commands {
        if c.place != Place::Free {
            continue;
        }
        let target = c.want.to_string_lossy().into_owned();
        swap::set_link(b, &dir, &c.name, &target)?;
        c.place = Place::Ours;
        report.made.push(c.link.clone());
    }
    Ok(report)
}

/// The install's folder for ENV, as `doctor` and the update read it.
pub fn layout_of(env: &Env) -> Layout {
    Layout::new(&paths::data_dir(env))
}
