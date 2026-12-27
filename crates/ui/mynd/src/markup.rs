//! Show markup (spec 9.9): which source draws a block, and the Luau stub that overrides a Rust presentation.
//!
//! The source of a block is the Luau module that defines it: the document of its instance, or, inside a `show`, the
//! presentation of the shown object's type. A document or a type with no Luau module is Rust code: its look changes
//! with a rebuild, or with a Luau override of the type ([`Documents::override_stub`]).

use std::path::{Path, PathBuf};

use crate::block::{BlockId, Kind};
use crate::host::Documents;
use crate::lua::Lua;

/// What a source is of.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Subject {
    /// A document, by its name.
    Document(String),
    /// A model type's presentation, by the type's name.
    Type(String),
}

/// Where the markup of a block is.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Markup {
    /// A Luau module: the file the user may edit, or a part the program ships inside itself (it names no file).
    Luau { module: PathBuf, subject: Subject },
    /// Rust code: the look changes with a rebuild; a type may be overridden in Luau.
    Rust { subject: Subject },
}

impl Markup {
    /// The type the Luau override stub can be made for, when the markup is Rust code of a presentation.
    pub fn overridable(&self) -> Option<&str> {
        match self {
            Markup::Rust {
                subject: Subject::Type(t),
            } => Some(t),
            _ => None,
        }
    }
}

impl Documents {
    /// Where block B's markup is: the Luau module among LUAS (the first one that has it wins, so list the user's state
    /// before the shipped one) or Rust code. `None` when B is gone.
    pub fn markup_of(&self, b: BlockId, luas: &[&Lua]) -> Option<Markup> {
        let mut at = Some(b);
        while let Some(x) = at {
            let n = self.tree.get(x)?;
            if let Kind::Show { obj, .. } = &n.kind {
                return Some(self.markup_of_type(obj.ty(), luas));
            }
            at = n.parent;
        }
        Some(self.markup_of_document(&self.doc_of(b), luas))
    }

    /// Where document NAME's markup is.
    pub fn markup_of_document(&self, name: &str, luas: &[&Lua]) -> Markup {
        let subject = Subject::Document(name.to_string());
        match luas.iter().find_map(|l| l.module_of_document(name)) {
            Some(m) => Markup::Luau {
                module: m.to_path_buf(),
                subject,
            },
            None => Markup::Rust { subject },
        }
    }

    /// Where the markup of type TY's presentation is.
    pub fn markup_of_type(&self, ty: &str, luas: &[&Lua]) -> Markup {
        let subject = Subject::Type(ty.to_string());
        match luas.iter().find_map(|l| l.module_of_type(ty)) {
            Some(m) => Markup::Luau {
                module: m.to_path_buf(),
                subject,
            },
            None => Markup::Rust { subject },
        }
    }

    /// The Luau module that overrides type TY's look, as a stub: it keeps the type's default command and menu and shows
    /// the type's text fields in a column. Saved as a module and loaded, it replaces the Rust presentation (a Luau
    /// `ui.present` wins while its module is loaded). The type must be exposed (`Documents::expose`).
    pub fn override_stub(&self, ty: &str) -> villa::Result<String> {
        let t = self.types.borrow().get(ty).ok_or_else(|| {
            villa::Error::not_found(format!("The type `{ty}` is not exposed to Luau."))
        })?;
        let schema = (t.schema)();
        let (default, menu) = match self.pres.by_type.get(t.name) {
            Some(p) => (p.default.clone(), p.menu.clone()),
            None => (None, Vec::new()),
        };
        let mut s = format!(
            "-- The look of {ty}, as an override. Edit and save: the editor loads it at once.\n\
             -- Remove this file to go back to the look the editor ships.\n\
             local ui = require \"drgnx.ui\"\n\n\
             ui.present({}, function(ui, it)\n  ui.column(function(ui)\n",
            lua_str(t.name)
        );
        let texts: Vec<&str> = schema
            .fields
            .iter()
            .filter(|f| textual(f.ty))
            .map(|f| f.name)
            .collect();
        if texts.is_empty() {
            s.push_str(&format!("    ui.label({})\n", lua_str(t.name)));
        }
        for (i, f) in texts.iter().enumerate() {
            let style = if i == 0 {
                ""
            } else {
                ", { style = \"muted\" }"
            };
            s.push_str(&format!(
                "    ui.text(function() return it.{f} end{style})\n"
            ));
        }
        s.push_str("  end)\nend");
        let mut opts = Vec::new();
        if let Some(d) = &default {
            opts.push(format!("default = {}", lua_str(&d.0)));
        }
        for c in menu.iter().filter(|c| Some(*c) != default.as_ref()) {
            opts.push(lua_str(&c.0));
        }
        if !opts.is_empty() {
            s.push_str(&format!(", {{ {} }}", opts.join(", ")));
        }
        s.push_str(")\n");
        Ok(s)
    }
}

/// Where the stub of type TY is written: `<DIR>/<TY lower case>.luau`.
pub fn override_file(dir: &Path, ty: &str) -> PathBuf {
    dir.join(format!("{}.luau", ty.to_lowercase()))
}

/// Whether a field of Rust type TY reads as text in Luau (a string, a path, a number or a flag).
fn textual(ty: &str) -> bool {
    let ty: String = ty.chars().filter(|c| !c.is_whitespace()).collect();
    matches!(
        ty.as_str(),
        "String"
            | "Arc<str>"
            | "&'staticstr"
            | "PathBuf"
            | "bool"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "isize"
            | "f32"
            | "f64"
    )
}

/// S as a Luau string literal (ids and type names are plain, but a quote or a backslash must not break the file).
fn lua_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
