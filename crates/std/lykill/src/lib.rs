//! lykill (*lykill*, a key): the one key engine (docs/develop/standards/keys.md).
//!
//! A [`Keymap`] holds bindings: a chord, a command id, and where it applies (a context expression, [`When`]). A
//! profile is a TOML file of bindings (`emacs.toml`, `vscode.toml`: `schema = 1` and one `[[bind]]` row per chord);
//! [`Profiles::load`] reads a folder of them, and [`Profile::builtin`] the rows the editor ships. [`Keymap::resolve`] says whether a chord is a command, the start of a longer chord, or nothing. A
//! [`Session`] holds the chord typed so far and drops a prefix that waited too long, on the virtual clock in tests.
//!
//! The shell's raw key events are turned into [`KeyEvent`]s at the edge and read nowhere else (`no-raw-key-event`).

mod key;
mod shell;
mod when;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub use key::{KeyCode, KeyEvent, Named, format_chord, parse_chord, shown_chord};
pub use when::{KeyContext, Term, When};

/// The schema number of a profile file and of the user's `keys.toml`: any other number is refused.
pub const SCHEMA: i64 = 1;

/// The built-in profiles' texts: the rows the editor ships (the zoom keys), by profile name.
const BUILTIN: &[(&str, &str)] = &[
    ("emacs", include_str!("../keys/emacs.toml")),
    ("vscode", include_str!("../keys/vscode.toml")),
];

/// The names of the profiles the editor ships.
pub fn builtin_names() -> impl Iterator<Item = &'static str> {
    BUILTIN.iter().map(|(name, _)| *name)
}

/// The chords no extension may bind or start a chord with: cancel, the command key and the palette's keys. A key the user
/// always has, whatever an extension does.
pub const RESERVED: &[&str] = &["C-g", "M-x", "ctrl+shift+p", "f1"];

/// One binding.
#[derive(Clone, Debug)]
pub struct Binding {
    pub chord: Vec<KeyEvent>,
    pub command: String,
    pub when: Option<When>,
    /// The profile file and line it came from, when it came from one.
    pub source: Option<(String, u32)>,
    /// Who bound it, when it was an extension (the one origin whose bindings are checked again when a profile is layered).
    pub by: Option<bod::Origin>,
    /// Bound by the user's own level (a rebinding of an extension's command): it wins over every other binding.
    pub user: bool,
}

/// An extension's binding that was dropped because a profile made it a prefix.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Dropped {
    pub extension: String,
    pub command: String,
    pub chord: Vec<KeyEvent>,
}

/// What a chord is in a context.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Resolution {
    Command(String),
    /// More keys are needed: some binding starts with this chord.
    Prefix,
    None,
}

/// The bindings in force. A later binding of the same chord and context wins.
#[derive(Clone, Default, Debug)]
pub struct Keymap {
    bindings: Vec<Binding>,
    wanted: Vec<Wanted>,
    overrides: Vec<Override>,
    /// The user's `keys.toml`: where the overrides are kept, and written after each decision.
    user_file: Option<PathBuf>,
    /// The order of the user's decisions: one turn holds a change in memory and the write of its [`KeysWrite`], so two
    /// decisions reach the file in the order they were made. A clone shares it (it writes the same file).
    user_turn: Arc<saman::Serial>,
}

/// The text of the user's `keys.toml` after a decision, made in memory by [`Keymap::rebind_by_user`] or
/// [`Keymap::unbind_by_user`]. The caller writes it with [`KeysWrite::write`] after the keymap's lock ends, in the same
/// turn of [`Keymap::user_turn`] as the change (`concurrency/no-guard-across-token`).
#[must_use = "the user's keys file is written only by `write`"]
#[derive(Debug)]
pub struct KeysWrite(Option<(PathBuf, String)>);

