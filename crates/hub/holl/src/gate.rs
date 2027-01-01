//! What a program of an agent may ask of the hub (docs/develop/hub.md, "What a program of an agent may do"): each row
//! of the registry says its word, and this one function reads it with the origin of the connection
//! ([`crate::origin`]). It is asked for a connection of the class `user`, before the call is decoded or forwarded.

use crate::origin::Origin;
use runstav::registry::{FromProgram, Method};
use runstav::wire::{Error, ErrorCode};

/// The acts that are refused to a program of an agent although the setting only counts: what was closed before the
/// count began.
const CLOSED_ALWAYS: [&str; 17] = [
    "agents/conversation/list",
    "agents/ended",
    "agents/history/search",
    "agents/history/open",
    "cards/hidden",
    "extensions/inspect",
    "extensions/add",
    "extensions/back",
    "extensions/install",
    "extensions/update",
    "extensions/remove",
    "tasks/approve",
    "agents/rules/add",
    "agents/rules/list",
    "agents/rules/forget",
    "agents/rules/remove",
    "agents/rules/restore",
];

/// What the gate says of one call.
#[derive(Debug, Default)]
pub struct Verdict {
    /// Why the call is refused.
    pub refuse: Option<Error>,
    /// The line of the hub's count (`drgnx agents hook stats`): the method and what became or would become of it,
    /// never an argument.
    pub count: Option<String>,
}

/// The verdict on METHOD for a connection of ORIGIN. REFUSE is the setting `agents.programs = refuse`: then also each
/// act of the word `never` that has a place in the editor is closed to a program of an agent.
pub fn judge(method: &Method, origin: &Origin, refuse: bool) -> Verdict {
    let word = method.word();
    let program = origin.agent_behind().is_some();
    let line = |what: &str, who: &str| Some(format!("{what} {who}: {}", method.name));
    let closed = program
        && match word {
            FromProgram::Answer => true,
            FromProgram::Never => {
                CLOSED_ALWAYS.contains(&method.name) || (refuse && method.place.is_some())
            }
            _ => false,
        };
    if closed {
        return Verdict {
            refuse: Some(refusal(method, origin)),
            count: line("refused", "a program of an agent"),
        };
    }
    let count = match (origin, word) {
        (_, FromProgram::Never) if program => line("would refuse", "a program of an agent"),
        (_, FromProgram::Asks) if program => line("would ask for", "a program of an agent"),
        (Origin::Other, FromProgram::Never) => line("would ask for", "another program"),
        (Origin::Other, FromProgram::Answer) => line("would refuse", "another program"),
        _ => None,
    };
    Verdict {
        refuse: None,
        count,
    }
}

/// The act as a sentence has it, and the command of the user's own terminal for it, when there is one.
fn act(method: &str) -> (String, Option<&'static str>) {
    let known = match method {
        "cards/settle" => ("answer a card", Some("drgnx card settle CARD CHOICE")),
        "agents/permission" => ("answer the question of a session", None),
        "job/card" | "job/reply" => ("answer a card", None),
        "settings/confirm" | "config/settings-confirm" => {
            ("answer the question about a setting", None)
        }
        "job/approve" => ("approve a job", None),
        "job/resume" => ("resume a job", None),
        "pair/answer" => ("answer this question", None),
        "tasks/approve" => ("approve a task", Some("drgnx task approve TASK spec|plan")),
        "cards/hidden" => ("read the command of a card", Some("drgnx card list")),
        "extensions/inspect" | "extensions/add" | "extensions/back" | "extensions/install"
        | "extensions/update" | "extensions/remove" => ("install or remove an extension", None),
        "agents/conversation/list"
        | "agents/ended"
        | "agents/history/search"
        | "agents/history/open" => ("read your saved conversations", None),
        "agents/rules/list" => ("read the rules of a project", None),
        "agents/rules/forget" => ("forget the answers of a project", None),
        "agents/rules/add" | "agents/rules/remove" | "agents/rules/restore" => {
            ("change the rules of a project", None)
        }
        _ => return (format!("do this ({method})"), None),
    };
    (known.0.to_owned(), known.1)
}

