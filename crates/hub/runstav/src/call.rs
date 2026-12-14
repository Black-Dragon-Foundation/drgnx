//! The text of a call, in the one form an agent sees: `tool op=NAME args={…}` for a tool of ops, the tool's name alone for a
//! tool without ops. The surface writes it ([`call_text`], for hook texts, refusals and the guide) and the conformance
//! mock reads it ([`parse`], for a script line): one grammar, one place.

/// How an agent writes the call TOOL OP: `work op=plan_write`; no op: the tool's name.
pub fn call_text(tool: &str, op: &str) -> String {
    if op.is_empty() {
        tool.to_owned()
    } else {
        format!("{tool} op={op}")
    }
}

/// A call as its text says it.
#[derive(Debug, PartialEq, Eq)]
pub struct Call<'a> {
    pub tool: &'a str,
    /// The op, when the text names one.
    pub op: Option<&'a str>,
    /// The arguments' JSON text (after `args=`), when the text has one.
    pub args: Option<&'a str>,
}

fn word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// The call TEXT says: `TOOL`, `TOOL op=OP`, `TOOL args=JSON` or `TOOL op=OP args=JSON`; none for anything else.
pub fn parse(text: &str) -> Option<Call<'_>> {
    let text = text.trim();
    let end = text.find(|c: char| !word(c)).unwrap_or(text.len());
    let (tool, mut rest) = text.split_at(end);
    if tool.is_empty() {
        return None;
    }
    rest = rest.trim_start();
    let mut op = None;
    if let Some(after) = rest.strip_prefix("op=") {
        let end = after.find(|c: char| !word(c)).unwrap_or(after.len());
        if end == 0 {
            return None;
        }
        op = Some(&after[..end]);
        rest = after[end..].trim_start();
    }
    let args = match rest.strip_prefix("args=") {
        Some(json) => Some(json),
        None if rest.is_empty() => None,
        None => return None,
    };
    Some(Call { tool, op, args })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_a_surface_writes_is_the_text_a_script_reads() {
        for (tool, op) in [("work", "decide"), ("job_start", ""), ("code", "search")] {
            let text = call_text(tool, op);
            let call = parse(&text).unwrap();
            assert_eq!(call.tool, tool);
            assert_eq!(call.op, (!op.is_empty()).then_some(op));
            assert_eq!(call.args, None);
        }
    }

    #[test]
    fn the_arguments_are_the_rest_of_the_text() {
        let c = parse("work op=decide args={\"kind\": \"build\", \"reason\": \"a b\"}").unwrap();
        assert_eq!(c.tool, "work");
        assert_eq!(c.op, Some("decide"));
        assert_eq!(c.args, Some("{\"kind\": \"build\", \"reason\": \"a b\"}"));
        let c = parse("job_start args={\"argv\": []}").unwrap();
        assert_eq!((c.tool, c.op), ("job_start", None));
        assert_eq!(c.args, Some("{\"argv\": []}"));
    }

    #[test]
    fn a_text_that_is_not_a_call_is_none() {
        for bad in [
            "",
            "work!decide {}",
            "work op= args={}",
            "work {}",
            "work op=x y",
        ] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
    }
}