impl KeysWrite {
    /// Write the file atomically (no user file attached: nothing). When the write fails, the decision stays in force in
    /// memory and the error says that the file was not written.
    pub fn write(self, b: &saman::Blocking) -> villa::Result<()> {
        let Some((file, text)) = self.0 else {
            return Ok(());
        };
        if let Some(dir) = file.parent() {
            eitri::fs::create_dir_all(b, dir).map_err(villa::Error::from)?;
        }
        eitri::replace_file(b, &file, text.as_bytes()).map_err(|e| {
            villa::Error::io(format!(
                "The user's keys file {} could not be written.",
                file.display()
            ))
            .with_detail(e.to_string())
        })
    }
}

/// What became of a binding an extension asked for.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum WantedState {
    /// In force.
    Bound,
    /// Refused when the extension asked (why).
    Refused(String),
    /// Dropped when a profile was layered after it (why).
    Dropped(String),
    /// The user bound the command to another chord.
    Rebound(Vec<KeyEvent>),
    /// The user unbound this chord.
    Unbound,
}

/// A binding an extension asked for, kept whether or not it is in force: the `keys` view lists them, and the user
/// rebinds the ones that clash without touching the extension.
#[derive(Clone, PartialEq, Debug)]
pub struct Wanted {
    pub extension: String,
    pub command: String,
    pub chord: Vec<KeyEvent>,
    pub when: Option<When>,
    pub state: WantedState,
}

/// The user's decision about one extension chord, kept in the user's own level (never in the extension). It is keyed
/// by the extension's command and the chord it asked for, so it holds across the extension's reloads and updates.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Override {
    pub command: String,
    pub from: Vec<KeyEvent>,
    /// The chord the user chose; none unbinds.
    pub to: Option<Vec<KeyEvent>>,
    /// The context the extension wanted the binding in (empty: everywhere); the user's chord applies in it too.
    pub when: String,
}

impl Keymap {
    pub fn new() -> Keymap {
        Keymap::default()
    }

    /// Bind CHORD (text, either spelling) to COMMAND where WHEN holds (empty: everywhere).
    pub fn bind(&mut self, chord: &str, command: &str, when: &str) -> villa::Result<()> {
        self.bindings.push(Binding {
            chord: parse_chord(chord)?,
            command: command.to_string(),
            when: parse_when(when)?,
            source: None,
            by: None,
            user: false,
        });
        Ok(())
    }

    /// What `bind` does, for the origin ORIGIN: an extension's binding may not be, or start with, a reserved key, may not
    /// be a chord that is bound, the start of a longer one, or extend a shorter one (that one would be reached first),
    /// wherever the two contexts can hold at once. A binding that is refused is kept as a wanted one, and
    /// a user's override of it (a rebinding, or an unbinding) is applied instead of a refusal.
    pub fn bind_by(
        &mut self,
        origin: &bod::Origin,
        chord: &str,
        command: &str,
        when: &str,
    ) -> villa::Result<()> {
        let bod::Origin::Extension(ext) = origin else {
            return self.bind(chord, command, when);
        };
        let wanted = parse_chord(chord)?;
        let ctx = parse_when(when)?;
        if let Some(o) = self
            .overrides
            .iter()
            .find(|o| o.command == command && o.from == wanted)
        {
            let state = match &o.to {
                Some(to) => WantedState::Rebound(to.clone()),
                None => WantedState::Unbound,
            };
            self.note(ext, command, &wanted, &ctx, state);
            return Ok(());
        }
        if let Err(why) = self.check_extension(origin, command, &wanted, &ctx) {
            self.note(
                ext,
                command,
                &wanted,
                &ctx,
                WantedState::Refused(why.message().to_string()),
            );
            return Err(why);
        }
        self.bind(chord, command, when)?;
        if let Some(b) = self.bindings.last_mut() {
            b.by = Some(origin.clone());
        }
        self.note(ext, command, &wanted, &ctx, WantedState::Bound);
        Ok(())
    }

