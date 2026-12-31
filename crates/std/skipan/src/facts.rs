//! What a setting says about itself to a person: the facts of its row on the settings page. A `[[setting]]` table has them
//! beside its kind and default (`crate::shipped`); the hub's table gives the same ([`crate::Settings::set_facts`]).

use serde_json::Value;

/// The groups of the page, in their order. A setting is in one of them.
pub const GROUPS: [&str; 11] = [
    "Editor",
    "Workbench",
    "Agents",
    "AI",
    "Search",
    "Extensions",
    "Files",
    "Look",
    "Keys",
    "Runners",
    "Storage",
];

/// How far one value of a setting reaches.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reach {
    /// One value for all projects: the user's and the machine's file.
    App,
    /// A project can have a value of its own.
    Project,
}

impl Reach {
    pub fn name(self) -> &'static str {
        match self {
            Reach::App => "app",
            Reach::Project => "project",
        }
    }

    pub fn from_name(name: &str) -> Option<Reach> {
        [Reach::App, Reach::Project]
            .into_iter()
            .find(|r| r.name() == name)
    }
}

/// What the value of a setting looks like: which control its row has.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FactKind {
    Bool,
    Int,
    Float,
    Str,
    List,
    /// A table or a list of tables: the row has a button that opens the file.
    Table,
}

/// The facts of one setting.
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    /// The bold words of the row.
    pub title: String,
    /// One of [`GROUPS`].
    pub group: String,
    /// What the search finds beside the title, the key and the text.
    pub words: String,
    /// The unit of the value in the file (empty: a number with none).
    pub unit: String,
    /// The values that a text may have, each with its words; empty: any text.
    pub choices: Vec<(String, String)>,
    pub reach: Reach,
    pub doc: String,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub kind: FactKind,
}

/// The choices of the field `choices`: a list of `{value, words}` tables.
pub(crate) fn choices(v: Option<&Value>) -> Option<Vec<(String, String)>> {
    let Some(v) = v else {
        return Some(Vec::new());
    };
    v.as_array()?
        .iter()
        .map(|c| {
            let value = c.get("value")?.as_str()?;
            let words = c.get("words")?.as_str()?;
            Some((value.to_owned(), words.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reach_is_read_by_its_name() {
        for r in [Reach::App, Reach::Project] {
            assert_eq!(Reach::from_name(r.name()), Some(r));
        }
        assert_eq!(Reach::from_name("all"), None);
    }
}
