//! "New agent" (docs/guide/agents-panel.md, docs/develop/agents-panel.md): which agent, in which folder, with which first
//! message. Each window has its own form; the message is one draft for the project ([`super::drafts`]), and a start is one
//! for the project too, so two windows never start the same agent twice.
//!
//! A start has a request number that is made from what the form says. The hub makes one agent for a number, so a start of which
//! nobody knows the end is asked again with the same one. The message goes out of the form only when the agent is there.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use kvardi::Lp;
use lykill::{KeyCode, KeyEvent, Named};
use mot::Token as T;
use mynd::kit::{Tone, size};
use mynd::view::ViewModel;
use mynd::{Icon, Obj, Pad, Role, Size, Style, Ui};
use runstav::methods::agent_rows::{ProfileRow, Profiles, StartFolder};
use runstav::methods::agents::Started;
use serde_json::{Value, json};
use skra::DocId;
use tafl::Engine;

use super::list;
use super::view::{Pick, Side};
use super::{Got, Told, steps, talk};
use crate::explorer::DEADLINE;
use crate::frame::{App, Changed};
use crate::link::{Link, Msg};
use crate::models::Keep;

/// A start takes longer than a question: the program of the agent has to answer.
const START: Duration = Duration::from_secs(120);

/// The height of the field of the first message, and the lines that it shows.
const TASK_HIGH: f32 = 84.0;
const TASK_ROWS: usize = 3;

/// The drafts of the forms have this before the folder of their project.
pub(super) const NEW: &str = "new/";

/// A field of the form that has a menu of choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Chooses {
    Agent,
    Folder,
}

impl Chooses {
    /// The command of a click on it.
    pub(crate) const fn command(self) -> &'static str {
        match self {
            Chooses::Agent => "agent.pick-agent",
            Chooses::Folder => "agent.pick-folder",
        }
    }
}

/// The most of a field that what is said after the name has, when not all has room.
const MORE: f32 = 0.6;

/// What a field of the form says: the agent or the folder that is chosen.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Chosen {
    /// The letters and the colour of an agent; no letters: it is a folder.
    pub sign: String,
    pub number: u32,
    pub words: String,
    pub more: String,
}

/// Why the chosen agent does not start.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Problem {
    /// Its program is not on this machine: its name, the program, and why the hub did not read the login shell.
    NotHere(String, Option<String>, Option<String>),
    /// The agent is on this machine, and the program that drgnx talks to it with is not: its name and the program.
    NoBridge(String, String),
    /// The hub still reads the login shell, so the program can be there.
    Reading(String),
    /// drgnx holds no key for its provider: its name and the provider's.
    NoKey(String, String),
    /// It cannot sign in: its name, and the hub's sentence why.
    NoSignIn(String, String),
    /// It did not start: its name, its own words, and whether they say that nobody is signed in.
    Failed(String, String, bool),
    /// Nobody knows whether it started.
    Unsure(String),
    /// The agents were not read.
    Unread(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct StartButton {
    pub words: String,
    pub on: bool,
}

tafl::model! {
    /// The form of a window.
    pub struct StartPage {
        pub agent: Keep<Option<Chosen>>,
        pub folder: Keep<Option<Chosen>>,
        /// What the choice of the folder means.
        pub hint: String,
        pub problem: Keep<Option<Problem>>,
        /// Another number for another view in the field; 0: its text is not here yet.
        pub field: u64,
        pub start: Keep<StartButton>,
    }
}

fn blank_page() -> StartPage {
    StartPage {
        agent: Keep(None),
        folder: Keep(None),
        hint: String::new(),
        problem: Keep(None),
        field: 0,
        start: Keep(StartButton {
            words: "Start".to_owned(),
            on: false,
        }),
    }
}

/// The models of the form of one window. They stay when the window closes, for the next one.
#[derive(Clone)]
pub(super) struct Core {
    pub page: Obj<StartPage>,
    /// The view of the first message.
    pub field: Rc<Cell<Option<Obj<ViewModel>>>>,
}

/// What the user chose in the form of a window, by name; none: what the last start chose.
struct Form {
    core: Core,
    agent: Option<String>,
    folder: Option<String>,
    field_of: Option<(String, DocId)>,
    drawn: StartPage,
}

/// A start on its way.
#[derive(Clone, Debug, PartialEq)]
struct Run {
    os: u64,
    profile: String,
    folder: String,
    text: String,
    /// The draft as it was: what goes out of the field when the agent is there.
    raw: String,
    request: String,
    /// The number of the connection that it went on.
    connection: u64,
    /// The connection ended before the answer.
    unsure: bool,
}

/// The agents that can start, as the hub said it on a connection.
struct Known {
    connection: u64,
    list: Result<Profiles, String>,
}

/// The forms of all windows, and the starts of all projects by their folder.
#[derive(Default)]
pub(super) struct Starts {
    forms: BTreeMap<u64, Form>,
    cores: Vec<Core>,
    runs: BTreeMap<PathBuf, Run>,
    /// The last start that failed: the agent, and its own words.
    failed: BTreeMap<PathBuf, (String, String)>,
    /// What the hub said of each project that was asked, by its folder.
    known: BTreeMap<PathBuf, Known>,
    /// The projects whose form opened since the agents were read: they are read again.
    again: BTreeSet<PathBuf>,
    /// The question of each project that is on its way: its number and its connection.
    flight: BTreeMap<PathBuf, (u64, u64)>,
    field: u64,
}

/// What the form of one window offers: what the hub said of the window's project, and what was chosen in the form.
struct Offer<'a> {
    known: Option<&'a Known>,
    form: Option<&'a Form>,
}