    /// An extension's binding is refused where it could win over another's: wherever both contexts can hold, not only
    /// where their words are equal. Its own binding of the same chord to the same command is no clash.
    fn check_extension(
        &self,
        origin: &bod::Origin,
        command: &str,
        wanted: &[KeyEvent],
        ctx: &Option<When>,
    ) -> villa::Result<()> {
        for r in RESERVED {
            let reserved = parse_chord(r)?;
            if wanted.first() == reserved.first() {
                return Err(villa::Error::refused(format!(
                    "The key `{r}` is reserved: an extension may not use it."
                )));
            }
        }
        for b in &self.bindings {
            if !When::overlaps(b.when.as_ref(), ctx.as_ref()) {
                continue;
            }
            if b.chord == wanted {
                if b.command != command || b.by.as_ref() != Some(origin) {
                    return Err(villa::Error::refused("That chord is bound already."));
                }
            } else if b.chord.starts_with(wanted) {
                return Err(villa::Error::refused(
                    "That chord is the start of a longer binding: an extension may not shadow it.",
                ));
            } else if wanted.starts_with(&b.chord) {
                return Err(villa::Error::refused(
                    "A shorter binding is on the start of that chord, so it could never be reached.",
                ));
            }
        }
        Ok(())
    }

    fn note(
        &mut self,
        ext: &str,
        command: &str,
        chord: &[KeyEvent],
        when: &Option<When>,
        state: WantedState,
    ) {
        if let Some(w) = self.wanted.iter_mut().find(|w| {
            w.extension == ext && w.command == command && w.chord == chord && w.when == *when
        }) {
            w.state = state;
        } else {
            self.wanted.push(Wanted {
                extension: ext.to_string(),
                command: command.to_string(),
                chord: chord.to_vec(),
                when: when.clone(),
                state,
            });
        }
    }

    /// Every binding an extension asked for, in force or not, with what became of it.
    pub fn wanted(&self) -> &[Wanted] {
        &self.wanted
    }

    /// Keep the user's decisions in FILE (the user's `keys.toml`): read now (a missing file is no decisions), and written
    /// atomically after every rebinding or unbinding (by its [`KeysWrite`]), so a restart finds them.
    pub fn attach_user_file(&mut self, b: &saman::Blocking, file: &Path) -> villa::Result<()> {
        self.user_file = Some(file.to_path_buf());
        if !eitri::fs::present(b, file) {
            return Ok(());
        }
        let bytes = read_file(b, file)?;
        let (overrides, problems) = parse_user(&bytes)?;
        if let Some(p) = problems.first() {
            return Err(villa::Error::invalid(format!(
                "The user's keys file {} has an entry that cannot be read.",
                file.display()
            ))
            .with_detail(p.clone()));
        }
        for o in &overrides {
            if let Some(to) = &o.to {
                self.bindings.push(Binding {
                    chord: to.clone(),
                    command: o.command.clone(),
                    when: parse_when(&o.when)?,
                    source: Some((file.display().to_string(), 0)),
                    by: None,
                    user: true,
                });
            }
        }
        self.overrides = overrides;
        Ok(())
    }

    /// The turn that orders the user's decisions: hold it across a decision and the write of its [`KeysWrite`].
    pub fn user_turn(&self) -> Arc<saman::Serial> {
        Arc::clone(&self.user_turn)
    }

    /// The user's overrides as the text of their keys file, for the caller to write with no lock held.
    fn user_keys(&self) -> KeysWrite {
        let Some(file) = &self.user_file else {
            return KeysWrite(None);
        };
        let mut doc = toml_edit::DocumentMut::new();
        doc["schema"] = toml_edit::value(SCHEMA);
        let mut rows = toml_edit::ArrayOfTables::new();
        for o in &self.overrides {
            let mut row = toml_edit::Table::new();
            row["command"] = toml_edit::value(o.command.as_str());
            row["from"] = toml_edit::value(format_chord(&o.from));
            row["to"] = toml_edit::value(o.to.as_deref().map(format_chord).unwrap_or_default());
            row["when"] = toml_edit::value(o.when.as_str());
            rows.push(row);
        }
        if !rows.is_empty() {
            doc["override"] = toml_edit::Item::ArrayOfTables(rows);
        }
        KeysWrite(Some((file.clone(), doc.to_string())))
    }

    /// The user's overrides, for the host to keep in the user's keymap level.
    pub fn overrides(&self) -> &[Override] {
        &self.overrides
    }

