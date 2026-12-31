//! The environment of the user's own git commands ([`crate::git::As::User`]): the hub's, with the variables of the
//! user's login shell, read again for each command in the folder where the command runs.

use crate::git::{LEAKS, Stop};
use crate::proc::{Command, Io};
use crate::shell_env::ShellEnv;
use runstav::methods::hub::DIR_LISTS;
use std::ffi::{CStr, OsStr, OsString};
use std::io::Read as _;
use std::os::fd::AsFd as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::time::Duration;
use stund::{Deadline, Instant};

/// How long the login shell may take: a startup file that hangs is stopped then.
pub const WITHIN: Duration = Duration::from_secs(10);

/// The variables of one user command. The values can hold secrets: they are in no text.
#[derive(Clone)]
pub struct UserEnv {
    vars: Vec<(OsString, OsString)>,
    unread: Option<NotRead>,
}

/// Why the login shell's variables are not there.
#[derive(Clone)]
enum NotRead {
    /// The shell ran and ended without saying them: it cannot be asked (another kind of shell).
    Ended(String),
    /// It did not start, or did not answer: it may say them another time.
    Failed(String),
}

impl UserEnv {
    /// Read the login shell of SHELL now, started in FOLDER, the one where the command runs: a startup file can give a
    /// folder its own variables (mise, asdf). Stopped once CANCEL is set.
    pub fn read(
        b: &saman::Blocking,
        shell: &ShellEnv,
        folder: &Path,
        cancel: Option<&Stop>,
    ) -> UserEnv {
        UserEnv::read_within(b, shell, folder, cancel, WITHIN)
    }

    /// [`UserEnv::read`] with a limit of WITHIN.
    pub fn read_within(
        b: &saman::Blocking,
        shell: &ShellEnv,
        folder: &Path,
        cancel: Option<&Stop>,
        within: Duration,
    ) -> UserEnv {
        match login_vars(b, shell, folder, cancel, within) {
            Ok(vars) => UserEnv {
                vars: with_login(shell, vars),
                unread: None,
            },
            Err(why) => UserEnv {
                vars: without_half_config(shell.vars_os()),
                unread: Some(why),
            },
        }
    }

    /// Every variable of the command.
    pub fn vars(&self) -> &[(OsString, OsString)] {
        &self.vars
    }

    /// Why the login shell's variables were not read; none when they were.
    pub fn unread(&self) -> Option<&str> {
        self.unread
            .as_ref()
            .map(|(NotRead::Ended(why) | NotRead::Failed(why))| why.as_str())
    }

    /// Why a commit is not to be made with these: the shell that can be asked was not heard.
    pub fn refusal(&self) -> Option<&str> {
        match &self.unread {
            Some(NotRead::Failed(why)) => Some(why),
            _ => None,
        }
    }

    /// What the answer of a commit says when the shell cannot be asked and git ran all the same.
    pub fn notice(&self) -> Option<String> {
        match &self.unread {
            Some(NotRead::Ended(why)) => Some(format!(
                "the login shell's variables were not read ({why}): git ran with drgnx's own"
            )),
            _ => None,
        }
    }
}

/// What stands before and after the variables: a startup file can print, and only what is between is taken.
const MARK: &str = "DRGNX-USER-ENV";

/// The most bytes that a login shell may print.
const MOST: usize = 4 * 1024 * 1024;

/// Names that say where the shell itself was, not what the user set.
const SHELL_OWN: [&str; 4] = ["PWD", "OLDPWD", "SHLVL", "_"];

/// The hub's environment with the login shell's VARS, judged as `env/set` judges an editor's ([`ShellEnv::set`]); never a
/// name that points git elsewhere ([`LEAKS`]).
fn with_login(shell: &ShellEnv, vars: Vec<(String, String)>) -> Vec<(OsString, OsString)> {
    let socket = vars
        .iter()
        .find(|(k, v)| k == SOCKET && v.starts_with('/'))
        .map(|(_, v)| OsString::from(v));
    let config: Vec<(OsString, OsString)> = without_half_config(
        vars.iter()
            .filter(|(k, _)| of_config(k))
            .map(|(k, v)| (k.into(), v.into()))
            .collect(),
    );
    let merged = ShellEnv::default();
    merged.replace(shell.overlay());
    merged.set(of_the_shell(vars), &[]);
    let mut out = merged.vars_os();
    // `env/set` keeps these out, for the hub's own paths and for names that look like keys; the user's git is run as
    // the user's terminal runs it
    if let Some(socket) = socket {
        out.retain(|(k, _)| k != SOCKET);
        out.push((SOCKET.into(), socket));
    }
    if !config.is_empty() {
        out.retain(|(k, _)| !k.to_str().is_some_and(of_config));
        out.extend(config);
    }
    without_half_config(out)
}