impl Starts {
    /// Whether VIEW is the first message of a form.
    pub(super) fn has_field(&self, view: Obj<ViewModel>) -> bool {
        let mut all = self.forms.values();
        all.any(|f| f.core.field.get() == Some(view))
    }

    /// The window of the form whose first message is in VIEW.
    fn window_of(&self, view: &Rc<Cell<Option<Obj<ViewModel>>>>) -> Option<u64> {
        let mut all = self.forms.iter();
        all.find(|(_, f)| Rc::ptr_eq(&f.core.field, view))
            .map(|(os, _)| *os)
    }

    /// What the form of window OS offers in the project at ROOT; nothing with none.
    fn offer(&self, os: u64, root: Option<&Path>) -> Offer<'_> {
        Offer {
            known: root.and_then(|r| self.known.get(r)),
            form: self.forms.get(&os),
        }
    }
}

impl<'a> Offer<'a> {
    fn profiles(&self) -> &'a [ProfileRow] {
        let known = self.known.and_then(|k| k.list.as_ref().ok());
        known.map_or(&[], |p| &p.profiles)
    }

    /// Why the agent P cannot start, as the hub said it.
    fn lacks(&self, p: &ProfileRow) -> Option<Problem> {
        let known = self.known.and_then(|k| k.list.as_ref().ok())?;
        let name = self.name(p);
        if p.installed
            && let Some(why) = &p.no_sign_in
        {
            return Some(Problem::NoSignIn(name, why.clone()));
        }
        match (&p.no_key, p.installed) {
            (_, false) if known.reading => Some(Problem::Reading(name)),
            (_, false) if p.bridged => Some(Problem::NoBridge(
                name,
                p.program.clone().unwrap_or_default(),
            )),
            (_, false) => Some(Problem::NotHere(
                name,
                p.program.clone(),
                known.unread.clone(),
            )),
            (Some(provider), true) => Some(Problem::NoKey(name, provider.clone())),
            (None, true) => None,
        }
    }

    fn folders(&self) -> &'a [StartFolder] {
        let known = self.known.and_then(|k| k.list.as_ref().ok());
        known.map_or(&[], |p| &p.folders)
    }

    /// The agent that the form starts.
    fn agent(&self) -> Option<&'a ProfileRow> {
        let all = self.profiles();
        let chosen = self.form.and_then(|f| f.agent.as_ref());
        let chosen = chosen.and_then(|c| all.iter().find(|p| p.name == *c));
        chosen
            .or_else(|| all.iter().find(|p| p.default))
            .or_else(|| all.first())
    }

    /// The folder that the agent of the form works in.
    fn folder(&self) -> Option<&'a StartFolder> {
        let all = self.folders();
        // a folder that was chosen and is not of the project stands for no other one
        if let Some(chosen) = self.chosen_folder() {
            return all.iter().find(|f| f.path == chosen);
        }
        all.iter().find(|f| f.last).or_else(|| all.first())
    }

    fn chosen_folder(&self) -> Option<&'a str> {
        self.form.and_then(|f| f.folder.as_deref())
    }

    /// The own name of the agent P, when another one starts the same program and the name says more than the program's.
    fn own_name<'p>(&self, p: &'p ProfileRow) -> Option<&'p str> {
        let same = self.profiles().iter().filter(|o| o.word == p.word).count();
        let more = same > 1 && !p.name.eq_ignore_ascii_case(&p.word);
        more.then_some(p.name.as_str())
    }

    /// What a sentence calls the agent P.
    fn name(&self, p: &ProfileRow) -> String {
        match self.own_name(p) {
            Some(own) => format!("{} ({own})", p.word),
            None => p.word.clone(),
        }
    }

    fn agent_words(&self, p: &ProfileRow) -> Chosen {
        let own = self.own_name(p).map(str::to_owned);
        let default = p.default.then(|| "default".to_owned());
        let lacks = match (p.installed, &p.no_key) {
            (false, _) if p.bridged => p.program.as_ref().map(|one| format!("needs {one}")),
            (false, _) => Some("not installed".to_owned()),
            (true, _) if p.no_sign_in.is_some() => Some("cannot sign in".to_owned()),
            (true, Some(_)) => Some("no key".to_owned()),
            (true, None) => None,
        };
        let more = own.into_iter().chain(p.model.clone()).chain(default);
        let more = more.chain(lacks);
        let more: Vec<String> = more.collect();
        Chosen {
            sign: p.sign.clone(),
            number: 1,
            words: p.word.clone(),
            more: more.join(" \u{b7} "),
        }
    }

    fn folder_words(&self, f: &StartFolder) -> Chosen {
        let own = self.folders().first().is_some_and(|o| o.path == f.path);
        Chosen {
            sign: String::new(),
            number: 0,
            words: folder_name(Path::new(&f.path), own),
            more: f.branch.clone().unwrap_or_default(),
        }
    }

    /// What the field OF can be, by its name in the hub.
    fn options(&self, of: Chooses) -> Vec<(String, Chosen)> {
        match of {
            Chooses::Agent => {
                let all = self.profiles().iter();
                all.map(|p| (p.name.clone(), self.agent_words(p))).collect()
            }
            Chooses::Folder => {
                let all = self.folders().iter();
                all.map(|f| (f.path.clone(), self.folder_words(f)))
                    .collect()
            }
        }
    }
}

