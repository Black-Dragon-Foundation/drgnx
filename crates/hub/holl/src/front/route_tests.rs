//! Every method that the front hands on has an arm where it goes.
//! test-pattern: pure (memory); it reads the sources of the front and its handlers.

use super::*;

/// The `Params` variants `Front::line` (in FRONT, its source) hands to the handler it calls as CALL: the
/// `p @ (Params::A(_) | …)` group whose arm calls it.
fn routed<'a>(front: &'a str, call: &str) -> Vec<&'a str> {
    let at = front
        .find(call)
        .unwrap_or_else(|| panic!("front.rs calls no {call}"));
    let group = front[..at]
        .rfind("p @ (")
        .unwrap_or_else(|| panic!("no group before {call}"));
    variants(&front[group..at])
}

/// Each `Params::NAME` TEXT names, in order.
fn variants(text: &str) -> Vec<&str> {
    text.match_indices("Params::")
        .map(|(i, m)| {
            let rest = &text[i + m.len()..];
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric())
                .unwrap_or(rest.len());
            &rest[..end]
        })
        .collect()
}

/// The variants of ROUTED that the `serve` in HANDLER (a module's source) has no arm for: they would reach no
/// handler at run time.
fn unarmed<'a>(routed: &[&'a str], handler: &str) -> Vec<&'a str> {
    let start = handler
        .find("pub(crate) async fn serve_for(")
        .or_else(|| handler.find("pub async fn serve("))
        .expect("the module has its serve");
    let body = &handler[start..];
    let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
    routed
        .iter()
        .copied()
        .filter(|v| !body.contains(&format!("Params::{v}(")))
        .collect()
}

#[test]
fn every_method_the_front_hands_on_has_an_arm_where_it_goes() {
    let front = include_str!("../front.rs");
    let (front, _) = front
        .split_once("#[cfg(test)]\npub(super) mod tests")
        .expect("front.rs has its tests");
    let handlers = [
        (
            "crate::agent_core::serve_for(",
            include_str!("../agent_core.rs"),
        ),
        (
            // the graph store's call is in `front/graph_call.rs`
            "self.graph_call(",
            include_str!("../../../stjorn/src/graph.rs"),
        ),
        ("coord::serve(&self.writer", include_str!("../coord.rs")),
    ];
    let mut all = Vec::new();
    for (call, src) in handlers {
        let routed = routed(front, call);
        assert!(routed.len() > 3, "{call}: {routed:?}");
        assert_eq!(unarmed(&routed, src), Vec::<&str>::new(), "{call}");
        all.extend(routed);
    }
    // every method of the registry decodes to a variant `line` names (its match is exhaustive: the compiler
    // checks the rest)
    for v in Params::VARIANTS {
        assert!(
            all.contains(v) || front.contains(&format!("Params::{v}(")),
            "{v}"
        );
    }
    // the check bites: a variant routed to a handler with no arm for it
    let doctored = "pub async fn serve(\n    Ok(match p {\n        Params::A(p) => 1,\n    })\n}\n";
    assert_eq!(unarmed(&["A", "B"], doctored), ["B"]);
}