/// VARS without the shell's own names and the ones that point git elsewhere, and with only absolute folders in a list.
fn of_the_shell(vars: Vec<(String, String)>) -> Vec<(String, String)> {
    vars.into_iter()
        .filter(|(k, _)| !LEAKS.contains(&k.as_str()) && !SHELL_OWN.contains(&k.as_str()))
        .map(|(k, v)| {
            // a folder that is not absolute would be looked for under the folder where a command runs
            let v = match DIR_LISTS.contains(&k.as_str()) {
                true => v
                    .split(':')
                    .filter(|d| d.starts_with('/'))
                    .collect::<Vec<_>>()
                    .join(":"),
                false => v,
            };
            (k, v)
        })
        .collect()
}

/// The `PATH` of the login shell, read in FOLDER by a shell that starts with BASE, goes into SHELL as `env/set` puts an
/// editor's there ([`ShellEnv::set`]). Nothing else is taken: the hub reads this with no act of the user, and a secret
/// can have any name. Whether SHELL changed; the error says why the shell gave none. It is killed at WITHIN, or once
/// CANCEL is set.
pub fn set_from_login(
    b: &saman::Blocking,
    base: &ShellEnv,
    shell: &ShellEnv,
    folder: &Path,
    cancel: Option<&Stop>,
    within: Duration,
    key_envs: &[String],
) -> villa::Result<bool> {
    let vars = login_vars(b, base, folder, cancel, within).map_err(|why| match why {
        NotRead::Ended(why) | NotRead::Failed(why) => villa::Error::unavailable(why),
    })?;
    let before = shell.overlay();
    let path = of_the_shell(vars).into_iter().filter(|(k, _)| k == "PATH");
    shell.set(path.collect(), key_envs);
    Ok(shell.overlay() != before)
}

const SOCKET: &str = "SSH_AUTH_SOCK";
const COUNT: &str = "GIT_CONFIG_COUNT";

/// Whether NAME is of the group that gives git its config in variables.
fn of_config(name: &str) -> bool {
    name == COUNT || name.starts_with("GIT_CONFIG_KEY_") || name.starts_with("GIT_CONFIG_VALUE_")
}

/// VARS with the config group only when it is whole: git stops every command at a count whose keys and values are not
/// all there.
fn without_half_config(mut vars: Vec<(OsString, OsString)>) -> Vec<(OsString, OsString)> {
    let has = |name: String| vars.iter().any(|(k, _)| *k == *name.as_str());
    let count = vars
        .iter()
        .find(|(k, _)| k == COUNT)
        .and_then(|(_, v)| v.to_str()?.parse::<usize>().ok());
    // every entry needs a key of its own, so a count above the number of variables is half at once
    let whole = count.is_some_and(|n| {
        n <= vars.len()
            && (0..n)
                .all(|i| has(format!("GIT_CONFIG_KEY_{i}")) && has(format!("GIT_CONFIG_VALUE_{i}")))
    });
    if !whole {
        vars.retain(|(k, _)| !k.to_str().is_some_and(of_config));
    }
    vars
}