/// The name of the folder PATH: of the project's OWN folder the last part, of a worktree the one before it too, as many
/// projects have a worktree of the same name.
fn folder_name(path: &Path, own: bool) -> String {
    let last = path.file_name().map(|n| n.to_string_lossy());
    let Some(last) = last else {
        return path.to_string_lossy().into_owned();
    };
    let over = path.parent().and_then(Path::file_name);
    match over.filter(|_| !own) {
        Some(over) => format!("{}/{last}", over.to_string_lossy()),
        None => last.into_owned(),
    }
}

/// The tag of the first message of window OS, and of its fields.
fn tag(os: u64) -> String {
    format!("agents-new:{os}")
}

/// The tag of the field OF in window OS: its menu stands under it.
pub(super) fn field_tag(os: u64, of: Chooses) -> String {
    match of {
        Chooses::Agent => format!("agents-new-agent:{os}"),
        Chooses::Folder => format!("agents-new-folder:{os}"),
    }
}

/// The form of window OS over CORE, with the panel's page P.
pub(super) fn form(ui: &mut Ui, core: &Core, p: Obj<list::Page>, os: u64) {
    ui.pane_head(|ui| {
        ui.icon_button(Icon("arrow-left"), "Back to the agents", "agent.back");
        ui.label("New agent")
            .style(Style::Strong)
            .role(Role::Heading)
            .width(Size::Fill(1.0));
        super::list::hide_button(ui);
    })
    .width(Size::Fill(1.0));
    talk::away(ui, move |r| p.away(r));
    let core = core.clone();
    ui.column(move |ui| {
        let s = core.page;
        title(ui, "Agent", 0.0);
        chooser(ui, move |r| s.agent(r).0, "Agent", os, Chooses::Agent);
        ui.switch(
            move |r| s.problem(r).0,
            |ui, problem| {
                if let Some(problem) = problem {
                    says(ui, problem);
                }
            },
        );
        title(ui, "Folder", size::S2);
        chooser(ui, move |r| s.folder(r).0, "Folder", os, Chooses::Folder);
        ui.when(
            move |r| !s.hint(r).is_empty(),
            move |ui| {
                ui.text(move |r| s.hint(r))
                    .style(Style::Label)
                    .colour(T::Muted)
                    .width(Size::Fill(1.0))
                    .wrap();
            },
        );
        title(ui, "What must it do?", size::S2);
        let view = Rc::clone(&core.field);
        ui.switch(
            move |r| s.field(r),
            move |ui, field| {
                let view = view.get().filter(|_| *field > 0);
                ui.row(move |ui| {
                    if let Some(v) = view {
                        ui.view(v)
                            .words(TASK_ROWS)
                            .label("What must it do?")
                            .tag(&tag(os))
                            .width(Size::Fill(1.0));
                    }
                })
                .pad(Pad::all(size::S2))
                .height(Lp(TASK_HIGH))
                .width(Size::Fill(1.0))
                .fill(T::Editor)
                .ring(T::BorderStrong)
                .focus_within()
                .round(T::RBtn);
            },
        );
        ui.switch(
            move |r| s.start(r).0,
            |ui, start| {
                let start = start.clone();
                ui.row(move |ui| {
                    let mut b = ui.command_button("agent.start");
                    b.words(&start.words);
                    if start.on {
                        b.primary().key_hint("Ctrl \u{21b5}");
                    } else {
                        b.disabled();
                    }
                    ui.command_button("agent.back").words("Cancel");
                })
                .gap(Lp(size::S2))
                .pad(Pad {
                    top: size::S2,
                    ..Pad::default()
                })
                .flow();
            },
        );
    })
    .gap(Lp(size::S1))
    .pad(Pad {
        left: size::CHEVRON,
        top: size::S1,
        right: size::CHEVRON,
        bottom: size::CHEVRON,
    })
    .width(Size::Fill(1.0));
}

pub(super) fn title(ui: &mut Ui, words: &'static str, above: f32) {
    ui.row(move |ui| {
        ui.label(words).style(Style::LabelStrong).colour(T::Muted);
    })
    .pad(Pad {
        top: above,
        ..Pad::default()
    });
}