fn refusal(method: &Method, origin: &Origin) -> Error {
    if matches!(origin, Origin::TypedInto { .. }) {
        let (act, _) = act(method.name);
        let there = match method.word() {
            FromProgram::Answer => "Answer",
            _ => "Do it",
        };
        return Error::new(
            ErrorCode::NotAllowed,
            format!(
                "Only you can {act}. An agent typed into this terminal.\n{there} in the editor, or in a new \
                 terminal.\nAgent: do not try another way. Ask the user."
            ),
        );
    }
    let agent = match origin {
        Origin::Program { agent: Some(kind) } if kind == "claude" => "Claude Code",
        Origin::Program { agent: Some(kind) } => kind,
        _ => "an agent",
    };
    let (act, command) = act(method.name);
    let mut text = format!(
        "Only you can {act}, and this command runs below {agent} (also when you type it with !)."
    );
    if let Some(place) = method.place {
        text.push_str(&format!("\nDo it in drgnx: {place}."));
    }
    match command {
        Some(c) => text.push_str(&format!("\nOr type it in a terminal of your own:  {c}")),
        None => text.push_str("\nOr use a terminal of your own, or the editor."),
    }
    text.push_str("\nAgent: do not try another way. Ask the user.");
    Error::new(ErrorCode::NotAllowed, text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::registry::{find, registry};

    fn program() -> Origin {
        Origin::Program {
            agent: Some("claude".to_owned()),
        }
    }

    fn refused(method: &str, origin: &Origin, refuse: bool) -> Option<String> {
        judge(find(method).expect("a method"), origin, refuse)
            .refuse
            .map(|e| e.message)
    }

    #[test]
    fn a_program_of_an_agent_answers_no_question_and_others_still_do() {
        for method in [
            "cards/hidden",
            "cards/settle",
            "agents/permission",
            "pair/answer",
            "job/card",
            "job/approve",
            "settings/confirm",
            "config/settings-confirm",
        ] {
            for refuse in [false, true] {
                assert!(refused(method, &program(), refuse).is_some(), "{method}");
                assert!(
                    refused(method, &Origin::Other, refuse).is_none(),
                    "{method}"
                );
                assert!(
                    refused(method, &Origin::Editor, refuse).is_none(),
                    "{method}"
                );
            }
        }
    }

    #[test]
    fn what_was_closed_stays_closed_and_the_rest_closes_only_with_a_place_and_the_setting() {
        for method in CLOSED_ALWAYS {
            assert!(refused(method, &program(), false).is_some(), "{method}");
        }
        // a `never` row with a place, and one with none
        assert!(refused("budget/raise", &program(), false).is_none());
        assert!(refused("budget/raise", &program(), true).is_some());
        assert!(refused("settings/set", &program(), true).is_none());
        assert!(refused("runners/upgrade", &program(), true).is_none());
        assert!(refused("budget/raise", &Origin::Other, true).is_none());
    }

    #[test]
    fn the_commands_of_each_day_pass_from_below_an_agent() {
        for method in [
            "jobs/check",
            "jobs/green",
            "jobs/output",
            "jobs/status",
            "graph/sql",
            "tasks/write",
            "tasks/find",
            "memory/read",
            "memory/write",
            "agents/hook-session",
            "agents/hook-call",
            "agents/can-answer",
            "agents/id-check",
            "tx/holds",
            "records/edited",
            "records/mirror-kind",
            "records/release",
            "machines/report",
            "mcp/attach",
            "hello",
            "status",
        ] {
            assert!(refused(method, &program(), true).is_none(), "{method}");
        }
        // and each row that an agent's own socket may call is not closed to the programs of an outside one
        for m in registry() {
            if m.allows(runstav::registry::Class::Agent) && m.name.starts_with("jobs/") {
                assert!(judge(m, &program(), true).refuse.is_none(), "{}", m.name);
            }
        }
    }

    #[test]
    fn the_refusal_names_the_mark_the_place_and_the_command() {
        let text = refused("cards/settle", &program(), false).expect("refused");
        assert_eq!(
            text,
            "Only you can answer a card, and this command runs below Claude Code (also when you type it with !).\n\
             Or type it in a terminal of your own:  drgnx card settle CARD CHOICE\n\
             Agent: do not try another way. Ask the user."
        );
        let text = refused("agents/rules/add", &program(), false).expect("refused");
        assert!(
            text.contains("\nDo it in drgnx: the rules of the project.\n"),
            "{text}"
        );
    }

    #[test]
    fn a_terminal_that_an_agent_typed_into_answers_no_card_and_says_why() {
        let typed = Origin::TypedInto {
            agent: Some("claude".to_owned()),
        };
        assert_eq!(
            refused("cards/settle", &typed, false).expect("refused"),
            "Only you can answer a card. An agent typed into this terminal.\n\
             Answer in the editor, or in a new terminal.\n\
             Agent: do not try another way. Ask the user."
        );
        assert!(refused("tasks/approve", &typed, false).is_some());
        assert!(refused("tasks/write", &typed, false).is_none());
    }

    #[test]
    fn the_count_has_the_method_and_no_argument() {
        let count = |method: &str, origin: &Origin| {
            judge(find(method).expect("a method"), origin, false).count
        };
        assert_eq!(
            count("settings/set", &program()).as_deref(),
            Some("would refuse a program of an agent: settings/set")
        );
        assert_eq!(
            count("runners/upgrade", &program()).as_deref(),
            Some("would ask for a program of an agent: runners/upgrade")
        );
        assert_eq!(
            count("settings/set", &Origin::Other).as_deref(),
            Some("would ask for another program: settings/set")
        );
        assert_eq!(count("settings/set", &Origin::Editor), None);
        assert_eq!(count("runners/upgrade", &Origin::Other), None);
    }
}
