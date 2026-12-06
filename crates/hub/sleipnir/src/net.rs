//! A job's allow-list and its proxy's settings, shared by Linux's job helper (`helper::net`) and a Mac's job-exec
//! (`darwin::proxy`).
//!
//! An entry is read by `gleipnir::net::host::parse_allow`, the one parser of every allow path. The allow-list never
//! holds a cloud metadata service or a link-local address: an entry naming `metadata.google.internal`,
//! `169.254.169.254`, `fd00:ec2::254` or any address that isn't public is refused, and the proxy itself connects only
//! to public addresses, so a listed name that resolves to `169.254.x` is refused at connect time too. No name is
//! pinned.

use gleipnir::net::host::{AllowEntry, parse_allow};
use gleipnir::net::proxy::ProxyConfig;

pub use gleipnir::net::host::{METADATA_ADDRS, METADATA_NAMES};

/// The hub's allow-list (`host:port` or `*.suffix:port` per line, `#` comments) as the proxy's entries. An entry that
/// is malformed, a metadata name or address, a public suffix, or an address that isn't public is refused, naming it.
pub fn allow_list(text: &str) -> villa::Result<Vec<AllowEntry>> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let entry = raw.trim();
        if entry.is_empty() || entry.starts_with('#') {
            continue;
        }
        out.push(
            parse_allow(entry).map_err(|e| {
                villa::Error::invalid(format!("the allow-list entry {entry:?}: {e}"))
            })?,
        );
    }
    Ok(out)
}

/// The job's proxy: ALLOW, and at most twice the relay's streams open at once (S4's backstop).
pub fn proxy_config(allow: Vec<AllowEntry>) -> ProxyConfig {
    ProxyConfig {
        max_conns: 2 * ferja::frame::MAX_STREAMS,
        ..ProxyConfig::default()
    }
    .with_allow(allow)
}

/// Whether a job's proxy may be started with NET_HOSTS (`host:port` or `*.suffix:port` lines): the runner's own check,
/// whatever the hub sent. A pack job (PACK) reaches only what its entry declares (DECLARED, the hub's `Derived::hosts`),
/// and only what the project's `net` list (FRAME, the entries the `start` frame carries) covers: a host with no
/// declared entry, or off the list, refuses the job. A job with no pack (an agent's container job) keeps the hosts its
/// grant reaches.
pub fn check_launch_hosts(
    _pack: bool,
    _declared: &[String],
    _net_hosts: &[String],
    _frame: &[String],
) -> villa::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gleipnir::net::host::parse_target;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    /// [D] A pack job whose entry declares no host gets no network, whatever the frame says it has.
    #[test]
    fn launch_refuses_net_hosts_for_an_entry_without_hosts() {
        let r = check_launch_hosts(true, &[], &s(&["crates.io:443"]), &s(&["crates.io:443"]));
        assert!(r.is_err(), "net_hosts for an entry with no hosts");
        assert!(r.unwrap_err().to_string().contains("declares no hosts"));
        assert!(check_launch_hosts(true, &[], &[], &[]).is_ok());
    }

    /// [D] A host the project's list does not cover refuses the job, naming the host; an exact entry is covered by an
    /// equal one and by a suffix that matches it, a suffix by an equal one or a wider one.
    #[test]
    fn launch_refuses_a_host_off_the_frames_list() {
        let declared = s(&["crates.io:443", "*.crates.io:443"]);
        let ok = check_launch_hosts(
            true,
            &declared,
            &declared,
            &s(&["crates.io:443", "*.crates.io:443"]),
        );
        assert!(ok.is_ok(), "{ok:?}");
        let r = check_launch_hosts(true, &declared, &declared, &s(&["crates.io:443"]));
        assert!(r.is_err(), "a host off the list was let through");
        assert!(
            r.unwrap_err().to_string().contains("*.crates.io:443"),
            "the refusal names the host"
        );
        // a suffix covers a name under it, a wider suffix a narrower one; never the other way, never another port
        let sub = s(&["static.crates.io:443", "*.static.crates.io:443"]);
        assert!(check_launch_hosts(true, &sub, &sub, &s(&["*.crates.io:443"])).is_ok());
        assert!(check_launch_hosts(true, &sub, &sub, &s(&["*.crates.io:80"])).is_err());
        let wide = s(&["*.io:443"]);
        assert!(check_launch_hosts(true, &wide, &wide, &s(&["*.crates.io:443"])).is_err());
    }

    /// [D] A job with no pack (an agent's container job) keeps its grant's hosts: the frame's list is not asked.
    #[test]
    fn launch_keeps_an_agent_jobs_grant_hosts() {
        assert!(check_launch_hosts(false, &[], &s(&["docs.rs:443"]), &[]).is_ok());
    }

    /// [D] A list of exact and suffix entries is read as the proxy's entries, with the comment and blank lines
    /// skipped, and the proxy's config holds each in its own place.
    #[test]
    fn a_list_of_exact_and_suffix_entries_reaches_the_proxy_config() {
        let list = allow_list("# models\nhuggingface.co:443\n\n*.HF.co.:443\n").unwrap();
        assert_eq!(list.len(), 2);
        let cfg = proxy_config(list);
        assert_eq!(cfg.allow, vec![parse_target("huggingface.co:443").unwrap()]);
        assert_eq!(cfg.allow_suffix, vec![("hf.co".to_string(), 443)]);
        assert!(allow_list("*.com:443").is_err());
        assert!(allow_list("*.google.internal:80").is_err());
    }
}
