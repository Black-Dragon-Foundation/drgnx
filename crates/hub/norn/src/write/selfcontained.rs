//! The self-contained rule for a written memory, finding or candidate (work tracking §5.12, after MeMo's write step): a
//! body that leans on context outside itself is refused with the phrase named, so the agent writes it again. The same
//! check runs on candidates.

/// Why a body is not self-contained.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotSelfContained {
    /// The body points at something outside itself; the phrase it uses.
    LeansOn(String),
    /// The body is too short to name a subject.
    NoSubject,
}

impl std::fmt::Display for NotSelfContained {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotSelfContained::LeansOn(p) => write!(
                f,
                "the text leans on outside context (\"{p}\"): write it so it stands alone, naming the subject"
            ),
            NotSelfContained::NoSubject => f.write_str(
                "the text names no subject: write at least a full sentence that says what it is about",
            ),
        }
    }
}

/// Phrases that point outside the text.
const PHRASES: &[&str] = &[
    "as noted above",
    "as mentioned above",
    "as discussed above",
    "as stated above",
    "as above",
    "see above",
    "the above",
    "as we discussed",
    "as discussed",
    "as before",
    "as you said",
    "in this conversation",
    "earlier in this session",
    "the fix",
    "the bug",
    "the previous one",
];

/// Words that, as the first word, have nothing before them to refer to.
const BARE_FIRST: &[&str] = &[
    "this", "that", "it", "these", "those", "they", "here", "there",
];

/// The earliest outside-context phrase in BODY, a bare pronoun first word, or a body with no subject.
pub fn self_contained(body: &str) -> Result<(), NotSelfContained> {
    let lower = body.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric() && c != '`' && c != '_' && c != '-')
        .filter(|w| !w.is_empty())
        .collect();
    if words.len() < 4 {
        return Err(NotSelfContained::NoSubject);
    }
    let first = PHRASES
        .iter()
        .filter_map(|p| lower.find(p).map(|at| (at, *p)))
        .min();
    if let Some((_, p)) = first {
        return Err(NotSelfContained::LeansOn(p.to_owned()));
    }
    if let Some(w) = words.first()
        && BARE_FIRST.contains(w)
    {
        return Err(NotSelfContained::LeansOn((*w).to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_earliest_outside_phrase_is_named() {
        assert_eq!(
            self_contained("As noted above, this fixes it"),
            Err(NotSelfContained::LeansOn("as noted above".into()))
        );
        assert_eq!(
            self_contained("Hrafn embeds at query time, and the fix is in minni"),
            Err(NotSelfContained::LeansOn("the fix".into()))
        );
    }

    #[test]
    fn a_text_that_stands_alone_passes() {
        assert_eq!(
            self_contained("Hrafn embeds the newer edits at query time, so recall is never stale."),
            Ok(())
        );
    }

    #[test]
    fn a_bare_pronoun_first_or_a_tiny_body_is_refused() {
        assert_eq!(
            self_contained("This breaks when the hub restarts twice."),
            Err(NotSelfContained::LeansOn("this".into()))
        );
        assert_eq!(self_contained("ok"), Err(NotSelfContained::NoSubject));
    }
}
