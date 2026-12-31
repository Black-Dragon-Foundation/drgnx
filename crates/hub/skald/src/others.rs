//! Extensions of other people that the signed list only announces (docs/develop/packs.md, "Announced extensions").
//! A row gives no trust: it is never one of [`crate::list::List::rows`], so nothing that asks whether an extension,
//! a hash, a commit or a file ending is in our list sees it. A bad row is left out with a word in the log; it never
//! stops the list.

use crate::card::{MAX_NAME, MAX_SUMMARY, plain};
use crate::list::{Row, plain_id};
use std::collections::BTreeSet;

/// The most rows that are read.
const MAX_OTHERS: usize = 1000;
/// The longest address.
const MAX_ADDRESS: usize = 300;

/// What the list says of one extension of another person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Other {
    pub id: String,
    pub name: String,
    /// One line of words.
    pub summary: String,
    pub address: String,
    /// The kinds of its parts ([`crate::card::KINDS`]), as its author says them: nothing checked them.
    pub kinds: Vec<String>,
}

/// Why ADDRESS is not the form that is fetched and shown: https, plain ASCII (letters that look like others are
/// refused), at most 300.
pub fn address(address: &str) -> villa::Result<()> {
    if address.len() > MAX_ADDRESS || !address.bytes().all(|c| c.is_ascii_graphic()) {
        return Err(villa::Error::invalid(
            "the address holds a character that an address cannot hold, or it is too long",
        ));
    }
    crate::fetch::https_host(address)?;
    Ok(())
}

/// Whether two addresses name one repository.
pub fn same_address(a: &str, b: &str) -> bool {
    let bare = |a: &str| {
        let a = a.trim_end_matches('/').to_ascii_lowercase();
        a.strip_suffix(".git").map_or(a.clone(), str::to_owned)
    };
    bare(a) == bare(b)
}

/// WORD as a person reads it: a copy of a name with other case, spaces or letters that look alike folds to the same.
/// etc/extensions-repos.sh folds the same way when the list is made.
fn folded(word: &str) -> String {
    let letters: String = word
        .chars()
        .filter(|c| !" -_.".contains(*c))
        .map(|c| match c.to_ascii_lowercase() {
            '0' => 'o',
            '1' | 'i' => 'l',
            '5' => 's',
            c => c,
        })
        .collect();
    letters.replace("rn", "m").replace("vv", "w")
}

/// The row SAID, or why it is not one.
fn one(said: &toml::Value) -> villa::Result<Other> {
    let text = |key: &str| {
        said.get(key)
            .and_then(toml::Value::as_str)
            .filter(|t| !t.is_empty() && t.trim() == *t)
            .map(str::to_owned)
            .ok_or_else(|| villa::Error::invalid(format!("no text {key}")))
    };
    let other = Other {
        id: text("id")?,
        name: text("name")?,
        summary: text("summary")?,
        address: text("address")?,
        kinds: crate::card::known(
            said.get("kinds")
                .and_then(toml::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(toml::Value::as_str),
        ),
    };
    if !plain_id(&other.id) {
        return Err(villa::Error::invalid("the id is not a plain name"));
    }
    plain("the name", &other.name, MAX_NAME)?;
    // a name in letters of another alphabet could read like one of ours
    if !other.name.is_ascii() {
        return Err(villa::Error::invalid("the name is not plain ASCII"));
    }
    plain("the summary", &other.summary, MAX_SUMMARY)?;
    address(&other.address)?;
    Ok(other)
}

/// The announced rows SAID of a list whose own rows are OURS.
pub(crate) fn read(said: Option<&toml::Value>, ours: &[Row]) -> Vec<Other> {
    let Some(said) = said else {
        return Vec::new();
    };
    let Some(said) = said.as_array() else {
        tracing::warn!("the list of extensions: `other` is not a list of rows");
        return Vec::new();
    };
    let names: BTreeSet<String> = ours
        .iter()
        .flat_map(|r| [r.id.as_str(), r.name.as_str()])
        .chain(crate::reserved::PACKS.iter().copied())
        .map(folded)
        .filter(|w| !w.is_empty())
        .collect();
    let reads_like_ours = |word: &str| {
        let word = folded(word);
        names.contains(&word) || word.contains("drgnx")
    };
    let mut out: Vec<Other> = Vec::new();
    for (at, row) in said.iter().take(MAX_OTHERS).enumerate() {
        let why = match one(row) {
            Err(e) => e.message().to_owned(),
            Ok(o) if reads_like_ours(&o.id) || reads_like_ours(&o.name) => {
                "its id or name reads like one of ours".to_owned()
            }
            Ok(o) if ours.iter().any(|r| same_address(&r.address, &o.address)) => {
                "its address is one of ours".to_owned()
            }
            Ok(o)
                if out
                    .iter()
                    .any(|h| h.id == o.id || same_address(&h.address, &o.address)) =>
            {
                "its id or address stands twice".to_owned()
            }
            Ok(o) => {
                out.push(o);
                continue;
            }
        };
        tracing::warn!(
            "the list of extensions: announced row {} is left out: {why}",
            at + 1
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::list;

    const OURS: &str = "schema = 1\nnumber = 1\ndate = \"2026-12-31\"\n[[extension]]\nid = \"made-up\"\n\
                        name = \"Made Up\"\naddress = \"https://example.org/ours\"\nendings = [\"mu\"]\n";

    fn other(id: &str, name: &str, address: &str) -> String {
        format!(
            "[[other]]\nid = \"{id}\"\nname = \"{name}\"\nsummary = \"Words.\"\n\
             address = \"{address}\"\nkinds = [\"colours\", \"later\"]\n"
        )
    }

    /// Catches: an announced row that counts as a row of ours, or that stops the list.
    #[test]
    fn an_announced_row_is_never_a_row_of_ours() {
        let text = format!(
            "{OURS}{}",
            other("their", "Their", "https://example.org/their")
        );
        let plain = list::read(OURS.as_bytes()).unwrap();
        let got = list::read(text.as_bytes()).unwrap();
        assert_eq!(got.rows, plain.rows);
        assert_eq!(got.others.len(), 1);
        assert_eq!(got.others[0].kinds, ["colours"]);
    }

    /// Catches: a row that takes a name of ours, or reads like one, and a bad row that takes the others with it.
    #[test]
    fn a_row_that_reads_like_ours_or_is_bad_is_left_out_alone() {
        let at = "https://example.org/x";
        let long = "n".repeat(81);
        for bad in [
            other("made-up", "X", at),
            other("x", "MADE_UP", at),
            other("x", "Rnade Up", at),
            other("x", "Pyth0n", at),
            other("x", "Ru5t", at),
            other("drgnx-x", "X", at),
            other("x", "X by drgnx", at),
            other("x", "X", "https://example.org/ours.git"),
            other("x", "X", "http://example.org/x"),
            other("x", "X", "https://ex\u{0430}mple.org/x"),
            other("x", "X\u{202e}", at),
            other("x", "X\u{0435}", at),
            other("x", &long, at),
            other("../x", "X", at),
            other("x", "X", at).replace("Words.", "two\\nlines"),
            other("x", "X", at).replace("summary = \"Words.\"\n", ""),
            other("good", "Another", at),
            other("another", "Another", "https://example.org/good/"),
        ] {
            let text = format!(
                "{OURS}{}{bad}",
                other("good", "Good", "https://example.org/good")
            );
            let got = list::read(text.as_bytes()).unwrap().others;
            let ids: Vec<&str> = got.iter().map(|o| o.id.as_str()).collect();
            assert_eq!(ids, ["good"], "{bad}");
        }
    }
}
