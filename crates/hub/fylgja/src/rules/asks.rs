//! The commands that always ask (docs/develop/coordination.md "Always grants"): pushes and publishes, other computers,
//! administrator rights, installs, commands that throw work away and commands that run a text. Such a command offers
//! "Allow once" and "Deny" only, and no grant of a chat or rule of a project covers it.
//!
//! A command that the reader cannot read asks: it can hold any of the list. In a readable command each part counts,
//! and each word of a part counts as a possible program, so that a program in front (`flock`, `find -exec`) hides
//! nothing.

use super::read::read;

/// Whether COMMAND is on the list, or cannot be read fully and so can be.
pub fn always_asks(command: &str) -> bool {
    read(command).is_none_or(|r| r.parts.iter().any(|p| part_asks(&p.texts())))
}

/// A word that is on the list wherever it stands.
const WORDS: [&str; 6] = [
    "push",
    "publish",
    "unpublish",
    "install",
    "uninstall",
    "deploy",
];

/// Programs that are on the list whatever they are asked to do.
const PROGRAMS: &[&str] = &[
    // administrator rights
    "sudo",
    "doas",
    "su",
    "pkexec",
    "run0",
    "systemctl",
    "mount",
    "umount",
    "chown",
    "setcap",
    "useradd",
    "usermod",
    "userdel",
    "groupadd",
    "passwd",
    "visudo",
    "crontab",
    // other computers, and what goes out
    "ssh",
    "scp",
    "sftp",
    "sshpass",
    "ssh-copy-id",
    "rsync",
    "rclone",
    "mosh",
    "telnet",
    "ftp",
    "nc",
    "ncat",
    "socat",
    "curl",
    "wget",
    "gh",
    "glab",
    "kubectl",
    "helm",
    "aws",
    "gcloud",
    "az",
    "terraform",
    "tofu",
    "ansible",
    "ansible-playbook",
    "docker",
    "podman",
    "tailscale",
    // installs, and programs that fetch what they run
    "apt",
    "apt-get",
    "dnf",
    "yum",
    "rpm",
    "pacman",
    "zypper",
    "brew",
    "apk",
    "nix",
    "nix-env",
    "flatpak",
    "snap",
    "dpkg",
    "pip",
    "pip3",
    "pipx",
    "uv",
    "uvx",
    "poetry",
    "pdm",
    "conda",
    "mamba",
    "npx",
    "bunx",
    "pnpx",
    "gem",
    "rustup",
    "corepack",
    // what throws work away or writes over it
    "rm",
    "rmdir",
    "shred",
    "truncate",
    "dd",
    "mv",
    "cp",
    "ln",
    "tee",
    // what runs a text, or changes what a later word means
    "eval",
    "xargs",
    "parallel",
    "env",
    "export",
    "source",
    "alias",
];

pub(super) fn part_asks(words: &[String]) -> bool {
    words.iter().enumerate().any(|(at, word)| {
        let name = word.rsplit('/').next().unwrap_or(word);
        WORDS.contains(&word.as_str())
            || PROGRAMS.contains(&name)
            || name.starts_with("mkfs")
            || program_asks(name, &words[at + 1..])
    })
}

/// Whether NAME with ARGS is on the list, for a program that is on it only with some arguments.
fn program_asks(name: &str, args: &[String]) -> bool {
    let any = |list: &[&str]| args.iter().any(|a| list.contains(&a.as_str()));
    let plain = || args.iter().any(|a| !a.starts_with('-'));
    let option = |starts: &str| args.iter().any(|a| a.starts_with(starts));
    match name {
        "git" => git_asks(args),
        "cargo" => any(&[
            "add", "binstall", "update", "yank", "owner", "login", "logout",
        ]),
        "npm" | "pnpm" | "yarn" | "bun" => {
            // `yarn` alone installs
            (name == "yarn" && !plain())
                || any(&[
                    "i",
                    "add",
                    "ci",
                    "update",
                    "upgrade",
                    "remove",
                    "un",
                    "rm",
                    "link",
                    "exec",
                    "x",
                    "dlx",
                    "create",
                    "init",
                    "deprecate",
                    "login",
                ])
        }
        "go" => any(&["get", "mod"]),
        "composer" => any(&["require", "update", "remove"]),
        "mise" | "asdf" => any(&["use", "i", "plugin", "plugins"]),
        // a shell with no script reads its input; with -c it runs a text
        "sh" | "bash" | "zsh" | "dash" | "fish" | "ksh" | "nu" | "pwsh" => {
            !plain()
                || args
                    .iter()
                    .any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c'))
        }
        "python" | "python3" | "node" | "perl" | "ruby" | "deno" => {
            args.is_empty()
                || any(&["-", "-e", "-E", "-p", "--eval", "--print", "eval"])
                || option("-c")
                || (name == "perl" && option("-i"))
        }
        "sed" => option("-i") || option("--in-place"),
        "find" => any(&["-delete"]),
        _ => false,
    }
}

/// Git's commands that send nothing out and throw nothing away.
const GIT_KEEPS: [&str; 13] = [
    "status",
    "log",
    "diff",
    "show",
    "blame",
    "add",
    "ls-files",
    "grep",
    "rev-parse",
    "describe",
    "shortlog",
    "branch",
    "commit",
];

fn git_asks(args: &[String]) -> bool {
    let mut rest = args.iter();
    let sub = loop {
        match rest.next().map(String::as_str) {
            None => return false,
            Some("--no-pager" | "-P") => {}
            Some("-C") => {
                rest.next();
            }
            // any other option in front can set what git runs
            Some(a) if a.starts_with('-') => return true,
            Some(a) => break a,
        }
    };
    let flags: Vec<&str> = rest.map(String::as_str).collect();
    !GIT_KEEPS.contains(&sub)
        || flags.iter().any(|a| a.starts_with("--output"))
        || (sub == "commit" && flags.contains(&"--amend"))
        || (sub == "branch"
            && flags.iter().any(|a| {
                matches!(
                    *a,
                    "-d" | "-D" | "-f" | "-m" | "-M" | "-C" | "--delete" | "--force" | "--move"
                )
            }))
}
