//! The login shell's variables, read by the hub itself: a hub that no editor started (a systemd unit, a job, an agent's
//! tool) has a bare `PATH`, and finds no program that the user's terminal finds. What is read has one owner, the shell
//! environment ([`ShellEnv`]), as for `env/set`; here is only whether a read is on its way and why the last one gave
//! nothing. A read starts with the hub and again at each event that needs the programs (`agents/profiles`), never on a
//! clock, and nothing waits for it.

use crate::front::Front;
use crate::shell_env::ShellEnv;
use einherjar::host::LoginState;
use saman::tree::{Kind, Spec, Tree};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use stofn::git::Stop;
use stofn::user_env::{WITHIN, set_from_login};
use tokio::sync::watch;

#[derive(Clone, Default)]
pub(crate) struct LoginEnv(Arc<Mutex<State>>);

impl Front {
    /// A read of the login shell starts, when the hub reads it itself and none is on its way.
    pub(crate) fn read_login_env(&self) {
        self.core.login_env.read(
            &self.tree,
            self.shell_env.clone(),
            self.provider_key_envs(),
            self.core.shell_moved.clone(),
        );
    }
}

#[derive(Default)]
struct State {
    /// Set by the hub's start: what the login shell starts with, and the way to stop it. A part of the hub that a test
    /// makes reads no shell.
    on: Option<(ShellEnv, Arc<Stop>)>,
    reading: bool,
    /// A read has ended.
    ended: bool,
    unread: Option<String>,
}

impl LoginEnv {
    /// The reads are on from now on. The login shell starts with the environment of SHELL as it is now, so that a folder
    /// which a read added does not stay when the shell has it no more. The stop of TREE stops a read.
    pub(crate) fn turn_on(&self, tree: &Tree, shell: &ShellEnv) {
        let base = ShellEnv::default();
        base.replace(shell.overlay());
        let stop = match Stop::new() {
            Ok(stop) => Arc::new(stop),
            Err(e) => {
                tracing::warn!("the login shell is not read: {e}");
                return;
            }
        };
        let at_end = stop.clone();
        tree.blocking(Spec::new("login-env", Kind::Thread), move |_b| {
            at_end.stop()
        });
        saman::lock(&self.0).on = Some((base, stop));
    }

    pub(crate) fn state(&self) -> LoginState {
        let s = saman::lock(&self.0);
        LoginState {
            first: s.on.is_some() && !s.ended,
            unread: s.unread.clone(),
        }
    }

    /// A read starts, unless one is on its way. MOVED moves when SHELL changed by it.
    pub(crate) fn read(
        &self,
        tree: &Tree,
        shell: ShellEnv,
        key_envs: Vec<String>,
        moved: Arc<watch::Sender<u64>>,
    ) {
        let (base, stop) = {
            let mut s = saman::lock(&self.0);
            let Some(on) = s.on.clone() else {
                return;
            };
            if std::mem::replace(&mut s.reading, true) {
                return;
            }
            on
        };
        let this = self.clone();
        crate::clock::spawn_in(tree, "login-env:read", async move {
            let read = crate::clock::blocking(move |b| {
                let home = base.var_os(stig::HOME_VAR).map(PathBuf::from);
                let folder = home.unwrap_or_else(|| PathBuf::from("/"));
                set_from_login(b, &base, &shell, &folder, Some(&stop), WITHIN, &key_envs)
            })
            .await
            .unwrap_or_else(|e| {
                Err(villa::Error::internal(format!(
                    "the read of the login shell failed ({e})"
                )))
            })
            .map_err(|e| e.message().to_owned());
            if let Err(why) = &read {
                tracing::warn!("the variables of your login shell were not read: {why}");
            }
            {
                let mut s = saman::lock(&this.0);
                s.reading = false;
                s.ended = true;
                s.unread = read.as_ref().err().cloned();
            }
            if read == Ok(true) {
                moved.send_modify(|n| *n += 1);
            }
        });
    }
}
