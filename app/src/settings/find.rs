//! The search of the settings page and its `@` filters, over the rows of `settings/list`. No window and no hub: the page
//! asks here which rows show (docs/develop/settings.md, "The page").
//! test-pattern: pure (memory).

use runstav::methods::settings::{Listed, ListedLayer};
use serde_json::Value;

/// The level of the shipped value in a row's layers.
const SHIPPED: &str = "default";

/// What the search field asks for.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Query {
    /// Words, each of which a row must have (lower case).
    words: Vec<String>,
    /// Only settings that some level changed.
    modified: bool,
    /// Only settings that the place of the page sets and that another level wins over.
    overridden: bool,
    /// Only settings whose value comes from this level.
    source: Option<String>,
}

impl Query {
    pub fn of(text: &str) -> Query {
        let mut q = Query::default();
        for word in text.split_whitespace().map(str::to_lowercase) {
            if word == "@modified" {
                q.modified = true;
            } else if word == "@overridden" {
                q.overridden = true;
            } else if let Some(level) = word.strip_prefix("@source:") {
                q.source = Some(level.to_owned());
            } else {
                q.words.push(word);
            }
        }
        q
    }

    pub fn is_empty(&self) -> bool {
        *self == Query::default()
    }

    /// Whether ROW shows on a page whose place is PLACE (`user`, `machine`, `project-local` or `project`).
    pub fn shows(&self, row: &Listed, place: &str) -> bool {
        let changed = |l: &&ListedLayer| l.level != SHIPPED;
        if self.modified && !row.layers.iter().any(|l| changed(&l)) {
            return false;
        }
        let wins = row.layers.first().map(|l| l.level.as_str());
        if self.overridden {
            let here = row.layers.iter().any(|l| l.level == place);
            if !here || wins == Some(place) {
                return false;
            }
        }
        if self.source.as_deref().is_some_and(|s| wins != Some(s)) {
            return false;
        }
        let text = text_of(row);
        self.words.iter().all(|w| text.contains(w.as_str()))
    }
}

/// All that a word of a search can be in, lower case.
fn text_of(row: &Listed) -> String {
    let value = match &row.value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    [row.title.as_str(), &row.key, &row.words, &row.doc, &value]
        .join("\n")
        .to_lowercase()
}

/// The title of ROWS that is nearest to TEXT, to offer when nothing matches; none when each one is far from it.
pub fn nearest<'r>(rows: &'r [Listed], text: &str) -> Option<&'r str> {
    let asked: Vec<char> = text.to_lowercase().chars().collect();
    let far = |title: &str| {
        let words = title.to_lowercase();
        let whole = distance(&asked, &words.chars().collect::<Vec<_>>());
        let part = words
            .split_whitespace()
            .map(|w| distance(&asked, &w.chars().collect::<Vec<_>>()))
            .min();
        part.map_or(whole, |p| p.min(whole))
    };
    let found = rows
        .iter()
        .map(|r| (far(&r.title), r.title.as_str()))
        .min_by_key(|f| f.0)?;
    // a third of the letters may be wrong
    (found.0 <= asked.len() / 3).then_some(found.1)
}

/// The changes of one letter that make A into B.
fn distance(a: &[char], b: &[char]) -> usize {
    let mut line: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut before = line[0];
        line[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let here = line[j + 1];
            line[j + 1] = (before + usize::from(x != y))
                .min(here + 1)
                .min(line[j] + 1);
            before = here;
        }
    }
    line[b.len()]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn row(key: &str, title: &str, value: Value, levels: &[&str]) -> Listed {
        let layers: Vec<_> = levels
            .iter()
            .map(|l| json!({ "level": l, "value": value }))
            .collect();
        serde_json::from_value(json!({
            "key": key, "title": title, "group": "Editor", "words": "indent width", "unit": "", "choices": [],
            "reach": "project", "kind": "int", "doc": "How wide a tab is.", "value": value, "layers": layers,
            "cannot": [],
        }))
        .unwrap()
    }

    #[test]
    fn a_search_finds_title_key_word_doc_and_value() {
        let tab = row("editor.tab-size", "Tab size", json!(8), &["default"]);
        for found in ["tab size", "editor.tab", "indent", "wide", "8", "TAB"] {
            assert!(Query::of(found).shows(&tab, "user"), "{found}");
        }
        assert!(!Query::of("tab colour").shows(&tab, "user"));
    }

    #[test]
    fn the_filters_modified_overridden_and_source() {
        let shipped = row("a", "A", json!(1), &["default"]);
        let mine = row("b", "B", json!(2), &["user", "default"]);
        let lost = row("c", "C", json!(3), &["project", "user", "default"]);
        let shows = |text: &str, place: &str| {
            [&shipped, &mine, &lost].map(|r| Query::of(text).shows(r, place))
        };
        assert_eq!(shows("@modified", "user"), [false, true, true]);
        assert_eq!(shows("@overridden", "user"), [false, false, true]);
        assert_eq!(shows("@overridden", "project"), [false, false, false]);
        assert_eq!(shows("@source:user", "user"), [false, true, false]);
        assert_eq!(shows("@source:default", "user"), [true, false, false]);
        assert!(Query::of("  ").is_empty());
    }

    #[test]
    fn no_match_offers_the_nearest_title() {
        let rows = [
            row("editor.tab-size", "Tab size", json!(4), &["default"]),
            row(
                "editor.line-numbers",
                "Line numbers",
                json!(true),
                &["default"],
            ),
        ];
        assert_eq!(nearest(&rows, "numbres"), Some("Line numbers"));
        assert_eq!(nearest(&rows, "tab sise"), Some("Tab size"));
        assert_eq!(nearest(&rows, "colour"), None);
    }
}