/// The field WHICH of window OS, which shows what is chosen; a click opens its menu under it.
fn chooser(
    ui: &mut Ui,
    of: impl Fn(&tafl::Rd) -> Option<Chosen> + 'static,
    name: &'static str,
    os: u64,
    which: Chooses,
) {
    let tag = field_tag(os, which);
    ui.switch(of, move |ui, chosen| {
        let chosen = chosen.clone();
        let says = chosen.as_ref().map_or("", |c| c.words.as_str());
        let says = format!("{name}: {says}");
        ui.field_box(move |ui| {
            let words = match &chosen {
                Some(c) if c.sign.is_empty() => {
                    ui.icon(|_| Icon("folder")).width(Lp(size::CHEVRON));
                    c.words.as_str()
                }
                Some(c) => {
                    let mark = super::mark(&c.sign, c.number);
                    ui.disc(&mark, super::identity(&c.sign, c.number));
                    c.words.as_str()
                }
                None => "",
            };
            ui.label(words).width(Size::Fill(1.0)).cut();
            if let Some(c) = chosen.as_ref().filter(|c| !c.more.is_empty()) {
                ui.label(&c.more)
                    .style(Style::Label)
                    .colour(T::Muted)
                    .share(MORE);
            }
            ui.icon(|_| Icon("chevron-down"))
                .width(Lp(size::CHEVRON))
                .colour(T::Muted);
        })
        .width(Size::Fill(1.0))
        .press(which.command(), None)
        .role(Role::Button)
        .label(&says)
        .tag(&tag);
    });
}

/// Why the chosen agent does not start, and what the user can do about it.
fn says(ui: &mut Ui, problem: &Problem) {
    let (icon, tone, words) = match problem {
        Problem::NotHere(name, program, unread) => {
            let mut words = format!("{name} is not on this machine.");
            if let Some(program) = program {
                words.push_str(&format!(
                    " drgnx starts it with the program {program}, which is not on your PATH."
                ));
            }
            if let Some(why) = unread {
                words.push_str(&format!(" Your login shell was not read: {why}."));
            }
            ("triangle-alert", Tone::Warn, words)
        }
        Problem::NoBridge(name, program) => (
            "triangle-alert",
            Tone::Warn,
            format!(
                "{name} is on this machine. drgnx needs the program {program} to talk to it, and it is not on your PATH."
            ),
        ),
        Problem::Reading(name) => (
            "triangle-alert",
            Tone::Warn,
            format!("drgnx still reads your login shell, to find {name}."),
        ),
        Problem::NoKey(name, provider) => (
            "triangle-alert",
            Tone::Warn,
            format!("{name} cannot start: drgnx has no key for {provider}."),
        ),
        Problem::NoSignIn(name, why) => (
            "triangle-alert",
            Tone::Warn,
            format!(
                "{name} cannot sign in: {why} Choose another agent, or read what {name} needs."
            ),
        ),
        Problem::Failed(name, words, _) => (
            "circle-x",
            Tone::Error,
            format!("{name} did not start. It says: \u{201c}{words}\u{201d}."),
        ),
        Problem::Unsure(name) => (
            "triangle-alert",
            Tone::Warn,
            format!(
                "Not certain that {name} started. drgnx asks again when the hub is back, and never starts it two times."
            ),
        ),
        Problem::Unread(why) => (
            "triangle-alert",
            Tone::Warn,
            format!("The agents that can start were not read. {why}"),
        ),
    };
    let link = match problem {
        Problem::NotHere(..) | Problem::NoBridge(..) => {
            Some(("How to install it", "agent.how-to-install"))
        }
        Problem::Reading(_) => Some(("Try again", "agent.read-agents")),
        Problem::NoKey(..) => None,
        Problem::Failed(_, _, true) => Some(("How to sign in", "agent.how-to-sign-in")),
        Problem::NoSignIn(..) => Some(("What you can do", "agent.how-to-sign-in")),
        Problem::Unread(_) => Some(("Try again", "agent.read-agents")),
        Problem::Failed(..) | Problem::Unsure(_) => None,
    };
    let mut b = match link {
        Some((link, command)) => ui.notice_link(icon, tone, &words, move |ui| {
            ui.label(link).style(Style::Link).press(command, None);
        }),
        None => ui.notice(icon, tone, move |_| words.clone()),
    };
    b.width(Size::Fill(1.0));
}