    /// Put back overrides the host kept (at startup); bindings asked for later meet them.
    pub fn set_overrides(&mut self, overrides: Vec<Override>) {
        self.overrides = overrides;
    }

    /// An extension goes away (unloaded, or about to reload): its bindings and wanted ones go. The user's overrides stay,
    /// so the extension's next binding meets them.
    pub fn unload_extension(&mut self, extension: &str) {
        self.bindings
            .retain(|b| !matches!(&b.by, Some(bod::Origin::Extension(e)) if e == extension));
        self.wanted.retain(|w| w.extension != extension);
    }

    fn wanted_index(&self, command: &str, from: &[KeyEvent]) -> villa::Result<usize> {
        self.wanted
            .iter()
            .position(|w| w.command == command && w.chord == from)
            .ok_or_else(|| villa::Error::not_found("No extension asked for that binding."))
    }

    /// The user binds COMMAND, which an extension wanted on FROM, to TO instead. The user's level wins over every
    /// extension's request; the extension is not touched. The change is in memory at once; the caller writes the
    /// returned [`KeysWrite`] after the keymap's lock ends, in one turn of [`Keymap::user_turn`] with this call.
    pub fn rebind_by_user(
        &mut self,
        command: &str,
        from: &[KeyEvent],
        to: &str,
    ) -> villa::Result<KeysWrite> {
        let to = parse_chord(to)?;
        let i = self.wanted_index(command, from)?;
        let when = self.wanted[i].when.clone();
        let when_text = when
            .as_ref()
            .map_or(String::new(), |w| w.text().to_string());
        self.drop_extension_binding(command, from);
        self.remove_user_binding(command, from);
        self.bindings.push(Binding {
            chord: to.clone(),
            command: command.to_string(),
            when,
            source: None,
            by: None,
            user: true,
        });
        // the user's binding is remembered with what it replaced, so a rebinding made again replaces it
        self.set_override(Override {
            command: command.to_string(),
            from: from.to_vec(),
            to: Some(to.clone()),
            when: when_text,
        });
        self.wanted[i].state = WantedState::Rebound(to);
        Ok(self.user_keys())
    }

    /// The user unbinds an extension's chord: it sticks across reloads. The returned [`KeysWrite`] is written as for
    /// [`Keymap::rebind_by_user`].
    pub fn unbind_by_user(&mut self, command: &str, from: &[KeyEvent]) -> villa::Result<KeysWrite> {
        let i = self.wanted_index(command, from)?;
        self.drop_extension_binding(command, from);
        self.remove_user_binding(command, from);
        self.set_override(Override {
            command: command.to_string(),
            from: from.to_vec(),
            to: None,
            when: self.wanted[i]
                .when
                .as_ref()
                .map_or(String::new(), |w| w.text().to_string()),
        });
        self.wanted[i].state = WantedState::Unbound;
        Ok(self.user_keys())
    }

    /// The user's binding made by an earlier override of COMMAND on FROM goes, so a new decision replaces it.
    fn remove_user_binding(&mut self, command: &str, from: &[KeyEvent]) {
        let Some(old) = self
            .overrides
            .iter()
            .find(|o| o.command == command && o.from == from)
            .and_then(|o| o.to.clone())
        else {
            return;
        };
        self.bindings
            .retain(|b| !(b.user && b.command == command && b.chord == old));
    }

    fn drop_extension_binding(&mut self, command: &str, from: &[KeyEvent]) {
        self.bindings.retain(|b| {
            !(matches!(b.by, Some(bod::Origin::Extension(_)))
                && b.command == command
                && b.chord == from)
        });
    }

    fn set_override(&mut self, o: Override) {
        self.overrides
            .retain(|e| !(e.command == o.command && e.from == o.from));
        self.overrides.push(o);
    }

    /// Whether CHORD is the start of a longer chord that is bound, in any context.
    pub fn shadows(&self, chord: &[KeyEvent]) -> bool {
        self.bindings
            .iter()
            .any(|b| b.chord.len() > chord.len() && b.chord.starts_with(chord))
    }

