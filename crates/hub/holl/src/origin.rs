//! Where a connection came from (docs/develop/hub.md, "The origin of a connection"). The hub reads it from what the
//! system says of the process at the other end when the connection opens, never from what the process claims.
//!
//! The first that is true counts: a program of an agent (an agent's process, or a program that the hub started, is
//! among its parents), the editor of this install, another program of the account. An agent that attaches later counts
//! from then on: the parents are kept, and each question looks at them again. An agent's process stays known after its
//! bridge has gone, so an origin only gets stricter.
//!
//! It is a fence, not a lock: a program that leaves its parents (a double fork, a service started through the system)
//! is `Other`.

use crate::outside::Bound;
use std::path::Path;

/// The most parents the hub walks up.
const PARENTS: usize = 64;

/// What a connection came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A program of an agent; its kind, when the agent is one outside drgnx.
    Program { agent: Option<String> },
    /// The editor of this install.
    Editor,
    /// Another program of the account, and each case where the system gives no answer.
    Other,
}

impl Origin {
    /// The words `status` says.
    pub fn words(&self) -> String {
        match self {
            Origin::Program { agent: Some(kind) } => format!("a program of {kind}"),
            Origin::Program { agent: None } => "a program of an agent".to_owned(),
            Origin::Editor => "the editor".to_owned(),
            Origin::Other => "another program of your account".to_owned(),
        }
    }
}

/// What the hub read of the process at the other end of a connection.
#[derive(Clone, Debug, Default)]
pub struct Peer {
    /// The process and its parents, each with its start time.
    parents: Vec<(i32, f64)>,
    /// The walk reached the first process: nothing of the chain is missing.
    whole: bool,
    /// A program that the hub started is among them.
    below_hub_program: bool,
    /// The process runs the editor of this install.
    editor: bool,
    /// What a test said in place of all of it.
    #[cfg(feature = "test-hooks")]
    pub said: Option<Origin>,
}

impl Peer {
    /// Reads the process PID, the peer of a connection.
    pub fn read(b: &saman::Blocking, pid: Option<i32>) -> Peer {
        let mut peer = Peer::default();
        let Some(first) = pid.filter(|p| *p > 0) else {
            return peer;
        };
        let mut next = first;
        while peer.parents.len() < PARENTS {
            let Ok(start) = stofn::peer::start_of(next) else {
                break;
            };
            peer.parents.push((next, start));
            peer.below_hub_program |= draugr::groups::is_leader(b, next);
            let Ok(parent) = stofn::peer::parent_of(next) else {
                break;
            };
            match i32::try_from(parent.pid) {
                Ok(p) if p > 1 => next = p,
                _ => {
                    peer.whole = true;
                    break;
                }
            }
        }
        let own = i32::try_from(std::process::id()).unwrap_or(0);
        if let (Ok(hub), Ok(exe)) = (stofn::peer::exe_of(b, own), stofn::peer::exe_of(b, first)) {
            peer.editor = is_editor_of(&hub, &exe);
        }
        peer
    }

    /// The origin, with the agents that are known now.
    pub fn origin(&self, agents: &Bound) -> Origin {
        #[cfg(feature = "test-hooks")]
        if let Some(said) = &self.said {
            return said.clone();
        }
        if let Some(kind) = self
            .parents
            .iter()
            .find_map(|(pid, start)| agents.agent_at(*pid, *start))
        {
            Origin::Program { agent: Some(kind) }
        } else if self.below_hub_program {
            Origin::Program { agent: None }
        } else if self.whole && self.editor {
            Origin::Editor
        } else {
            Origin::Other
        }
    }
}