/// The number of the start RUN (the agent and its folder) in the project at ROOT with TEXT, which the draft has at STEP.
fn request_of(root: &Path, run: (&str, &str), step: &str, text: &str) -> String {
    let of = format!("{}\n{}\n{}\n{step}\n{text}", root.display(), run.0, run.1);
    let hash = skra::content_hash(of.as_bytes());
    hash.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

impl App {
    /// The panel of window OS has a form: its models.
    pub(super) fn bind_start(&mut self, os: u64) -> Core {
        if let Some(f) = self.team.starts.forms.get(&os) {
            return f.core.clone();
        }
        let starts = &mut self.team.starts;
        let core = starts.cores.pop().unwrap_or_else(|| Core {
            page: new_page(&mut self.engine),
            field: Rc::default(),
        });
        let form = Form {
            core: core.clone(),
            agent: None,
            folder: None,
            field_of: None,
            drawn: blank_page(),
        };
        self.team.starts.forms.insert(os, form);
        core
    }

    /// Window OS closes: its form says nothing any more.
    pub(super) fn unbind_start(&mut self, os: u64) {
        let Some(mut f) = self.team.starts.forms.remove(&os) else {
            return;
        };
        self.start_field(&mut f, None);
        self.draw_start(&mut f, blank_page());
        self.team.starts.cores.push(f.core);
    }

    /// Another project opens in the windows CHANGED: their forms choose again. A start that is on its way goes on. What
    /// the hub said of a project that is not in HELD any more is let go.
    pub(super) fn close_starts(&mut self, changed: &[u64], held: &BTreeSet<PathBuf>) {
        let mut forms = std::mem::take(&mut self.team.starts.forms);
        for (_, f) in forms.iter_mut().filter(|(os, _)| changed.contains(os)) {
            self.start_field(f, None);
            (f.agent, f.folder) = (None, None);
        }
        self.team.starts.forms = forms;
        let starts = &mut self.team.starts;
        starts.known.retain(|root, _| held.contains(root));
        starts.flight.retain(|root, _| held.contains(root));
        starts.again.retain(|root| held.contains(root));
    }

    /// The documents were made again: the views of the old ones are gone.
    pub(super) fn starts_again(&mut self) {
        for f in self.team.starts.forms.values_mut() {
            f.core.field.set(None);
            f.field_of = None;
            f.drawn = blank_page();
        }
    }

    fn draw_start(&mut self, f: &mut Form, page: StartPage) -> bool {
        if f.drawn == page {
            return false;
        }
        f.drawn = page.clone();
        let obj = f.core.page;
        self.engine
            .write(tafl::Origin::Model, |w| obj.update(w, |m| *m = page));
        true
    }

    /// The field of F shows the draft OF.
    fn start_field(&mut self, f: &mut Form, of: Option<(String, DocId)>) {
        let docs = self.docs.documents();
        if let Some(old) = f.core.field.take() {
            docs.close_view(old);
        }
        f.field_of = None;
        let Some((key, doc)) = of else {
            return;
        };
        match docs.open_words(&mut self.engine, doc) {
            Ok(v) => {
                f.core.field.set(Some(v));
                f.field_of = Some((key, doc));
            }
            Err(e) => tracing::warn!("the field of a new agent has no text: {e}"),
        }
    }

    /// The folder of the project whose agents the form of window OS starts.
    fn start_root(&self, os: u64) -> Option<PathBuf> {
        Some(self.feed_at(os)?.root().to_path_buf())
    }

    /// The name of the draft of the form of window OS.
    fn start_key_of(&self, os: u64) -> Option<String> {
        Some(format!("{NEW}{}", self.start_root(os)?.display()))
    }

    /// The draft of the form whose field is to be in VIEW.
    pub(super) fn start_draft(&self, view: &Rc<Cell<Option<Obj<ViewModel>>>>) -> Option<String> {
        self.start_key_of(self.team.starts.window_of(view)?)
    }

    /// "New agent" opens in window OS, with the keys in the message.
    pub(super) fn open_start(&mut self, os: u64) -> villa::Result<()> {
        self.show_agents(os)?;
        if self.team.chats.reads(os) {
            self.close_talk(os);
        }
        let root = self.start_root(os);
        // a folder of before that is not one of the project's is not kept for a new form
        let offer = self.team.starts.offer(os, root.as_deref());
        let lost = offer.chosen_folder().is_some_and(|c| {
            let all = offer.folders();
            !all.is_empty() && all.iter().all(|f| f.path != c)
        });
        let starts = &mut self.team.starts;
        starts.again.extend(root);
        if let Some(f) = starts.forms.get_mut(&os).filter(|_| lost) {
            f.folder = None;
        }
        if let Some(v) = self.team.views.get_mut(&os) {
            v.turn_to(Side::New);
        }
        self.keys_to_start(os);
        Ok(())
    }

    /// The keys of window OS go to the message of its form.
    pub(super) fn keys_to_start(&mut self, os: u64) {
        if let Some(f) = self.team.starts.forms.get(&os) {
            let field = Rc::clone(&f.core.field);
            self.docs.documents().focus_view(os, field);
        }
    }

    /// The form of window OS shows what is so now, while it is OPEN; whether it draws again.
    pub(super) fn sync_start(&mut self, os: u64, open: bool) -> bool {
        let Some(mut f) = self.team.starts.forms.remove(&os) else {
            return false;
        };
        let key = self.start_key_of(os).filter(|_| open);
        let mut page = blank_page();
        if let Some(key) = key {
            if let Some(root) = self.start_root(os) {
                self.ask_profiles(&root);
            }
            let doc = self.draft_doc(&key);
            let of = doc.map(|d| (key.clone(), d));
            let had = f.core.field.get().is_some()
                && self.docs.docs().keys_view(os) == f.core.field.get();
            let moved = f.field_of != of;
            if moved {
                self.start_field(&mut f, of);
                self.team.starts.field += 1;
            }
            page.field = match f.core.field.get() {
                Some(_) if moved => self.team.starts.field,
                Some(_) => f.drawn.field,
                None => 0,
            };
            if had && moved {
                let field = Rc::clone(&f.core.field);
                self.docs.documents().focus_view(os, field);
            }
            self.team.starts.forms.insert(os, f);
            self.start_page(os, &mut page);
            let Some(back) = self.team.starts.forms.remove(&os) else {
                return true;
            };
            f = back;
        } else {
            self.start_field(&mut f, None);
        }
        let other = self.draw_start(&mut f, page);
        self.team.starts.forms.insert(os, f);
        other
    }

    /// What the form of window OS says beside its message.
    fn start_page(&self, os: u64, page: &mut StartPage) {
        let away = self.agents_away();
        let starts = &self.team.starts;
        let root = self.start_root(os);
        let root = root.as_deref();
        let run = root.and_then(|r| starts.runs.get(r));
        let failed = root.and_then(|r| starts.failed.get(r));
        let offer = starts.offer(os, root);
        if let Some(Known { list: Err(why), .. }) = offer.known {
            page.problem = Keep(Some(Problem::Unread(why.clone())));
        }
        let Some(p) = offer.agent() else {
            return;
        };
        let name = offer.name(p);
        page.agent = Keep(Some(offer.agent_words(p)));
        let folder = offer.folder();
        page.folder = Keep(folder.map(|f| offer.folder_words(f)));
        let failed = failed.filter(|(of, _)| *of == p.name);
        page.problem = Keep(match (run, failed) {
            (Some(r), _) if r.unsure => Some(Problem::Unsure(name)),
            (Some(_), _) => None,
            (None, Some((_, words))) => {
                let signs = steps::asks_to_sign_in(words);
                Some(Problem::Failed(name, words.clone(), signs))
            }
            (None, None) => offer.lacks(p),
        });
        let own = offer.folders().first();
        let own = own.zip(folder).is_some_and(|(o, f)| o.path == f.path);
        if own && page.problem.0.is_none() {
            page.hint = "It works in your folder. You see its changes at once.".to_owned();
        }
        let lost = offer.chosen_folder().filter(|_| folder.is_none());
        if let Some(lost) = lost.filter(|_| !offer.folders().is_empty()) {
            page.hint = format!("{lost} is not a folder of this project. Choose a folder.");
        }
        let words = match (run, failed) {
            (Some(r), _) if !r.unsure => "Starting\u{2026}",
            (Some(_), _) | (None, Some(_)) => "Start again",
            (None, None) => "Start",
        };
        page.start = Keep(StartButton {
            words: words.to_owned(),
            on: !away
                && offer.lacks(p).is_none()
                && folder.is_some()
                && page.field > 0
                && run.is_none_or(|r| r.unsure),
        });
    }

    /// The hub is asked which agents can start in the project at ROOT, when that is not known on this connection.
    fn ask_profiles(&mut self, root: &Path) {
        let link = self.link.as_ref();
        let Some((link, now)) = link.and_then(|l| Some((l.clone(), l.connection()?))) else {
            return;
        };
        let starts = &mut self.team.starts;
        let known = starts.known.get(root).is_some_and(|k| k.connection == now);
        let asked = starts.flight.get(root).is_some_and(|(_, on)| *on == now);
        if asked || known && !starts.again.contains(root) {
            return;
        }
        self.team.last += 1;
        let number = self.team.last;
        starts.again.remove(root);
        starts.flight.insert(root.to_path_buf(), (number, now));
        let params = json!({ "project": root.to_string_lossy() });
        let call = link
            .hub()
            .call::<_, Profiles>("agents/profiles", &params, DEADLINE);
        let pool = link.pool().clone();
        pool.spawn("app:agents-profiles", async move {
            let answer = call.await.map_err(|e| e.to_string());
            let got = Got::Profiles { number, answer };
            link.tell(Msg::Agents(Box::new(Told(got))));
        })
        .detach("a read of the agents that can start ends with the hub's answer");
    }

    /// The ANSWER to the question NUMBER for the agents that can start.
    pub(super) fn profiles_told(&mut self, number: u64, answer: &Result<Profiles, String>) {
        let starts = &mut self.team.starts;
        let mut all = starts.flight.iter();
        let Some(root) = all.find(|(_, (n, _))| *n == number).map(|(r, _)| r.clone()) else {
            return;
        };
        let Some((_, connection)) = starts.flight.remove(&root) else {
            return;
        };
        let list = answer.clone();
        starts.known.insert(root, Known { connection, list });
        for v in self.team.views.values_mut() {
            v.dirty = true;
        }
    }

    /// The agents that a picture can start, with no hub.
    pub(crate) fn hold_made_profiles(&mut self, list: Profiles) {
        for root in self.team.feeds.keys() {
            let (connection, list) = (0, Ok(list.clone()));
            let known = Known { connection, list };
            self.team.starts.known.insert(root.clone(), known);
        }
        self.sync_agents();
    }

    /// The start of a picture failed, and the agent said WORDS.
    pub(crate) fn hold_made_failure(&mut self, agent: &str, words: &str) {
        for root in self.team.feeds.keys() {
            let failed = (agent.to_owned(), words.to_owned());
            self.team.starts.failed.insert(root.clone(), failed);
        }
        self.sync_agents();
    }

    /// The agents are read again after a read that failed.
    pub(super) fn read_profiles_again(&mut self) {
        let starts = &mut self.team.starts;
        starts.again.extend(starts.known.keys().cloned());
    }

    /// What the field OF of the form of window OS can be; nothing while the form does not show.
    pub(crate) fn start_options(&self, os: u64, of: Chooses) -> Vec<(String, Chosen)> {
        if self.agents_side(os) == Some(Side::New) {
            let root = self.start_root(os);
            self.team.starts.offer(os, root.as_deref()).options(of)
        } else {
            Vec::new()
        }
    }

    /// The menu of the field OF of window OS is to open under it.
    pub(super) fn pick_start(&mut self, os: u64, of: Chooses) -> villa::Result<()> {
        let docs = self.docs.docs();
        let field = docs.tagged(os, &field_tag(os, of)).first().copied();
        let some = !self.start_options(os, of).is_empty();
        let Some(field) = field.filter(|_| some) else {
            return Err(villa::Error::invalid(
                "There is nothing to choose from yet.",
            ));
        };
        self.docs.documents().set_focus(os, field);
        self.queue_menu(os, crate::menus::Ask::Keys);
        Ok(())
    }

    /// The field OF of window OS is the choice NAME from now on, and the message has the keys.
    pub(crate) fn choose_start(&mut self, os: u64, of: Chooses, name: &str) -> Changed {
        if let Some(f) = self.team.starts.forms.get_mut(&os) {
            let field = match of {
                Chooses::Agent => &mut f.agent,
                Chooses::Folder => &mut f.folder,
            };
            *field = Some(name.to_owned());
        }
        self.keys_to_start(os);
        self.sync_agents();
        self.all_dirty()
    }

    /// The letters of the agent that the form of window OS has.
    pub(super) fn start_sign(&self, os: u64) -> Option<String> {
        let root = self.start_root(os);
        let offer = self.team.starts.offer(os, root.as_deref());
        Some(offer.agent()?.sign.clone())
    }

    /// The agent of the form in window OS starts, once: while a start of this project is on its way, another press does
    /// nothing, and one of which nobody knows the end is asked again as it was.
    pub(super) fn start_agent(&mut self, os: u64) -> villa::Result<()> {
        let invalid = |why: &str| villa::Error::invalid(why);
        let root = self.start_root(os);
        let root = root.ok_or_else(|| invalid("No project is open: there are no agents."))?;
        match self.team.starts.runs.get(&root) {
            Some(r) if !r.unsure => return Ok(()),
            Some(_) => return self.ask_start(&root),
            None => {}
        }
        let offer = self.team.starts.offer(os, Some(&root));
        let p = offer.agent();
        let p = p.ok_or_else(|| invalid("The agents that can start are not read yet."))?;
        if let Some(problem) = offer.lacks(p) {
            let name = offer.name(p);
            return Err(villa::Error::invalid(match problem {
                Problem::NoKey(_, provider) => format!("drgnx has no key for {provider}."),
                Problem::NoSignIn(..) => format!("{name} cannot sign in."),
                _ => format!("{name} is not on this machine."),
            }));
        }
        let profile = p.name.clone();
        let folder = offer.folder().map(|f| f.path.clone());
        let folder = folder.ok_or_else(|| invalid("There is no folder to work in."))?;
        let key = format!("{NEW}{}", root.display());
        let doc = self.team.drafts.doc(&key);
        let doc = doc.ok_or_else(|| invalid("Your text is not read yet."))?;
        if self.paste_waits(doc) {
            return Err(invalid("The text that you paste is not here yet."));
        }
        let raw = self.draft_text(doc);
        let text = raw.trim().to_owned();
        if text.is_empty() {
            return Err(invalid("Write what the agent must do first."));
        }
        let step = self.docs.docs().text_doc(doc, |d| d.version().clone())?;
        let request = request_of(&root, (&profile, &folder), &format!("{step:?}"), &text);
        let run = Run {
            os,
            profile,
            folder,
            text,
            raw,
            request,
            connection: 0,
            unsure: false,
        };
        self.team.starts.failed.remove(&root);
        self.team.starts.runs.insert(root.clone(), run);
        self.ask_start(&root)
    }

    /// The hub gets the start of the project at ROOT that is on its way.
    fn ask_start(&mut self, root: &Path) -> villa::Result<()> {
        let link = self.link.as_ref().filter(|l| l.connection().is_some());
        let Some(link) = link.cloned() else {
            // nothing went out: an unsure one waits for the next connection
            let runs = &mut self.team.starts.runs;
            if runs.get(root).is_some_and(|r| !r.unsure) {
                runs.remove(root);
            }
            return Err(villa::Error::unavailable(
                "The hub is not connected. Your text stays in the field.",
            ));
        };
        let Some(r) = self.team.starts.runs.get_mut(root) else {
            return Ok(());
        };
        (r.unsure, r.connection) = (false, link.connection_of_a_call());
        let params = json!({
            "profile": r.profile, "cwd": r.folder, "request": r.request, "message": r.text,
        });
        let call = link
            .hub()
            .call::<_, Started>("agents/start", &params, START);
        let (root, request) = (root.to_path_buf(), r.request.clone());
        let pool = link.pool().clone();
        pool.spawn("app:agents-start", async move {
            let result = Arc::new(call.await);
            let got = Got::Started {
                root,
                request,
                result,
            };
            link.tell(Msg::Agents(Box::new(Told(got))));
        })
        .detach("the start of an agent ends with the hub's answer");
        Ok(())
    }

    /// The hub answers again: the starts of which nobody knows the end are asked again, with their numbers.
    pub(super) fn start_unsure(&mut self) {
        let runs = self.team.starts.runs.iter();
        let unsure: Vec<PathBuf> = runs
            .filter(|(_, r)| r.unsure)
            .map(|(root, _)| root.clone())
            .collect();
        for root in unsure {
            if let Err(e) = self.ask_start(&root) {
                tracing::debug!("a start waits for the next connection: {e}");
            }
        }
    }

    /// What became of the start REQUEST in the project at ROOT.
    pub(super) fn start_told(
        &mut self,
        b: &saman::Blocking,
        (root, request): (&Path, &str),
        result: &villa::Result<Started>,
    ) {
        let runs = &mut self.team.starts.runs;
        if runs.get(root).is_none_or(|r| r.request != request) {
            return;
        }
        let Some(run) = runs.remove(root) else {
            return;
        };
        let here = self.feed_at(run.os).is_some_and(|f| f.root() == root);
        let key = format!("{NEW}{}", root.display());
        match result {
            Ok(started) if here => {
                if let Some(doc) = self.team.drafts.doc(&key) {
                    self.take_out(b, doc, &run.raw);
                }
                self.show_started(run.os, &started.id);
            }
            Ok(_) => self.forget_sent(&key, run.raw),
            Err(e) => {
                let ended = matches!(e.kind(), villa::Kind::Unavailable | villa::Kind::Timeout);
                if ended && erindi::sent(e) != Some(false) {
                    let now = self.link.as_ref().and_then(Link::connection);
                    let other = now.is_some_and(|now| now != run.connection);
                    let unsure = Run {
                        unsure: true,
                        ..run
                    };
                    self.team.starts.runs.insert(root.to_path_buf(), unsure);
                    // the hub was back before this end was known
                    if other && let Err(e) = self.ask_start(root) {
                        tracing::debug!("a start waits for the next connection: {e}");
                    }
                    return;
                }
                let words = super::rows::plain(e.message());
                let words = words.trim_end_matches('.').to_owned();
                let failed = (run.profile, words);
                self.team.starts.failed.insert(root.to_path_buf(), failed);
                let side = self.team.views.get(&run.os).map(|v| v.side);
                let shows = side == Some(Side::New) && self.agents_shown(run.os);
                if !here || !shows {
                    self.command_failed_in(run.os, "agent.start", e);
                }
            }
        }
    }

    /// The agent SESSION started from the form of window OS: it is selected there, and its conversation opens when the user
    /// is still in the panel.
    fn show_started(&mut self, os: u64, session: &str) {
        let keys = self.agents_have_keys(os) || self.docs.docs().focused(os).is_none();
        let Some(v) = self.team.views.get_mut(&os) else {
            return;
        };
        if v.side != Side::New {
            return;
        }
        v.turn_to(Side::List);
        v.choose(Pick::Agent(session.to_owned()));
        if keys {
            self.agents_home(os);
            self.team.expect.insert(os, session.to_owned());
            self.agents_expected();
        }
    }

    /// The key EV of window OS while its form has the keys; none when it does nothing of its own with it.
    pub(super) fn start_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        let held = self.team.press.as_ref().is_some_and(|p| p.held);
        let form = self.team.starts.forms.get(&os)?;
        let field = form.core.field.get();
        let writes = field.is_some() && self.docs.docs().keys_view(os) == field;
        let KeyCode::Named(key) = ev.key else {
            return self.run_chord(b, os, ev);
        };
        let plain = !ev.ctrl && !ev.alt && !ev.sup;
        match key {
            Named::Enter if ev.ctrl && !ev.alt && !ev.sup && !ev.shift => {
                if held {
                    return Some(Changed::Nothing);
                }
                Some(self.agents_do(os, "agent.start"))
            }
            Named::Enter if plain && writes => {
                Some(self.run_id(b, os, "edit.newline", Value::Null))
            }
            Named::Enter if held => Some(Changed::Nothing),
            Named::Escape if plain && !ev.shift => Some(self.agents_do(os, "agent.back")),
            Named::Tab if plain && writes => {
                self.docs.documents().walk_focus(os, ev.shift);
                Some(self.all_dirty())
            }
            _ => self.run_chord(b, os, ev),
        }
    }
}

fn new_page(e: &mut Engine) -> Obj<StartPage> {
    e.write(tafl::Origin::Model, |w| w.insert(blank_page()))
}