    /// Whether CHORD is the start of a longer chord that is bound in the context CTX (and only that one).
    /// Lay a profile over this keymap: its bindings win over the ones already here.
    /// An extension's binding that the profile makes a prefix is dropped (the profile's chord wins, as an extension may
    /// not shadow one): the dropped ones are returned, for the user to be told.
    pub fn layer(&mut self, profile: &Profile) -> Vec<Dropped> {
        self.bindings.extend(profile.bindings.iter().cloned());
        let mut dropped = Vec::new();
        let all = self.bindings.clone();
        // only where both can hold: a binding that applies elsewhere does not make this one a prefix
        self.bindings.retain(|b| {
            let Some(bod::Origin::Extension(ext)) = &b.by else {
                return true;
            };
            let shadows = all.iter().any(|o| {
                o.chord.len() > b.chord.len()
                    && o.chord.starts_with(&b.chord)
                    && When::overlaps(o.when.as_ref(), b.when.as_ref())
            });
            if shadows {
                dropped.push(Dropped {
                    extension: ext.clone(),
                    command: b.command.clone(),
                    chord: b.chord.clone(),
                });
            }
            !shadows
        });
        for d in &dropped {
            if let Some(w) = self.wanted.iter_mut().find(|w| {
                w.extension == d.extension && w.command == d.command && w.chord == d.chord
            }) {
                w.state = WantedState::Dropped(format!(
                    "The profile `{}` has a longer chord that starts with it.",
                    profile.name
                ));
            }
        }
        dropped
    }

    pub fn from_profile(profile: &Profile) -> Keymap {
        let mut k = Keymap::new();
        k.layer(profile);
        k
    }

    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }

    /// What CHORD is in CX: a command (the latest binding that applies), a prefix, or nothing. A command beats a prefix.
    pub fn resolve(&self, chord: &[KeyEvent], cx: &KeyContext) -> Resolution {
        let mut prefix = false;
        // the user's own level first (latest first), then the rest (latest first)
        let ordered = self
            .bindings
            .iter()
            .rev()
            .filter(|b| b.user)
            .chain(self.bindings.iter().rev().filter(|b| !b.user));
        for b in ordered {
            if b.when.as_ref().is_some_and(|w| !w.holds(cx)) {
                continue;
            }
            if b.chord == chord {
                return Resolution::Command(b.command.clone());
            }
            if b.chord.len() > chord.len() && b.chord.starts_with(chord) {
                prefix = true;
            }
        }
        if prefix {
            Resolution::Prefix
        } else {
            Resolution::None
        }
    }

    /// Why a key does what it does: the bindings of COMMAND (find-the-source for keys).
    pub fn bindings_of(&self, command: &str) -> Vec<&Binding> {
        self.bindings
            .iter()
            .filter(|b| b.command == command)
            .collect()
    }
}

/// A profile: a named set of bindings.
#[derive(Clone, Debug)]
pub struct Profile {
    pub name: String,
    pub bindings: Vec<Binding>,
}

