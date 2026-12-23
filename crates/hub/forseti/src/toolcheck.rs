//! The toolcheck: a job's `tools` ([`crate::model::Derived::tools`]) looked up in its own image before its command
//! starts. It is part of the job, not of one way of running it: every executor (the hub's own container jobs, a
//! runner's) runs the job's final command through [`argv`], so a command another step replaced (a units plan) is
//! checked too.

/// The look: `$1` is the tools, `$2` the image, the rest the command.
const SCRIPT: &str = "for t in $1; do command -v \"$t\" >/dev/null 2>&1 || { echo \"toolcheck: the image has no $t (the image: $2). Add $t to the image, or write the list of the stage itself, tools = [...], which replaces its preset's ([] is none). If the pack's tools or a cache of the stage asks for $t, take it out there\" >&2; exit 127; }; done; shift 2; exec \"$@\"";

/// ARGV behind a look for each of TOOLS on the path of IMAGE: a missing one ends the job with 127 before the command
/// starts, with the tool, the image and what to write (`toolcheck: the image has no NAME …`). No tools: ARGV as it is.
pub fn argv(tools: &[String], image: &str, argv: Vec<String>) -> Vec<String> {
    if tools.is_empty() {
        return argv;
    }
    let mut out: Vec<String> = ["sh", "-c", SCRIPT, "toolcheck"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    out.push(tools.join(" "));
    out.push(image.to_string());
    out.extend(argv);
    out
}
