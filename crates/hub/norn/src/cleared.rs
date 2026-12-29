//! The one form of a text for a session: `stjorn` asks the deny list about it (`stjorn::cleared`), and `fylgja`'s queue
//! makes a waiting prompt from nothing else. It stands below both.

/// A text that may go to a session, and what it comes from. It is made in one of four ways, so the place that writes a
/// text says what the text is: [`Out::user`], [`Out::fixed`], [`Out::relayed`], and `stjorn::cleared::judged`, which
/// asks the user's deny list about a text of the hub (and alone calls [`Out::with_facts`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Out {
    text: String,
    facts: Option<serde_json::Value>,
}

/// A record's id, a session's id or a number: what may fill a fixed text. A title, a path and a branch name are none: a
/// word with any other sign in it is written as `?`.
#[derive(Clone, Debug)]
pub struct Id(String);

impl Id {
    pub fn record(id: &str) -> Id {
        let plain = !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ":-_#".contains(c));
        Id(if plain { id } else { "?" }.to_owned())
    }

    pub fn number(n: i64) -> Id {
        Id(n.to_string())
    }
}

impl Out {
    /// The words of the user.
    pub fn user(text: String) -> Out {
        Out { text, facts: None }
    }

    /// The hub's own WORDS; each `{}` in them is the next of IDS.
    pub fn fixed(words: &'static str, ids: &[Id]) -> Out {
        let mut ids = ids.iter();
        let mut parts = words.split("{}");
        let mut text = parts.next().unwrap_or_default().to_owned();
        for part in parts {
            text.push_str(ids.next().map_or("?", |i| i.0.as_str()));
            text.push_str(part);
        }
        Out { text, facts: None }
    }

    /// The words TEXT of an agent, or of a job that an agent started.
    pub fn relayed(text: String) -> Out {
        Out { text, facts: None }
    }

    /// TEXT with the FACTS that it comes from, as the queue keeps them: it is asked about them again at the send.
    pub fn with_facts(text: String, facts: serde_json::Value) -> Out {
        Out {
            text,
            facts: Some(facts),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The text and what it comes from, for the queue that keeps both.
    pub fn into_parts(self) -> (String, Option<serde_json::Value>) {
        (self.text, self.facts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fixed_text_takes_ids_and_numbers_only() {
        let out = Out::fixed(
            "task {} card {} of {}",
            &[
                Id::record("task:J#1"),
                Id::number(7),
                Id::record("notes/secret.md"),
            ],
        );
        assert_eq!(out.text(), "task task:J#1 card 7 of ?");
        for word in ["a title", "job/x-1", "secret.md", ""] {
            assert_eq!(Id::record(word).0, "?", "{word}");
        }
    }
}
