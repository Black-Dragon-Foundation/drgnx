//! Generates the `Token` enum from `themes/tokens.toml`: the file is the table, the enum cannot drift from it.

#[path = "src/table.rs"]
mod table;

use std::os::fd::AsFd;
use std::path::Path;

fn pascal(name: &str) -> String {
    name.split('-')
        .map(|p| {
            let mut cs = p.chars();
            cs.next()
                .map(|c| c.to_ascii_uppercase().to_string() + cs.as_str())
                .unwrap_or_default()
        })
        .collect()
}

fn main() -> villa::Result<()> {
    saman::entry(generate)?
}

fn generate(b: &saman::Blocking) -> villa::Result<()> {
    annall::cli_out("cargo::rerun-if-changed=themes/tokens.toml")?;
    annall::cli_out("cargo::rerun-if-changed=src/table.rs")?;
    let root = stig::var("CARGO_MANIFEST_DIR")
        .ok_or_else(|| villa::Error::internal("The build has no CARGO_MANIFEST_DIR."))?;
    let themes = Path::new(&root).join("themes");
    let path = themes.join("tokens.toml");
    let dir = eitri::open_path(b, &themes, eitri::Kind::Dir).map_err(|e| {
        villa::Error::io("The themes folder could not be opened.").with_detail(format!("{e:?}"))
    })?;
    let bytes =
        eitri::read_regular(b, dir.fd.as_fd(), Path::new("tokens.toml"), 1 << 20).map_err(|e| {
            villa::Error::io(format!("{} could not be read.", path.display()))
                .with_detail(format!("{e:?}"))
        })?;
    let rows = table::parse_tokens(&String::from_utf8_lossy(&bytes))?;
    let mut variants = String::new();
    let mut all = String::new();
    let mut names = String::new();
    let mut kinds = String::new();
    let mut docs = String::new();
    for table::TokenRow { name, kind, doc } in &rows {
        // parse_tokens refused every other kind
        let kind = if kind == "colour" {
            "Kind::Colour"
        } else {
            "Kind::Metric"
        };
        let v = pascal(name);
        variants += &format!("    /// {doc}\n    {v},\n");
        all += &format!("        Token::{v},\n");
        names += &format!("            Token::{v} => {name:?},\n");
        kinds += &format!("            Token::{v} => {kind},\n");
        docs += &format!("            Token::{v} => {doc:?},\n");
    }
    let out = format!(
        "/// A token of the kit: a colour or a metric a theme gives a value (generated from `themes/tokens.toml`).\n\
         #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]\n\
         pub enum Token {{\n{variants}}}\n\n\
         impl Token {{\n\
         \x20   /// Every token, in the table's order.\n\
         \x20   pub const ALL: &'static [Token] = &[\n{all}    ];\n\n\
         \x20   /// The name a theme file gives it.\n\
         \x20   pub const fn name(self) -> &'static str {{\n        match self {{\n{names}        }}\n    }}\n\n\
         \x20   pub const fn kind(self) -> Kind {{\n        match self {{\n{kinds}        }}\n    }}\n\n\
         \x20   pub const fn doc(self) -> &'static str {{\n        match self {{\n{docs}        }}\n    }}\n}}\n"
    );
    let dir =
        stig::var("OUT_DIR").ok_or_else(|| villa::Error::internal("The build has no OUT_DIR."))?;
    eitri::replace_file(b, &Path::new(&dir).join("tokens.rs"), out.as_bytes()).map_err(|e| {
        villa::Error::io("The token table could not be written.").with_detail(format!("{e:?}"))
    })?;
    Ok(())
}