/// The variables of `$SHELL -l -i` in FOLDER, with no terminal, in a session of its own; its group is killed at the
/// limit of WITHIN or once CANCEL is set. The error says why there are none, with no value in it.
fn login_vars(
    b: &saman::Blocking,
    shell: &ShellEnv,
    folder: &Path,
    cancel: Option<&Stop>,
    within: Duration,
) -> Result<Vec<(String, String)>, NotRead> {
    let program = shell
        .var_os("SHELL")
        .filter(|s| !s.is_empty())
        .or_else(passwd_shell)
        .ok_or_else(|| NotRead::Failed("no login shell is set".to_owned()))?;
    // `env -0`: a value can have a line break
    let script = format!("printf '\\0%s\\0' {MARK}; /usr/bin/env -0; printf '%s\\0' {MARK}");
    let mut cmd = Command::new(&program);
    cmd.args(["-l", "-i", "-c", script.as_str()])
        .env_clear()
        .envs(shell.vars_os())
        .current_dir(folder)
        .new_session();
    let end = Deadline::after(Instant::now(), within);
    let mut child = cmd
        .spawn(b, Io::Null, Io::Pipe, Io::Null)
        .map_err(|e| NotRead::Failed(format!("the login shell did not start ({e})")))?;
    let pid = i32::try_from(child.id()).unwrap_or(0);
    let said = child
        .stdout
        .take()
        .ok_or_else(|| "the login shell has no output".to_owned())
        .and_then(|out| listen(out, cancel, end, within));
    // A shell that gave nothing is waited for, to say its status. One that printed everything is not: a logout file
    // that hangs would hold the thread, and the hub's end, for the whole limit.
    if matches!(said, Ok(None))
        && !draugr::exit::ends(pid, Some(end.remaining(Instant::now()))).unwrap_or(false)
    {
        tracing::debug!("the login shell closed its output and did not end");
    }
    // Whatever is still in its group was started for this read alone: left, one more would stay after each command. A
    // program that is meant to stay (an agent, a keyring) leaves the group as it starts, and is not reached.
    if pid > 0 {
        // SAFETY: kill(2) takes plain integers; the child leads its own group and is not yet waited for.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
    let status = child.wait();
    match said.map_err(NotRead::Failed)? {
        Some(vars) => Ok(vars),
        None => Err(match status {
            Ok(status) => NotRead::Ended(format!("the login shell ended without them ({status})")),
            Err(e) => NotRead::Failed(format!("the login shell was not waited for ({e})")),
        }),
    }
}

/// Read OUT until the second mark: a program that a startup file left behind can hold the pipe open, so its end is not
/// waited for. None when the output ends first.
fn listen(
    mut out: std::process::ChildStdout,
    cancel: Option<&Stop>,
    end: Deadline,
    within: Duration,
) -> Result<Option<Vec<(String, String)>>, String> {
    let mut said = Vec::new();
    let mut part = [0u8; 16 * 1024];
    loop {
        let left = end.remaining(Instant::now());
        let mut fds = vec![out.as_fd()];
        fds.extend(cancel.map(|c| c.as_fd()));
        // timer: deadline — the limit of the whole read; output and a stop wake this sooner
        let heard = draugr::exit::ready(&fds, Some(left))
            .map_err(|e| format!("the login shell was not heard ({e})"))?;
        if cancel.is_some_and(Stop::is_stopped) {
            return Err("the read was stopped".to_owned());
        }
        if heard.first() != Some(&true) {
            if end.passed(Instant::now()) {
                return Err(format!(
                    "the login shell did not answer within {} s",
                    within.as_secs_f32()
                ));
            }
            continue;
        }
        let n = out
            .read(&mut part)
            .map_err(|e| format!("the login shell was not heard ({e})"))?;
        if n == 0 {
            return Ok(None);
        }
        said.extend_from_slice(&part[..n]);
        if let Some(vars) = between_marks(&said) {
            return Ok(Some(vars));
        }
        if said.len() > MOST {
            return Err("the login shell printed too much".to_owned());
        }
    }
}

/// The `NAME=VALUE` entries between the two marks of SAID; none while the second is not there.
fn between_marks(said: &[u8]) -> Option<Vec<(String, String)>> {
    // the last piece has no NUL after it yet
    let mut entries: Vec<&[u8]> = said.split(|b| *b == 0).collect();
    entries.pop();
    let mut entries = entries.into_iter();
    entries.find(|e| *e == MARK.as_bytes())?;
    let mut vars = Vec::new();
    for entry in entries {
        if entry == MARK.as_bytes() {
            return Some(vars);
        }
        if let Ok(text) = std::str::from_utf8(entry)
            && let Some((name, value)) = text.split_once('=')
            && !name.is_empty()
        {
            vars.push((name.to_owned(), value.to_owned()));
        }
    }
    None
}

/// The shell in the password database, for a process without `SHELL`.
fn passwd_shell() -> Option<OsString> {
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: an all-zero passwd is a valid value to be overwritten.
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: every pointer is to a live local of the stated size; getuid takes no argument.
    let r = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pw,
            buf.as_mut_ptr(),
            buf.len(),
            &mut found,
        )
    };
    if r != 0 || found.is_null() || pw.pw_shell.is_null() {
        return None;
    }
    // SAFETY: getpwuid_r succeeded, so pw_shell points to a NUL-terminated string inside `buf`.
    let shell = unsafe { CStr::from_ptr(pw.pw_shell) };
    Some(OsStr::from_bytes(shell.to_bytes()).to_owned()).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests;
