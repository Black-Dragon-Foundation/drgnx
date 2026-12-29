//! What the jobs service says in the hub's dump (docs/develop/hub.md, "Debug"). It is asked on its control socket, whose
//! thread answers while the service's runtime is stuck, and not on the link, which needs both runtimes.

use kvedja::control::client;
use runstav::paths;
use runstav::service::Service;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// The bound of one question. There are two at most, and both end inside the dump's bound for a part.
const WITHIN: Duration = Duration::from_millis(800);

/// The dump of the hub with the main socket SOCKET has a part of its jobs service from now on.
pub(super) fn wire(socket: &Path) {
    let jobs = paths::service_socket(socket, Service::Runners.name());
    let ctl = client::ctl_of(&jobs);
    vaka::stacks::set_service(Arc::new(move |b, users| said(b, &ctl, users)));
}

/// What the service with the control socket CTL says; USERS: the user asked for the dump, so the service makes one of
/// itself too. One line when it does not answer.
fn said(b: &saman::Blocking, ctl: &Path, users: bool) -> String {
    let status = match client::ask(b, ctl, "status", WITHIN) {
        Ok(status) => status,
        Err(e) => return format!("the jobs service does not answer: {}", e.message()),
    };
    let mut lines = vec![
        format!("pid {}, build {}", status["pid"], status["build"]),
        match &status["runners_queue"] {
            Value::Null => "its runners queue is not open".to_string(),
            waiting => format!(
                "messages waiting for its runners queue: {waiting}\njobs.db's writer: {}",
                status["jobs_writer"]
            ),
        },
        format!("its parts that stand still: {}", status["degraded"]),
    ];
    if users {
        lines.push(match client::ask(b, ctl, "stacks", WITHIN) {
            Ok(made) => format!("its own dump: {}", made["path"].as_str().unwrap_or("none")),
            Err(e) => format!("it makes no dump of itself: {}", e.message()),
        });
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests;
