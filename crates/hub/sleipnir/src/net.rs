//! A job's allow-list and its proxy's settings, shared by Linux's job helper (`helper::net`) and a Mac's job-exec
//! (`darwin::proxy`).
//!
//! An entry is read by `gleipnir::net::host::parse_allow`, the one parser of every allow path. The allow-list never
//! holds a cloud metadata service or a link-local address: an entry naming `metadata.google.internal`,
//! `169.254.169.254`, `fd00:ec2::254` or any address that isn't public is refused, and the proxy itself connects only
//! to public addresses, so a listed name that resolves to `169.254.x` is refused at connect time too. No name is
//! pinned.

use gleipnir::net::host::{AllowEntry, parse_allow};
use gleipnir::net::proxy::{ProxyConfig, ProxyEvent};
use std::path::PathBuf;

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

/// The file in the attempt's folder where the proxy appends each target it refused (`Denied` or `Refused`), one a line.
pub const REFUSED_FILE: &str = "net-refused";

/// The file in the attempt's folder where the proxy appends each host it connected to (a `Reached` event), one a line.
pub const REACHED_FILE: &str = "net-reached";

/// The hosts the lines of REACHED (the file's text) name: each once, sorted.
pub fn reached_hosts(reached: &str) -> Vec<String> {
    let set: std::collections::BTreeSet<&str> = reached
        .lines()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .collect();
    set.into_iter().map(str::to_string).collect()
}

/// What a job that was refused targets says on its failure: each target (the lines of REFUSED, the file's text, each
/// once) and the command that opens it for PROJECT. Empty for no target.
pub fn refusal_why(project: &str, refused: &str) -> String {
    let mut seen: Vec<&str> = vec![];
    for t in refused.lines().map(str::trim).filter(|t| !t.is_empty()) {
        if !seen.contains(&t) {
            seen.push(t);
        }
    }
    seen.iter()
        .map(|t| {
            format!(
                "the job's proxy refused {t}: the user allows it with `drgnx jobs allow {project} net {t}`\n"
            )
        })
        .collect()
}

/// The job's proxy: ALLOW, and at most twice the relay's streams open at once (S4's backstop).
pub fn proxy_config(allow: Vec<AllowEntry>) -> ProxyConfig {
    ProxyConfig {
        max_conns: 2 * ferja::frame::MAX_STREAMS,
        report_reached: true,
        ..ProxyConfig::default()
    }
    .with_allow(allow)
}

/// Records what a job's proxy says: each target a `Denied` or `Refused` event names is appended to REFUSED
/// ([`REFUSED_FILE`] of the attempt's folder), where the runner reads them for the job's failure text; each host a
/// `Reached` event names is appended to REACHED ([`REACHED_FILE`]), where a fetch's record reads the hosts the proxy
/// connected to. The refusals are said on stderr, the helper's log. The task ends with the proxy's event channel, so a
/// caller that needs every line written waits for it after it has dropped the proxy. Inside a tokio runtime.
pub fn record_events(
    mut rx: tokio::sync::mpsc::Receiver<ProxyEvent>,
    refused: Option<PathBuf>,
    reached: Option<PathBuf>,
) -> saman::Task<()> {
    saman::spawn("job-proxy-events", async move {
        while let Some(e) = rx.recv().await {
            let (file, line) = match &e {
                ProxyEvent::Denied { target, .. } => (&refused, Some(target.to_string())),
                ProxyEvent::Refused { target, .. } => (&refused, Some(target.clone())),
                ProxyEvent::Reached { host, .. } => (&reached, Some(host.clone())),
                ProxyEvent::Failed { host, why, .. } => {
                    annall::eline!("sleipnir job-helper: the proxy could not reach {host}: {why}");
                    continue;
                }
                _ => (&refused, None),
            };
            if !matches!(e, ProxyEvent::Reached { .. }) {
                annall::eline!("sleipnir job-helper: the proxy refused {e:?}");
            }
            if let (Some(file), Some(t)) = (file, line) {
                // the open, the write and the sync run on the file class, never on this worker
                if let Err(e) = eitri::fs::append_async(file, true, format!("{t}\n")).await {
                    annall::eline!("sleipnir job-helper: {}: {e}", file.display());
                }
            }
        }
    })
}

/// Whether a job's proxy may be started with NET_HOSTS (`host:port` or `*.suffix:port` lines): the runner's own check,
/// whatever the hub sent. A pack job (PACK) reaches only what its entry declares (DECLARED, the hub's `Derived::hosts`),
/// and only what the project's `net` list (FRAME, the entries the `start` frame carries) covers: a host with no
/// declared entry, or off the list, refuses the job. A job with no pack (an agent's container job) keeps the hosts its
/// grant reaches.
pub fn check_launch_hosts(
    pack: bool,
    declared: &[String],
    net_hosts: &[String],
    frame: &[String],
) -> villa::Result<()> {
    if !pack || net_hosts.is_empty() {
        return Ok(());
    }
    if declared.is_empty() {
        return Err(villa::Error::refused(format!(
            "the job's entry declares no hosts, and the hub sent net_hosts ({}): it has no network",
            net_hosts.join(", ")
        )));
    }
    let read = |list: &[String]| -> villa::Result<Vec<AllowEntry>> {
        list.iter()
            .map(|h| {
                parse_allow(h).map_err(|e| villa::Error::refused(format!("the host {h:?}: {e}")))
            })
            .collect()
    };
    let (declared, listed) = (read(declared)?, read(frame)?);
    for host in net_hosts {
        let entry = parse_allow(host)
            .map_err(|e| villa::Error::refused(format!("the host {host:?}: {e}")))?;
        if !declared.iter().any(|d| d.covers(&entry)) {
            return Err(villa::Error::refused(format!(
                "the host {host} is not one the job's entry declares"
            )));
        }
        if !listed.iter().any(|l| l.covers(&entry)) {
            return Err(villa::Error::refused(format!(
                "the host {host} is not on the project's `net` list: the user allows it with `drgnx jobs allow PROJECT net {host}`"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gleipnir::net::host::parse_target;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    /// [D] The hosts a fetch's record names are the file's lines, each once, sorted; no file text is no host.
    #[test]
    fn the_reached_hosts_are_each_once_and_sorted() {
        assert_eq!(
            reached_hosts("static.crates.io\nindex.crates.io\n\nstatic.crates.io\n"),
            s(&["index.crates.io", "static.crates.io"])
        );
        assert!(reached_hosts("").is_empty());
    }

    /// [D] The job's proxy reports the hosts it connects to (the record's `hosts_opened` reads them).
    #[test]
    fn the_jobs_proxy_reports_what_it_reached() {
        assert!(proxy_config(vec![]).report_reached);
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
