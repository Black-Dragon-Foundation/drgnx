//! The name, number and sign of a session's row in the Agents panel (docs/develop/agents-panel.md): "Claude",
//! "Claude 2".  Chosen once, in the write that makes the row, among the rows of its project that are in the list.
//!
//! test-pattern: pure functions over every label of a project.

use hattr::profiles::{AgentProfile, Provider};
use serde::{Deserialize, Serialize};

/// What a row keeps of its name.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Label {
    /// Whose program it is ("Claude", "opencode", or the profile's name).
    pub base: String,
    pub number: u32,
    /// One or two letters.
    pub sign: String,
}

impl Label {
    /// "Claude", "Claude 2".
    pub fn name(&self) -> String {
        match self.number {
            0 | 1 => self.base.clone(),
            n => format!("{} {n}", self.base),
        }
    }
}

/// The signs that a known program keeps for itself.
const SIGNS: [(&str, &str); 5] = [
    ("Claude", "C"),
    ("Codex", "X"),
    ("Antigravity", "A"),
    ("opencode", "O"),
    ("Kimi", "K"),
];

/// Whose program PROFILE starts.
pub fn base_of(profile: &AgentProfile) -> String {
    let word = match profile.provider() {
        Some(Provider::Claude) => "Claude",
        Some(Provider::Codex) => "Codex",
        Some(Provider::Kimi) => "Kimi",
        Some(Provider::DeepSeek) => "DeepSeek",
        Some(Provider::Agy) => "Antigravity",
        None if profile.extension.is_none()
            && profile.command.iter().any(|a| {
                std::path::Path::new(a)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.contains("opencode"))
            }) =>
        {
            "opencode"
        }
        None => &profile.name,
    };
    word.to_owned()
}

/// The word of an outside agent's KIND (`claude`, `codex`, …).
pub fn base_of_kind(kind: &str) -> String {
    match kind {
        "claude" => "Claude",
        "codex" => "Codex",
        "kimi" => "Kimi",
        "deepseek" => "DeepSeek",
        "agy" | "antigravity" => "Antigravity",
        other => other,
    }
    .to_owned()
}

/// The sign of BASE, when OTHERS are in the list: a known program's own, else its first letter, and two letters when
/// another program has that letter.
pub fn sign_of(base: &str, others: &[Label]) -> String {
    if let Some(kept) = others.iter().find(|l| l.base == base) {
        return kept.sign.clone();
    }
    if let Some((_, sign)) = SIGNS.iter().find(|(b, _)| *b == base) {
        return (*sign).to_owned();
    }
    let mut chars = base.chars().filter(|c| c.is_alphanumeric());
    let first: String = chars
        .next()
        .map_or_else(|| "?".into(), |c| c.to_uppercase().collect());
    let taken =
        |sign: &str| SIGNS.iter().any(|(_, s)| *s == sign) || others.iter().any(|l| l.sign == sign);
    if !taken(&first) {
        return first;
    }
    for second in chars {
        let two = format!("{first}{}", second.to_lowercase());
        if !taken(&two) {
            return two;
        }
    }
    first
}

/// The label of a new row of BASE, when OTHERS are in the list: the lowest number that no row of BASE has.
pub fn label(base: &str, others: &[Label]) -> Label {
    let number = (1..)
        .find(|n| !others.iter().any(|l| l.base == base && l.number == *n))
        .unwrap_or(1);
    Label {
        base: base.to_owned(),
        number,
        sign: sign_of(base, others),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(bases: &[&str]) -> Vec<Label> {
        let mut all = Vec::new();
        for base in bases {
            let next = label(base, &all);
            all.push(next);
        }
        all
    }

    #[test]
    fn a_name_is_not_given_again_while_its_row_is_in_the_list() {
        let mut all = labels(&["Claude", "Claude", "Claude"]);
        let names: Vec<String> = all.iter().map(Label::name).collect();
        assert_eq!(names, ["Claude", "Claude 2", "Claude 3"]);
        // the second row left the list: its number is free, the others keep theirs
        all.remove(1);
        assert_eq!(label("Claude", &all).name(), "Claude 2");
        assert!(all.iter().all(|l| l.name() != "Claude 2"));
    }

    #[test]
    fn two_agents_with_one_first_letter_have_two_signs() {
        let all = labels(&["Claude", "cody", "cursor", "Codex", "DeepSeek"]);
        let signs: Vec<&str> = all.iter().map(|l| l.sign.as_str()).collect();
        assert_eq!(signs, ["C", "Co", "Cu", "X", "D"]);
        // one program has one sign
        assert_eq!(label("cody", &all).sign, "Co");
    }
}
