//! The turns file of `agents run` (design §3): one session, turns in order.  TOML text is read through `toml_edit`
//! into a JSON value, and typed from there with `deny_unknown_fields` (an unknown key, or a word that is not in a list,
//! is an error that names it).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// A script: the session and the turns that run in it.
#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Script {
    pub profile: Option<String>,
    #[serde(default = "dot")]
    pub cwd: PathBuf,
    pub role: Option<String>,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub session: SessionSetup,
    #[serde(default, rename = "turn")]
    pub turns: Vec<Turn>,
    #[serde(default)]
    pub end: End,
}

fn dot() -> PathBuf {
    PathBuf::from(".")
}

/// How long a turn may take, and what the session may spend.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default = "turn_s")]
    pub turn_s: u64,
    pub usd: Option<f64>,
}

fn turn_s() -> u64 {
    240
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            turn_s: turn_s(),
            usd: None,
        }
    }
}

/// What is set on the session after it starts (`agents/config`).
#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSetup {
    #[serde(default)]
    pub config: BTreeMap<String, String>,
}

/// One answer to a permission request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Answer {
    Allow,
    AllowAlways,
    Reject,
    RejectAlways,
}

/// What a turn must have shown.
#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expect {
    pub tool: Option<String>,
    pub permissions: Option<u32>,
    pub stop: Option<String>,
}

/// One turn.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    pub name: String,
    pub send: Option<String>,
    #[serde(default)]
    pub compact: bool,
    #[serde(default)]
    pub answers: Vec<Answer>,
    pub cancel_after_s: Option<u64>,
    pub wait_after_s: Option<u64>,
    pub expect: Option<Expect>,
}

/// How the run ends.
#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct End {
    #[serde(default)]
    pub close: bool,
}

/// The script in TEXT; its `cwd` is read from BASE (the script's own folder).
pub fn parse(text: &str, base: &Path) -> villa::Result<Script> {
    let bad = |e: String| villa::Error::invalid(format!("the turns file: {e}"));
    let doc: toml_edit::DocumentMut = text.parse().map_err(|e| bad(format!("{e}")))?;
    let mut script: Script =
        serde_json::from_value(json_of_item(doc.as_item())).map_err(|e| bad(e.to_string()))?;
    if script.turns.is_empty() {
        return Err(bad("it has no turn".into()));
    }
    for t in &script.turns {
        if t.send.is_some() == t.compact {
            return Err(bad(format!(
                "turn {:?} needs send or compact, not both and not neither",
                t.name
            )));
        }
    }
    script.cwd = if script.cwd == Path::new(".") {
        base.to_path_buf()
    } else {
        base.join(&script.cwd)
    };
    Ok(script)
}

fn json_of_item(item: &toml_edit::Item) -> serde_json::Value {
    use serde_json::Value;
    match item {
        toml_edit::Item::None => Value::Null,
        toml_edit::Item::Value(v) => json_of_value(v),
        toml_edit::Item::Table(t) => Value::Object(
            t.iter()
                .map(|(k, v)| (k.to_owned(), json_of_item(v)))
                .collect(),
        ),
        toml_edit::Item::ArrayOfTables(a) => Value::Array(
            a.iter()
                .map(|t| {
                    Value::Object(
                        t.iter()
                            .map(|(k, v)| (k.to_owned(), json_of_item(v)))
                            .collect(),
                    )
                })
                .collect(),
        ),
    }
}

fn json_of_value(v: &toml_edit::Value) -> serde_json::Value {
    use serde_json::{Value, json};
    match v {
        toml_edit::Value::String(s) => Value::String(s.value().clone()),
        toml_edit::Value::Integer(i) => json!(*i.value()),
        toml_edit::Value::Float(f) => json!(*f.value()),
        toml_edit::Value::Boolean(b) => json!(*b.value()),
        toml_edit::Value::Datetime(d) => Value::String(d.value().to_string()),
        toml_edit::Value::Array(a) => Value::Array(a.iter().map(json_of_value).collect()),
        toml_edit::Value::InlineTable(t) => Value::Object(
            t.iter()
                .map(|(k, v)| (k.to_owned(), json_of_value(v)))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STANDARD: &str = include_str!("../../../../../test/recordings/turns/standard.toml");
    const MOCK: &str =
        include_str!("../../../../../test/conformance/fixtures/turns/standard-mock.toml");

    // Pattern D (pure): the two shipped scripts parse; the standard one has eight turns and one compaction.
    #[test]
    fn the_standard_script_parses_into_eight_turns_and_a_compaction() {
        let s = parse(STANDARD, Path::new("/scripts")).unwrap();
        assert_eq!(s.turns.len(), 8);
        assert_eq!(s.turns.iter().filter(|t| t.compact).count(), 1);
        assert_eq!(s.turns[3].name, "perm-no");
        assert_eq!(s.turns[3].answers, vec![Answer::Reject]);
        assert_eq!(s.turns[5].cancel_after_s, Some(20));
        assert_eq!(s.turns[6].wait_after_s, Some(45));
        assert_eq!(s.limits.turn_s, 240);
        assert_eq!(s.limits.usd, Some(0.8));
        assert_eq!(s.cwd, Path::new("/scripts"));
        assert_eq!(s.profile.as_deref(), Some("kimi"));
        assert_eq!(
            s.session.config.get("thinking").map(String::as_str),
            Some("off")
        );
        assert!(s.end.close);
        let m = parse(MOCK, Path::new("/scripts")).unwrap();
        assert_eq!(m.turns.len(), 8);
    }

    // Pattern D (pure): a key the format does not know is an error that names it, at any level.
    #[test]
    fn an_unknown_key_is_refused() {
        for text in [
            "wat = 1\n[[turn]]\nname = \"a\"\nsend = \"x\"\n",
            "[[turn]]\nname = \"a\"\nsend = \"x\"\nwat = 1\n",
            "[limits]\nturns = 4\n[[turn]]\nname = \"a\"\nsend = \"x\"\n",
        ] {
            let e = parse(text, Path::new("/s")).unwrap_err();
            assert!(
                e.to_string().contains("wat") || e.to_string().contains("turns"),
                "{e}"
            );
        }
    }

    // Pattern D (pure): an answer is one of the four words.
    #[test]
    fn an_answer_word_not_in_the_list_is_refused() {
        let text = "[[turn]]\nname = \"a\"\nsend = \"x\"\nanswers = [\"maybe\"]\n";
        let e = parse(text, Path::new("/s")).unwrap_err();
        assert!(e.to_string().contains("maybe"), "{e}");
        let ok = "[[turn]]\nname = \"a\"\nsend = \"x\"\nanswers = [\"allow-always\", \"reject-always\"]\n";
        let s = parse(ok, Path::new("/s")).unwrap();
        assert_eq!(
            s.turns[0].answers,
            vec![Answer::AllowAlways, Answer::RejectAlways]
        );
    }

    // Pattern D (pure): a turn sends or compacts, and does not do both.
    #[test]
    fn a_turn_needs_send_or_compact() {
        let neither = "[[turn]]\nname = \"a\"\n";
        let e = parse(neither, Path::new("/s")).unwrap_err();
        assert!(e.to_string().contains("send or compact"), "{e}");
        let both = "[[turn]]\nname = \"a\"\nsend = \"x\"\ncompact = true\n";
        let e = parse(both, Path::new("/s")).unwrap_err();
        assert!(e.to_string().contains("send or compact"), "{e}");
        let none = "profile = \"p\"\n";
        let e = parse(none, Path::new("/s")).unwrap_err();
        assert!(e.to_string().contains("no turn"), "{e}");
    }
}