/// Whether EXE is the editor of the install that the hub HUB is of: the `drgnx-editor` beside the hub's own file, or
/// one of a version under the same `versions` folder.
fn is_editor_of(hub: &Path, exe: &Path) -> bool {
    if exe.file_name() != Some(std::ffi::OsStr::new("drgnx-editor")) {
        return false;
    }
    let Some(bin) = hub.parent() else {
        return false;
    };
    if exe.parent() == Some(bin) {
        return true;
    }
    // ROOT/versions/ID/bin/HUB
    let Some(versions) = bin.parent().and_then(Path::parent) else {
        return false;
    };
    versions.file_name() == Some(std::ffi::OsStr::new("versions"))
        && exe.strip_prefix(versions).is_ok_and(|rest| {
            rest.components().count() == 3 && exe.parent().is_some_and(|d| d.ends_with("bin"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proc::{Command, Io};

    fn start_of(pid: u32) -> (i32, f64) {
        let pid = i32::try_from(pid).expect("a pid");
        (pid, stofn::peer::start_of(pid).expect("a start time"))
    }

    fn program(kind: &str) -> Origin {
        Origin::Program {
            agent: Some(kind.to_owned()),
        }
    }

    #[test]
    fn a_child_and_a_grandchild_of_an_agent_are_its_programs_also_when_it_attaches_later() {
        saman::entry(|b| {
            // the shell is a child of this process and its `sleep` a grandchild
            let mut shell = Command::new("/bin/sh")
                .arg("-c")
                .arg("sleep 30 & echo $!; wait")
                .spawn(b, Io::Inherit, Io::Pipe, Io::Inherit)
                .expect("a shell");
            let mut line = String::new();
            std::io::BufRead::read_line(
                &mut std::io::BufReader::new(shell.stdout.take().expect("a pipe")),
                &mut line,
            )
            .expect("the grandchild's pid");
            let grandchild: i32 = line.trim().parse().expect("a pid");
            let child = i32::try_from(shell.id()).expect("a pid");
            let peers = [Peer::read(b, Some(child)), Peer::read(b, Some(grandchild))];
            let agents = Bound::default();
            for peer in &peers {
                assert_eq!(peer.origin(&agents), Origin::Other);
            }
            // a process id with another start time is another process
            let (me, started) = start_of(std::process::id());
            agents.note_process(me, started - 1.0, "claude");
            assert_eq!(peers[0].origin(&agents), Origin::Other);
            agents.note_process(me, started, "claude");
            for peer in &peers {
                assert_eq!(peer.origin(&agents), program("claude"));
            }
            rustix::process::kill_process(
                rustix::process::Pid::from_raw(grandchild).expect("a pid"),
                rustix::process::Signal::KILL,
            )
            .expect("the grandchild ends");
            shell.kill().expect("the shell ends");
            shell.wait().expect("the shell is waited for");
        })
        .expect("a runtime");
    }

    #[test]
    fn what_the_system_does_not_answer_is_other_and_never_the_editor() {
        saman::entry(|b| {
            let agents = Bound::default();
            for pid in [None, Some(0), Some(i32::MAX)] {
                assert_eq!(Peer::read(b, pid).origin(&agents), Origin::Other, "{pid:?}");
            }
            let cut = Peer {
                editor: true,
                whole: false,
                ..Peer::default()
            };
            assert_eq!(cut.origin(&agents), Origin::Other);
            let whole = Peer {
                editor: true,
                whole: true,
                ..Peer::default()
            };
            assert_eq!(whole.origin(&agents), Origin::Editor);
        })
        .expect("a runtime");
    }

    #[test]
    fn a_program_that_the_hub_started_is_an_agents_program_and_so_is_what_it_starts() {
        saman::entry(|b| {
            let mut child = Command::new("sleep")
                .arg("30")
                .spawn(b, Io::Inherit, Io::Inherit, Io::Inherit)
                .expect("a child");
            let pid = i32::try_from(child.id()).expect("a pid");
            let agents = Bound::default();
            assert_eq!(Peer::read(b, Some(pid)).origin(&agents), Origin::Other);
            for owner in [draugr::groups::Owner::Hub, draugr::groups::Owner::JobStore] {
                draugr::groups::register(b, pid, owner);
                assert_eq!(
                    Peer::read(b, Some(pid)).origin(&agents),
                    Origin::Program { agent: None }
                );
                draugr::groups::forget(pid);
            }
            child.kill().expect("the child ends");
            child.wait().expect("the child is waited for");
        })
        .expect("a runtime");
    }

    #[test]
    fn only_the_editor_of_this_install_is_the_editor() {
        let hub = Path::new("/i/versions/b/bin/drgnx-hub");
        for (exe, is) in [
            ("/i/versions/b/bin/drgnx-editor", true),
            ("/i/versions/a/bin/drgnx-editor", true),
            ("/elsewhere/bin/drgnx-editor", false),
            ("/i/versions/a/drgnx-editor", false),
            ("/i/versions/b/bin/drgnx", false),
            ("/i/versions/a/bin/drgnx-editor (deleted)", false),
        ] {
            assert_eq!(is_editor_of(hub, Path::new(exe)), is, "{exe}");
        }
        let built = Path::new("/w/target/debug/drgnx-hub");
        assert!(is_editor_of(
            built,
            Path::new("/w/target/debug/drgnx-editor")
        ));
        assert!(!is_editor_of(
            built,
            Path::new("/w/target/release/drgnx-editor")
        ));
    }
}