impl Profile {
    /// A profile from the text of a file called NAME.toml: `schema = 1` and one `[[bind]]` row per chord (`command`,
    /// `keys`, and `when` where the chord applies). Rows that cannot be read are returned as `file:line: why`, not
    /// fatal; a file that is not TOML, or of another schema, is an error.
    pub fn parse(name: &str, bytes: &[u8]) -> villa::Result<(Profile, Vec<String>)> {
        let file = format!("{name}.toml");
        let text = String::from_utf8_lossy(bytes).into_owned();
        let doc = read_document(&text, &file, &format!("The key profile `{name}`"))?;
        let mut problems = Vec::new();
        let mut bindings = Vec::new();
        for (key, _) in doc.iter() {
            if key != "schema" && key != "bind" {
                problems.push(format!(
                    "{file}:1: the key `{key}` is not a key of a profile"
                ));
            }
        }
        let rows = doc
            .get("bind")
            .and_then(toml_edit::Item::as_array_of_tables);
        for row in rows.into_iter().flat_map(|r| r.iter()) {
            let line = row.span().map_or(1, |s| line_of(&text, s.start));
            let field = |key: &str| row.get(key).and_then(toml_edit::Item::as_str);
            for (key, _) in row.iter() {
                if !["command", "keys", "when"].contains(&key) {
                    problems.push(format!(
                        "{file}:{line}: the key `{key}` is not a key of a binding"
                    ));
                }
            }
            let (Some(command), Some(keys)) = (field("command"), field("keys")) else {
                problems.push(format!(
                    "{file}:{line}: a binding needs a `command` and `keys`, both text"
                ));
                continue;
            };
            let when = field("when").unwrap_or_default();
            match parse_chord(keys).and_then(|c| Ok((c, parse_when(when)?))) {
                Ok((chord, when)) => bindings.push(Binding {
                    chord,
                    command: command.to_string(),
                    when,
                    source: Some((file.clone(), line)),
                    by: None,
                    user: false,
                }),
                Err(err) => problems.push(format!("{file}:{line}: {err}")),
            }
        }
        Ok((
            Profile {
                name: name.to_string(),
                bindings,
            },
            problems,
        ))
    }

    /// The rows the editor ships for profile NAME (`emacs`, `vscode`): the zoom keys. `None`: no such profile.
    pub fn builtin(name: &str) -> Option<Profile> {
        let (_, text) = BUILTIN.iter().find(|(n, _)| *n == name)?;
        // the texts are compiled in and checked by a test: a row that cannot be read is dropped here
        Profile::parse(name, text.as_bytes()).ok().map(|(p, _)| p)
    }
}

