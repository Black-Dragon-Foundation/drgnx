//! The toolcheck: a job's `tools` ([`crate::model::Derived::tools`]) looked up in its own image before its command
//! starts. It is part of the job, not of one way of running it: every executor (the hub's own container jobs, a
//! runner's) runs the job's final command through [`argv`], so a command another step replaced (a units plan) is
//! checked too.

/// ARGV behind a look for each of TOOLS on the image's path: a missing one ends the job with 127, saying which
/// (`toolcheck: the image has no NAME`), before the command starts. No tools: ARGV as it is.
pub fn argv(tools: &[String], argv: Vec<String>) -> Vec<String> {
    if tools.is_empty() {
        return argv;
    }
    let mut out: Vec<String> = [
        "sh",
        "-c",
        "for t in $1; do command -v \"$t\" >/dev/null 2>&1 || { echo \"toolcheck: the image has no $t\" >&2; exit 127; }; done; shift; exec \"$@\"",
        "toolcheck",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    out.push(tools.join(" "));
    out.extend(argv);
    out
}