/// The line (1 based) of byte offset AT in TEXT.
fn line_of(text: &str, at: usize) -> u32 {
    let lines = text.as_bytes()[..at.min(text.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count();
    u32::try_from(lines).map_or(u32::MAX, |n| n.saturating_add(1))
}

/// TEXT as a TOML document of FILE, whose `schema` is [`SCHEMA`]. WHAT names the file's kind in the error.
fn read_document(text: &str, file: &str, what: &str) -> villa::Result<toml_edit::Document<String>> {
    let doc = toml_edit::Document::parse(text.to_string()).map_err(|e| {
        let line = e.span().map_or(1, |s| line_of(text, s.start));
        villa::Error::invalid(format!("{what} could not be read."))
            .with_detail(format!("{file}:{line}: {}", e.message()))
    })?;
    match doc.get("schema") {
        Some(item) if item.as_integer() == Some(SCHEMA) => Ok(doc),
        other => {
            let line = other
                .and_then(|i| i.span())
                .map_or(1, |s| line_of(text, s.start));
            Err(villa::Error::invalid(format!("{what} could not be read."))
                .with_detail(format!("{file}:{line}: `schema` must be {SCHEMA}")))
        }
    }
}

/// The profiles of a folder: every `NAME.toml` in it is the profile NAME.
#[derive(Clone, Debug, Default)]
pub struct Profiles {
    profiles: BTreeMap<String, Profile>,
    /// What could not be read, as `file:line: why`.
    pub problems: Vec<String>,
}

impl Profiles {
    pub fn load(b2: &saman::Blocking, dir: &Path) -> villa::Result<Profiles> {
        let mut out = Profiles::default();
        let entries = eitri::fs::read_dir(b2, dir).map_err(villa::Error::from)?;
        let mut files: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .collect();
        files.sort();
        for path in files {
            let Some(name) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                continue;
            };
            match read_file(b2, &path).and_then(|b| Profile::parse(&name, &b)) {
                Ok((p, problems)) => {
                    out.problems.extend(problems);
                    out.profiles.insert(name, p);
                }
                Err(e) => out
                    .problems
                    .push(format!("{name}.toml: {e} {}", e.detail().unwrap_or(""))),
            }
        }
        Ok(out)
    }

    pub fn get(&self, name: &str) -> Option<&Profile> {
        self.profiles.get(name)
    }

    pub fn names(&self) -> Vec<&str> {
        self.profiles.keys().map(String::as_str).collect()
    }
}

/// The overrides of the user's `keys.toml` (`schema = 1` and one `[[override]]` row per command: `command`, `from`, `to`
/// and `when`), and the rows that could not be read. A command named in two rows is a problem naming both lines.
fn parse_user(bytes: &[u8]) -> villa::Result<(Vec<Override>, Vec<String>)> {
    const FILE: &str = "keys.toml";
    let text = String::from_utf8_lossy(bytes).into_owned();
    let doc = read_document(&text, FILE, "The user's keys file")?;
    let mut problems = Vec::new();
    let mut out: Vec<Override> = Vec::new();
    let mut lines: Vec<u32> = Vec::new();
    let rows = doc
        .get("override")
        .and_then(toml_edit::Item::as_array_of_tables);
    for row in rows.into_iter().flat_map(|r| r.iter()) {
        let line = row.span().map_or(1, |s| line_of(&text, s.start));
        let field = |key: &str| row.get(key).and_then(toml_edit::Item::as_str);
        let (Some(command), Some(from), Some(to), Some(when)) =
            (field("command"), field("from"), field("to"), field("when"))
        else {
            problems.push(format!(
                "{FILE}:{line}: an override needs `command`, `from`, `to` and `when`, all text"
            ));
            continue;
        };
        if let Some(at) = out.iter().position(|o| o.command == command) {
            problems.push(format!(
                "{FILE}:{line}: `{command}` is named twice, first at {FILE}:{}",
                lines[at]
            ));
            continue;
        }
        match (
            parse_chord(from),
            if to.is_empty() {
                Ok(None)
            } else {
                parse_chord(to).map(Some)
            },
        ) {
            (Ok(from), Ok(to)) => {
                out.push(Override {
                    command: command.to_string(),
                    from,
                    to,
                    when: when.to_string(),
                });
                lines.push(line);
            }
            (Err(err), _) | (_, Err(err)) => problems.push(format!("{FILE}:{line}: {err}")),
        }
    }
    Ok((out, problems))
}

fn parse_when(when: &str) -> villa::Result<Option<When>> {
    if when.trim().is_empty() {
        Ok(None)
    } else {
        When::parse(when).map(Some)
    }
}

fn read_file(b: &saman::Blocking, path: &Path) -> villa::Result<Vec<u8>> {
    use std::os::fd::AsFd;
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(villa::Error::invalid("A key profile path names no file."));
    };
    let io = |e: eitri::FsError| {
        villa::Error::io(format!(
            "The key profile {} could not be read.",
            path.display()
        ))
        .with_detail(e.to_string())
    };
    let dir = eitri::open_path(b, parent, eitri::Kind::Dir).map_err(io)?;
    eitri::read_regular(b, dir.fd.as_fd(), Path::new(name), 1 << 20).map_err(io)
}

/// The chord typed so far. A prefix that waits longer than the timeout is dropped, so the next key starts afresh.
#[derive(Debug)]
pub struct Session {
    pending: Vec<KeyEvent>,
    last: Duration,
    timeout: Duration,
}

impl Session {
    pub fn new(timeout: Duration) -> Session {
        Session {
            pending: Vec::new(),
            last: Duration::ZERO,
            timeout,
        }
    }

    /// The keys typed so far, for the status line.
    pub fn pending(&self) -> &[KeyEvent] {
        &self.pending
    }

    /// Drop a prefix that has waited out the timeout; true when one was dropped. Call it from a timer, and
    /// before every key (`feed` does).
    pub fn expire(&mut self) -> bool {
        if !self.pending.is_empty() && stund::now().saturating_sub(self.last) >= self.timeout {
            self.pending.clear();
            return true;
        }
        false
    }

    /// One more key. A command or a miss ends the chord; a prefix keeps it.
    pub fn feed(&mut self, keymap: &Keymap, ev: KeyEvent, cx: &KeyContext) -> Resolution {
        self.expire();
        self.pending.push(ev);
        let r = keymap.resolve(&self.pending, cx);
        match r {
            Resolution::Prefix => self.last = stund::now(),
            _ => self.pending.clear(),
        }
        r
    }
}
