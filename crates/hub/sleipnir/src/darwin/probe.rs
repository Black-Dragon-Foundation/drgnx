//! What a Mac runner reports about itself, and the Mac contract: macOS 15 or newer on Apple silicon, a root-owned
//! `sandbox-exec`, the standard (non-admin) account `drgnx-runner` (another account or an administrator only as the
//! user allowed at `runner add`, [`Allow`]; root never), the Command Line Tools with any Xcode licence accepted, `mise` from
//! Homebrew (the project's toolchains go into the root through it), and 40 GB free on the runner root's volume. Everything is read once into a [`Raw`] (the live read, [`read`], on macOS only);
//! [`facts`], [`features`] and [`contract`] are pure.

use crate::proto::{Facts, Missing};

/// Free space the runner root's volume needs, in GB.
pub const MIN_DISK_GB: u64 = 40;
/// The oldest macOS a runner takes.
pub const MIN_MACOS: u32 = 15;
/// The account a Mac runner runs as unless the user allows their own (`--allow-own-account`).
pub const RUNNER_ACCOUNT: &str = "drgnx-runner";

/// What the user allowed at `runner add` beyond the dedicated standard account: another account
/// (`--allow-own-account`), an administrator (`--allow-admin`). Root is never allowed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Allow {
    pub own_account: bool,
    pub admin: bool,
}

/// How long each command of a reading may take.
pub const TOOL_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// What one command of the reading gave. That it is not there and that it did not answer in time are two facts: the
/// first is a lack, the second says nothing of the machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Answer {
    /// What it printed.
    Said(String),
    /// It is not there, or it ended with an error.
    #[default]
    Failed,
    /// It gave no answer in [`TOOL_LIMIT`].
    Late,
}

impl Answer {
    /// What it printed; empty when it printed nothing to read. [`Raw::unanswered`] is asked first: a late answer is
    /// never judged by its text.
    pub fn text(&self) -> &str {
        match self {
            Answer::Said(text) => text,
            Answer::Failed | Answer::Late => "",
        }
    }

    pub fn is_late(&self) -> bool {
        matches!(self, Answer::Late)
    }
}

impl From<&str> for Answer {
    fn from(text: &str) -> Answer {
        Answer::Said(text.into())
    }
}

impl From<String> for Answer {
    fn from(text: String) -> Answer {
        Answer::Said(text)
    }
}

/// The commands whose answer only informs: no part of the contract and no need of a job reads it.
const INFORMATIVE: [&str; 3] = [
    "sysctl -n hw.perflevel0.logicalcpu",
    "sysctl -n hw.perflevel1.logicalcpu",
    "pmset -g batt",
];
/// The commands whose answers make the identity of what a build uses.
const IDENTITY: [&str; 5] = [
    "/usr/bin/sw_vers -productVersion",
    "/usr/bin/xcode-select -p",
    "/usr/bin/clang --version",
    "pkgutil --pkg-info=com.apple.pkg.CLTools_Executables",
    "brew list --versions",
];

/// The machine as read, before any judgement: each command's answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Raw {
    /// `sw_vers -productVersion`: `15.6`.
    pub product_version: Answer,
    /// `sysctl -n hw.optional.arm64`: `1` on Apple silicon, also under Rosetta.
    pub arm64: Answer,
    /// `hw.ncpu`, `hw.perflevel0.logicalcpu`, `hw.perflevel1.logicalcpu`: all, performance and efficiency cores.
    pub ncpu: Answer,
    pub perf_cores: Answer,
    pub eff_cores: Answer,
    /// `hw.memsize`, in bytes.
    pub memsize: Answer,
    /// Free bytes on the runner root's volume (`statvfs`).
    pub disk_free: u64,
    /// `pmset -g batt`.
    pub batt: Answer,
    /// `kern.bootsessionuuid`: the boot id (the own-machine refusal compares it with the hub's).
    pub boot_session: Answer,
    /// `id -un`: the account the runner runs as.
    pub user: Answer,
    /// `dseditgroup -o checkmember admin`: `yes <user> is a member of admin` or `no …`.
    pub admin: Answer,
    /// `/usr/bin/sandbox-exec` checked as only root can change it: `None` when it passed, else why not.
    pub sandbox_exec: Option<String>,
    /// `xcode-select -p`: the developer dir.
    pub developer_dir: Answer,
    /// `getconf DARWIN_USER_DIR`: the account's per-user folder (`/var/folders/xx/yyy/0/`); a job's profile reads and
    /// writes its parent.
    pub darwin_user_dir: Answer,
    /// `/usr/bin/clang --version`, stdout and stderr together: a licence not accepted shows here.
    pub clang: Answer,
    /// `pkgutil --pkg-info=com.apple.pkg.CLTools_Executables`: the Command Line Tools' version.
    pub clt: Answer,
    /// `brew --prefix`, and `brew list --versions` (one call per probe).
    pub brew_prefix: Answer,
    pub brew_versions: Answer,
    /// The user's `mise` (empty: none), and the toolchain records under the root (`tools::installed`).
    pub mise: String,
    pub tools: Vec<String>,
    /// The text of each record in [`Raw::tools`]: what the pin really gave.
    pub tool_records: String,
    /// When this reading was made, in seconds since the epoch.
    pub read_at: u64,
    /// The commands whose answer is an earlier reading's ([`Raw::keep_answered`]), each with that reading's time.
    pub kept: std::collections::BTreeMap<&'static str, u64>,
}

impl Raw {
    /// Each command's answer, by the command as the user would type it.
    fn answers(&self) -> [(&'static str, &Answer); 16] {
        [
            ("/usr/bin/sw_vers -productVersion", &self.product_version),
            ("sysctl -n hw.optional.arm64", &self.arm64),
            ("sysctl -n hw.ncpu", &self.ncpu),
            ("sysctl -n hw.perflevel0.logicalcpu", &self.perf_cores),
            ("sysctl -n hw.perflevel1.logicalcpu", &self.eff_cores),
            ("sysctl -n hw.memsize", &self.memsize),
            ("pmset -g batt", &self.batt),
            ("sysctl -n kern.bootsessionuuid", &self.boot_session),
            ("/usr/bin/id -un", &self.user),
            ("dseditgroup -o checkmember admin", &self.admin),
            ("/usr/bin/xcode-select -p", &self.developer_dir),
            ("getconf DARWIN_USER_DIR", &self.darwin_user_dir),
            ("/usr/bin/clang --version", &self.clang),
            (
                "pkgutil --pkg-info=com.apple.pkg.CLTools_Executables",
                &self.clt,
            ),
            ("brew --prefix", &self.brew_prefix),
            ("brew list --versions", &self.brew_versions),
        ]
    }

    fn answers_mut(&mut self) -> [(&'static str, &mut Answer); 16] {
        [
            (
                "/usr/bin/sw_vers -productVersion",
                &mut self.product_version,
            ),
            ("sysctl -n hw.optional.arm64", &mut self.arm64),
            ("sysctl -n hw.ncpu", &mut self.ncpu),
            ("sysctl -n hw.perflevel0.logicalcpu", &mut self.perf_cores),
            ("sysctl -n hw.perflevel1.logicalcpu", &mut self.eff_cores),
            ("sysctl -n hw.memsize", &mut self.memsize),
            ("pmset -g batt", &mut self.batt),
            ("sysctl -n kern.bootsessionuuid", &mut self.boot_session),
            ("/usr/bin/id -un", &mut self.user),
            ("dseditgroup -o checkmember admin", &mut self.admin),
            ("/usr/bin/xcode-select -p", &mut self.developer_dir),
            ("getconf DARWIN_USER_DIR", &mut self.darwin_user_dir),
            ("/usr/bin/clang --version", &mut self.clang),
            (
                "pkgutil --pkg-info=com.apple.pkg.CLTools_Executables",
                &mut self.clt,
            ),
            ("brew --prefix", &mut self.brew_prefix),
            ("brew list --versions", &mut self.brew_versions),
        ]
    }

    /// The commands that gave no answer in time and whose answer the contract or a project's needs read.
    fn unanswered(&self) -> Vec<&'static str> {
        self.answers()
            .into_iter()
            .filter(|(command, answer)| answer.is_late() && !INFORMATIVE.contains(command))
            .map(|(command, _)| command)
            .collect()
    }

    /// Takes BEFORE's answer for each command that gave none this time, and notes the time of the reading it is from.
    pub fn keep_answered(&mut self, before: &Raw) {
        let mut kept = std::collections::BTreeMap::new();
        for ((command, now), (_, was)) in self.answers_mut().into_iter().zip(before.answers()) {
            if now.is_late() && !was.is_late() {
                *now = was.clone();
                kept.insert(
                    command,
                    before.kept.get(command).copied().unwrap_or(before.read_at),
                );
            }
        }
        self.kept = kept;
    }
}

/// Whether USER is an administrator, as ASK says for a name. A user that is not known is not asked about: the answer
/// is then the user's own (late, or failed), and no reading of an empty name is taken for one.
pub fn admin_answer(user: &Answer, ask: impl FnOnce(&str) -> Answer) -> Answer {
    match user {
        Answer::Said(name) => ask(name),
        unknown => unknown.clone(),
    }
}

/// `15.6.1` → (15, 6); none when unreadable.
pub fn parse_version(v: &str) -> Option<(u32, u32)> {
    let mut it = v.trim().split('.');
    let major = it.next()?.parse().ok()?;
    let minor = it.next().map_or(Some(0), |m| m.parse().ok())?;
    Some((major, minor))
}

fn num(s: &str) -> u64 {
    s.trim().parse().unwrap_or(0)
}

/// Whether `pmset -g batt` shows a battery (a laptop).
pub fn has_battery(batt: &str) -> bool {
    batt.contains("InternalBattery")
}

/// Whether `pmset -g batt` says the Mac draws from mains power (a desktop always does).
pub fn on_ac(batt: &str) -> bool {
    !has_battery(batt) || batt.contains("'AC Power'")
}

/// The features of `brew list --versions`: `gnutls 3.8.4 3.8.5` → `brew:gnutls` (any version: what a project's
/// `runners.mac-tools` asks) and `brew:gnutls@3.8` (the newest version installed, major and minor; none for a
/// name without a dotted version).
pub fn brew_features(list: &str) -> Vec<String> {
    let mut out: Vec<String> = list
        .lines()
        .flat_map(|l| {
            let mut w = l.split_whitespace();
            let Some(name) = w.next() else {
                return vec![];
            };
            let mut f = vec![format!("brew:{name}")];
            if let Some(((major, minor), _)) =
                w.filter_map(|v| parse_version(v).map(|p| (p, v))).max()
            {
                f.push(format!("brew:{name}@{major}.{minor}"));
            }
            f
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Whether the Command Line Tools answer: a developer dir, and a `clang` that runs (not the licence refusal).
pub fn clt_ok(raw: &Raw) -> bool {
    !raw.developer_dir.text().trim().is_empty() && raw.clang.text().contains("clang version")
}

/// Whether `clang` refused for an Xcode licence not yet accepted.
fn licence_pending(clang: &str) -> bool {
    clang.contains("license")
}

/// The facts a Mac reports (the protocol's `Facts`; the Linux-only fields are false or empty).
pub fn facts(raw: &Raw) -> Facts {
    Facts {
        arch: "aarch64".into(),
        os: format!("macos {}", raw.product_version.text().trim()),
        cores: num(raw.ncpu.text()) as u32,
        mem_mib: num(raw.memsize.text()) / (1024 * 1024),
        disk_free_gb: raw.disk_free / 1_000_000_000,
        podman_version: String::new(),
        linger: true,
        landlock_abi: 0,
        graphical: false,
        battery: has_battery(raw.batt.text()),
        swap_max_settable: false,
        cpuset_by_systemd: false,
        net: Vec::new(),
        // APFS clones; the pool's own probe tells (`sync::share::probe`) when the runner folder is elsewhere
        share: forseti::share::ShareFacts {
            reflink: true,
            overlay: false,
            stack_max: 0,
        },
        // a Mac runner never traces
        key_facts: Default::default(),
        // a Mac runner makes no per-unit view (a Linux mount namespace)
        view: false,
        view_digest: String::new(),
    }
}

/// The features a Mac advertises: `arch:aarch64`, `host-jobs`, `xcode-clt` when the tools answer, the Homebrew
/// packages with their versions, and `tool:NAME@VER` for each toolchain installed into the root. An account taken by an
/// allowance says so: `account:admin`, `account:own` (the runner list shows what that exposes).
pub fn features(raw: &Raw) -> Vec<String> {
    // APFS clones files (`clonefile`)
    let mut f = vec![
        "arch:aarch64".to_string(),
        "host-jobs".to_string(),
        "fs-clone".to_string(),
    ];
    if clt_ok(raw) {
        f.push("xcode-clt".into());
    }
    if is_admin(raw) {
        f.push("account:admin".into());
    }
    if !raw.user.is_late() && raw.user.text().trim() != RUNNER_ACCOUNT {
        f.push("account:own".into());
    }
    f.extend(brew_features(raw.brew_versions.text()));
    f.extend(super::tools::features(&raw.tools));
    f.extend(identity(raw));
    f
}

/// The [`forseti::MAC_ID`] feature: the identity of what a build on this Mac uses (the system, the developer dir,
/// `clang`, the Command Line Tools, the Homebrew packages and the root's toolchains). None when the Mac does not report
/// its Command Line Tools version: the hub then records no pass of a Mac stage. None too while one of its parts is an
/// earlier reading's, or its command failed: the tools may have changed since, and no pass is recorded under an identity
/// nobody read. (A Mac without Homebrew has answered: it has no package.)
fn identity(raw: &Raw) -> Option<String> {
    let unread = raw.answers().into_iter().any(|(command, answer)| {
        IDENTITY.contains(&command)
            && (raw.kept.contains_key(command) || !matches!(answer, Answer::Said(_)))
    });
    if unread {
        return None;
    }
    let clt = raw
        .clt
        .text()
        .lines()
        .find_map(|l| l.strip_prefix("version:"))?
        .trim();
    if clt.is_empty() || !clt_ok(raw) {
        return None;
    }
    let mut tools = raw.tools.clone();
    tools.sort();
    let text = [
        raw.product_version.text().trim(),
        raw.developer_dir.text().trim(),
        raw.clang.text().trim(),
        clt,
        raw.brew_versions.text().trim(),
        &tools.join("\n"),
        &raw.tool_records,
    ]
    .join("\0");
    Some(format!(
        "{}{}",
        forseti::MAC_ID,
        forseti::passkey::entry_hash(&text)
    ))
}

/// Whether the account is an administrator (`dseditgroup` said anything but `no …`).
fn is_admin(raw: &Raw) -> bool {
    !raw.admin.is_late() && !raw.admin.text().trim_start().starts_with("no ")
}

/// The Mac contract: every item the machine lacks, each with its fix; none missing gives the facts. A command that gave
/// no answer in time is an item of its own, marked late: what it reads is not judged, so it is never called lacking.
pub fn contract(raw: &Raw, allow: Allow) -> Result<Facts, Vec<Missing>> {
    let mut missing = vec![];
    let mut miss = |what: &str, fix: &str| {
        missing.push(Missing {
            what: what.into(),
            fix: fix.into(),
            late: false,
        })
    };
    match parse_version(raw.product_version.text()) {
        _ if raw.product_version.is_late() => {}
        Some((major, _)) if major >= MIN_MACOS => {}
        _ => miss(
            &format!(
                "macOS {MIN_MACOS} or newer (this Mac runs {:?})",
                raw.product_version.text().trim()
            ),
            "refused: update macOS (System Settings, General, Software Update)",
        ),
    }
    if !raw.arm64.is_late() && raw.arm64.text().trim() != "1" {
        miss(
            "a Mac with Apple silicon",
            "refused: Intel Macs are not runners",
        );
    }
    if let Some(why) = &raw.sandbox_exec {
        miss(
            &format!("a root-owned /usr/bin/sandbox-exec ({why})"),
            "refused: jobs never run without Seatbelt",
        );
    }
    const CREATE: &str = "create a standard account `drgnx-runner` (System Settings, Users & Groups), allow it in \
                          Remote Login, and add the hub's key to its ~/.ssh/authorized_keys";
    let user = raw.user.text().trim();
    if user == "root" {
        miss("an account other than root for the runner", CREATE);
    } else if !raw.user.is_late() {
        if is_admin(raw) && !allow.admin {
            miss(
                "a standard (non-admin) account for the runner",
                &format!(
                    "{CREATE}; or, to run jobs as this administrator, add the runner with --allow-admin: the account can \
                     gain root through sudo with its password and through admin authorisation prompts (the sandbox \
                     still applies to every job)"
                ),
            );
        }
        if user != RUNNER_ACCOUNT && !allow.own_account {
            miss(
                &format!("the runner's own account `{RUNNER_ACCOUNT}` (this is `{user}`)"),
                &format!(
                    "{CREATE}; or, to run jobs as `{user}`, add the runner with --allow-own-account: that account's \
                     home, keychain and privacy (TCC) grants are reachable by file permissions (the sandbox still \
                     applies to every job)"
                ),
            );
        }
    }
    if licence_pending(raw.clang.text()) {
        miss(
            "the Xcode licence accepted",
            "run `sudo xcodebuild -license accept` in your own account",
        );
    } else if !raw.developer_dir.is_late() && !raw.clang.is_late() && !clt_ok(raw) {
        miss(
            "the Command Line Tools",
            "run `xcode-select --install` in your own account",
        );
    }
    if raw.mise.trim().is_empty() {
        miss(
            "mise, from Homebrew (the project's toolchains are installed through it)",
            "run `brew install mise` in your own account",
        );
    }
    let free = raw.disk_free / 1_000_000_000;
    if free < MIN_DISK_GB {
        miss(
            &format!("{MIN_DISK_GB} GB free on the runner folder's volume ({free} GB)"),
            "free space on that volume",
        );
    }
    missing.extend(raw.unanswered().into_iter().map(|command| Missing {
        what: format!(
            "an answer from `{command}` (none in {} s: what it reads is not known to be missing)",
            TOOL_LIMIT.as_secs()
        ),
        fix: "none: the Mac is asked again, and `runner add` can be run again".into(),
        late: true,
    }));
    if missing.is_empty() {
        Ok(facts(raw))
    } else {
        Err(missing)
    }
}

/// The machine read now: one call to each tool, in the runner account. ROOT is the runner folder (its volume's free
/// space).
#[cfg(all(target_os = "macos", feature = "runner"))]
pub fn read(b: &saman::Blocking, root: &std::path::Path) -> Raw {
    use crate::linux::run::limited;
    // a command that takes this long is said in the log, with its time
    const SLOW_S: f64 = 5.0;
    // Homebrew's own download of its package index is off: the runner's account can't write Homebrew's folder, and
    // `brew list` then ends with an error
    const QUIET: [(&str, &str); 2] = [
        ("HOMEBREW_NO_INSTALL_FROM_API", "1"),
        ("HOMEBREW_NO_AUTO_UPDATE", "1"),
    ];
    // every answer that does not count and every slow one is logged with its command and its time, so a Mac whose tools
    // are slow says which; WANT gives the text of an answer, or none for one that does not count
    let ask = |prog: &str, args: &[&str], want: &dyn Fn(&draugr::run::Output) -> Option<String>| {
        let started = stund::Instant::now();
        let got = limited(b, std::path::Path::new(prog), args, &QUIET, TOOL_LIMIT);
        let took = started.elapsed().as_secs_f64();
        let command = format!("{prog} {}", args.join(" "));
        match got {
            Ok(o) => match want(&o) {
                Some(text) => {
                    if took >= SLOW_S {
                        annall::eline!("sleipnir serve: `{command}` answered after {took:.1} s");
                    }
                    Answer::Said(text)
                }
                None => {
                    let said = String::from_utf8_lossy(&o.stderr);
                    annall::eline!(
                        "sleipnir serve: `{command}` ended with {} after {took:.1} s: {}",
                        o.status,
                        said.lines().next().unwrap_or("it said nothing")
                    );
                    Answer::Failed
                }
            },
            Err(e) if e.kind() == villa::Kind::Timeout => {
                annall::eline!("sleipnir serve: no answer from `{command}` after {took:.1} s");
                Answer::Late
            }
            Err(e) => {
                annall::eline!("sleipnir serve: `{command}`: {}", e.message());
                Answer::Failed
            }
        }
    };
    let out = |prog: &str, args: &[&str]| {
        ask(prog, args, &|o| {
            o.status
                .success()
                .then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
        })
    };
    let both = |prog: &str, args: &[&str]| {
        ask(prog, args, &|o| {
            Some(format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ))
        })
    };
    let sysctl = |name: &str| out("/usr/sbin/sysctl", &["-n", name]);
    let disk_free = rustix::fs::statvfs(root)
        .map(|s| s.f_bavail * s.f_frsize)
        .unwrap_or(0);
    let brew = ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"]
        .into_iter()
        .find(|p| eitri::fs::is_file(b, p));
    let user = out("/usr/bin/id", &["-un"]);
    Raw {
        product_version: out("/usr/bin/sw_vers", &["-productVersion"]),
        arm64: sysctl("hw.optional.arm64"),
        ncpu: sysctl("hw.ncpu"),
        perf_cores: sysctl("hw.perflevel0.logicalcpu"),
        eff_cores: sysctl("hw.perflevel1.logicalcpu"),
        memsize: sysctl("hw.memsize"),
        disk_free,
        batt: out("/usr/bin/pmset", &["-g", "batt"]),
        boot_session: sysctl("kern.bootsessionuuid"),
        user: user.clone(),
        admin: admin_answer(&user, |name| {
            both(
                "/usr/sbin/dseditgroup",
                &["-o", "checkmember", "-m", name, "admin"],
            )
        }),
        sandbox_exec: gleipnir::backend::macos::find(b).err().map(|r| r.message),
        developer_dir: out("/usr/bin/xcode-select", &["-p"]),
        darwin_user_dir: out("/usr/bin/getconf", &["DARWIN_USER_DIR"]),
        clang: both("/usr/bin/clang", &["--version"]),
        clt: out(
            "/usr/sbin/pkgutil",
            &["--pkg-info=com.apple.pkg.CLTools_Executables"],
        ),
        // no Homebrew: it has nothing installed, which is an answer
        brew_prefix: brew.map_or_else(|| "".into(), |b| out(b, &["--prefix"])),
        brew_versions: brew.map_or_else(|| "".into(), |b| out(b, &["list", "--versions"])),
        mise: super::tools::find_mise(b)
            .map(|m| m.display().to_string())
            .unwrap_or_default(),
        tools: super::tools::installed(b, root),
        tool_records: super::tools::record_texts(b, root),
        read_at: stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        kept: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Mac mini as the runner account sees it: macOS 15.6, 10 cores, 32 GB, no battery, the tools in place.
    fn mini() -> Raw {
        Raw {
            product_version: "15.6\n".into(),
            arm64: "1".into(),
            ncpu: "10".into(),
            perf_cores: "4".into(),
            eff_cores: "6".into(),
            memsize: "34359738368".into(),
            disk_free: 200_000_000_000,
            batt: "Now drawing from 'AC Power'\n".into(),
            boot_session: "6A1D2C3B-0000-4000-8000-00000000AB12".into(),
            user: "drgnx-runner\n".into(),
            admin: "no drgnx-runner is NOT a member of admin\n".into(),
            sandbox_exec: None,
            developer_dir: "/Library/Developer/CommandLineTools".into(),
            darwin_user_dir: "/var/folders/6m/g3m822tx5754yy400ffqz8km0000gp/0/".into(),
            clang: "Apple clang version 17.0.0 (clang-1700.0.13.5)\nTarget: arm64-apple-darwin24.6.0\n".into(),
            clt: "package-id: com.apple.pkg.CLTools_Executables\nversion: 16.4.0.0.1.1747106510\ninstall-time: 1750000000\n".into(),
            brew_prefix: "/opt/homebrew".into(),
            brew_versions: "gnutls 3.8.4 3.8.10\nautoconf 2.72\ntexinfo 7.2\nlibgccjit 15.1.0\nweird HEAD-abc\n"
                .into(),
            mise: "/opt/homebrew/bin/mise".into(),
            tools: vec!["rust@1.95.json".into()],
            tool_records: "{\"path\":[\"/r/rust/1.95.0/bin\"]}".into(),
            read_at: 0,
            kept: Default::default(),
        }
    }

    /// [D] A Mac that meets the contract: its facts (macOS version, cores, memory in MiB, disk in GB, no battery) and
    /// features (arch, host jobs, the Command Line Tools, each Homebrew package by name and at its newest major.minor,
    /// each toolchain in the root).
    #[test]
    fn a_mac_that_meets_the_contract_reports_its_facts() {
        let f = contract(&mini(), Allow::default()).unwrap();
        assert_eq!(f.os, "macos 15.6");
        assert_eq!(f.arch, "aarch64");
        assert_eq!(f.cores, 10);
        assert_eq!(f.mem_mib, 32_768);
        assert_eq!(f.disk_free_gb, 200);
        assert!(!f.battery);
        assert!(f.linger);
        let named: Vec<String> = features(&mini())
            .into_iter()
            .filter(|f| !f.starts_with(forseti::MAC_ID))
            .collect();
        assert_eq!(
            named,
            vec![
                "arch:aarch64",
                "host-jobs",
                "fs-clone",
                "xcode-clt",
                "brew:autoconf",
                "brew:autoconf@2.72",
                "brew:gnutls",
                "brew:gnutls@3.8",
                "brew:libgccjit",
                "brew:libgccjit@15.1",
                "brew:texinfo",
                "brew:texinfo@7.2",
                "brew:weird",
                "tool:rust@1.95",
            ]
        );
    }

    /// The `mac-id:` feature of RAW, if it offers one.
    fn id_of(raw: &Raw) -> Option<String> {
        features(raw)
            .into_iter()
            .find(|f| f.starts_with(forseti::MAC_ID))
    }

    /// [D] pure: two Macs offer one identity only with the same system, tools and packages; a Mac that does not report
    /// its Command Line Tools version offers none, and meets the contract as before.
    #[test]
    fn a_macs_identity_is_its_system_and_tools() {
        let id = id_of(&mini()).expect("an identity");
        let same = Raw {
            clt: mini().clt.text().replace("1750000000", "1760000000").into(),
            boot_session: "other".into(),
            disk_free: 1,
            ..mini()
        };
        assert_eq!(id_of(&same).as_ref(), Some(&id));
        for other in [
            Raw {
                product_version: "15.7\n".into(),
                ..mini()
            },
            Raw {
                clt: mini().clt.text().replace("16.4.0", "16.3.0").into(),
                ..mini()
            },
            Raw {
                clang: mini().clang.text().replace("17.0.0", "16.0.0").into(),
                ..mini()
            },
            Raw {
                brew_versions: "gnutls 3.8.4\n".into(),
                ..mini()
            },
            Raw {
                tools: vec!["rust@1.96.json".into()],
                ..mini()
            },
            // the same pin, got at another patch level
            Raw {
                tool_records: "{\"path\":[\"/r/rust/1.95.1/bin\"]}".into(),
                ..mini()
            },
        ] {
            assert_ne!(id_of(&other).expect("an identity"), id);
        }
        let silent = Raw {
            clt: Answer::Failed,
            ..mini()
        };
        assert_eq!(id_of(&silent), None);
        assert!(contract(&silent, Allow::default()).is_ok());
    }

    /// [D] Every item a Mac lacks is in the refusal, each with its fix: an old macOS, an Intel Mac, a sandbox-exec
    /// anyone could change, an admin account, no Command Line Tools, no `mise`, too little disk.
    #[test]
    fn the_contract_lists_everything_missing() {
        let raw = Raw {
            product_version: "14.7".into(),
            arm64: "0".into(),
            sandbox_exec: Some("owned by uid 501".into()),
            admin: "yes alice is a member of admin".into(),
            developer_dir: Answer::Failed,
            clang: "xcode-select: note: no developer tools were found".into(),
            disk_free: 12_000_000_000,
            mise: String::new(),
            ..mini()
        };
        let missing = contract(&raw, Allow::default()).unwrap_err();
        let whats: Vec<&str> = missing.iter().map(|m| m.what.as_str()).collect();
        assert_eq!(missing.len(), 7, "{whats:?}");
        for (i, want) in [
            "macOS 15",
            "Apple silicon",
            "sandbox-exec (owned by uid 501)",
            "standard (non-admin)",
            "Command Line Tools",
            "mise, from Homebrew",
            "40 GB free on the runner folder's volume (12 GB)",
        ]
        .iter()
        .enumerate()
        {
            assert!(whats[i].contains(want), "{want}: {whats:?}");
            assert!(!missing[i].fix.is_empty());
        }
        assert!(missing[3].fix.contains("drgnx-runner"));
        assert!(missing[4].fix.contains("xcode-select --install"));
        assert!(missing[5].fix.contains("brew install mise"));
    }

    /// [D] The account: `drgnx-runner` (standard) is taken; another standard account is refused, naming
    /// `--allow-own-account` and what it exposes, and taken with it; an administrator is refused even with that flag,
    /// naming `--allow-admin` and what it exposes, and taken with it; root is refused whatever is allowed. An account
    /// taken by an allowance says so in its features.
    #[test]
    fn the_account_is_drgnx_runner_unless_the_user_allows_another() {
        let none = Allow::default();
        let own = Allow {
            own_account: true,
            admin: false,
        };
        let admin = Allow {
            own_account: false,
            admin: true,
        };
        let both = Allow {
            own_account: true,
            admin: true,
        };
        let f = features(&mini());
        assert!(!f.iter().any(|f| f.starts_with("account:")), "{f:?}");

        let alice = Raw {
            user: "alice".into(),
            admin: "no alice is NOT a member of admin".into(),
            ..mini()
        };
        let m = contract(&alice, none).unwrap_err();
        assert_eq!(m.len(), 1, "{m:?}");
        assert!(
            m[0].what.contains("drgnx-runner") && m[0].what.contains("alice"),
            "{m:?}"
        );
        assert!(m[0].fix.contains("--allow-own-account"), "{m:?}");
        assert!(
            m[0].fix.contains("keychain") && m[0].fix.contains("TCC"),
            "{m:?}"
        );
        assert!(contract(&alice, own).is_ok());
        assert!(features(&alice).contains(&"account:own".to_string()));

        let admin_raw = Raw {
            admin: "yes drgnx-runner is a member of admin".into(),
            ..mini()
        };
        for a in [none, own] {
            let m = contract(&admin_raw, a).unwrap_err();
            assert_eq!(m.len(), 1, "{m:?}");
            assert!(m[0].what.contains("non-admin"), "{m:?}");
            assert!(
                m[0].fix.contains("--allow-admin") && m[0].fix.contains("sudo"),
                "{m:?}"
            );
        }
        assert!(contract(&admin_raw, admin).is_ok());
        assert!(features(&admin_raw).contains(&"account:admin".to_string()));
        // the user's own administrator account: both allowances
        let own_admin = Raw {
            user: "alice".into(),
            admin: "yes alice is a member of admin".into(),
            ..mini()
        };
        assert_eq!(contract(&own_admin, admin).unwrap_err().len(), 1);
        assert!(contract(&own_admin, both).is_ok());

        let root = Raw {
            user: "root".into(),
            admin: "yes root is a member of admin".into(),
            ..mini()
        };
        let m = contract(&root, both).unwrap_err();
        assert_eq!(m.len(), 1, "{m:?}");
        assert!(m[0].what.contains("root"), "{m:?}");
        assert!(!m[0].fix.contains("--allow"), "{m:?}");
    }

    /// [D] A full Xcode whose licence is not accepted: `clang` refuses, the contract names the licence (not the tools),
    /// and no `xcode-clt` feature is advertised.
    #[test]
    fn an_xcode_licence_not_accepted_is_its_own_item() {
        let raw = Raw {
            developer_dir: "/Applications/Xcode.app/Contents/Developer".into(),
            clang: "You have not agreed to the Xcode license agreements. Please run 'sudo xcodebuild -license' \
                    from within a Terminal window to review and agree to the Xcode and Apple SDKs license.\n"
                .into(),
            ..mini()
        };
        let missing = contract(&raw, Allow::default()).unwrap_err();
        assert_eq!(missing.len(), 1);
        assert!(missing[0].what.contains("licence"));
        assert!(missing[0].fix.contains("xcodebuild -license accept"));
        assert!(!features(&raw).contains(&"xcode-clt".to_string()));
    }

    /// [D] `pmset -g batt` of a laptop on battery, on mains, and of a desktop.
    #[test]
    fn power_from_pmset() {
        let on_batt =
            "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=123)\t81%; discharging;";
        let plugged = "Now drawing from 'AC Power'\n -InternalBattery-0 (id=123)\t100%; charged;";
        assert!(has_battery(on_batt) && !on_ac(on_batt));
        assert!(has_battery(plugged) && on_ac(plugged));
        assert!(!has_battery(mini().batt.text()) && on_ac(mini().batt.text()));
    }

    /// [D] Versions: `15.6.1`, `26`, and what is not one.
    #[test]
    fn versions() {
        assert_eq!(parse_version("15.6.1"), Some((15, 6)));
        assert_eq!(parse_version("26"), Some((26, 0)));
        assert_eq!(parse_version("HEAD-abc"), None);
        assert_eq!(parse_version(""), None);
    }

    /// [D] The live read on any Mac: a whole `Raw` (the machine's facts are there), and the contract judges it
    /// either way, every missing item with its fix. Which items a Mac lacks (the runner account, mise, free space)
    /// depends on how it is set up, so this row asserts none of them: the contract's own rows run on fixtures, and a
    /// set-up runner account's passing contract is the rt-macrunner rows' (`runner add`).
    #[cfg(all(target_os = "macos", feature = "runner"))]
    #[test]
    fn the_live_read_is_whole() {
        let raw = saman::entry(|b| read(b, std::path::Path::new("/"))).unwrap();
        assert!(
            parse_version(raw.product_version.text()).is_some(),
            "{raw:?}"
        );
        assert_eq!(raw.arm64.text(), "1");
        assert!(num(raw.ncpu.text()) > 0 && num(raw.memsize.text()) > 0 && raw.disk_free > 0);
        assert!(raw.boot_session.text().len() >= 32, "{raw:?}");
        assert!(!raw.user.text().is_empty(), "{raw:?}");
        if let Err(m) = contract(&raw, Allow::default()) {
            assert!(
                m.iter().all(|m| !m.what.is_empty() && !m.fix.is_empty()),
                "{m:?}"
            );
        }
    }

    /// [D] A command that gave no answer in time says nothing of the machine: the contract names the command and the
    /// time, marks the item as late, and never says that the machine lacks what the command reads.
    #[test]
    fn an_unanswered_command_is_named_and_is_no_lack() {
        for (command, raw) in [
            (
                "/usr/bin/clang --version",
                Raw {
                    clang: Answer::Late,
                    ..mini()
                },
            ),
            (
                "/usr/bin/xcode-select -p",
                Raw {
                    developer_dir: Answer::Late,
                    ..mini()
                },
            ),
            (
                "/usr/bin/sw_vers -productVersion",
                Raw {
                    product_version: Answer::Late,
                    ..mini()
                },
            ),
            (
                "/usr/bin/id -un",
                Raw {
                    user: Answer::Late,
                    ..mini()
                },
            ),
            (
                "dseditgroup -o checkmember admin",
                Raw {
                    admin: Answer::Late,
                    ..mini()
                },
            ),
            (
                "brew list --versions",
                Raw {
                    brew_versions: Answer::Late,
                    ..mini()
                },
            ),
        ] {
            let m = contract(&raw, Allow::default()).expect_err(command);
            assert_eq!(m.len(), 1, "{command}: {m:?}");
            assert!(m[0].late, "{command}: {m:?}");
            assert!(
                m[0].what.contains(command) && m[0].what.contains("30 s"),
                "{command}: {m:?}"
            );
        }
        // what was read as absent is still a lack, beside what gave no answer
        let raw = Raw {
            clang: Answer::Late,
            mise: String::new(),
            ..mini()
        };
        let m = contract(&raw, Allow::default()).unwrap_err();
        let late: Vec<bool> = m.iter().map(|m| m.late).collect();
        assert_eq!(late, [false, true], "{m:?}");
    }

    /// [D] A running serve keeps the last answer of a command that gives none, with the time of that reading; it keeps
    /// no identity of an earlier reading, so no pass is recorded under one.
    #[test]
    fn an_unanswered_command_keeps_its_last_answer() {
        let first = Raw {
            read_at: 100,
            ..mini()
        };
        let silent = |read_at| Raw {
            clang: Answer::Late,
            clt: Answer::Late,
            read_at,
            ..mini()
        };
        let mut second = silent(200);
        second.keep_answered(&first);
        assert_eq!(contract(&second, Allow::default()).map(|f| f.cores), Ok(10));
        assert!(features(&second).contains(&"xcode-clt".to_string()));
        assert_eq!(second.clang, first.clang);
        assert_eq!(second.kept.get("/usr/bin/clang --version"), Some(&100));
        assert_eq!(id_of(&second), None);
        // kept twice: still the time of the reading that answered
        let mut third = silent(300);
        third.keep_answered(&second);
        assert_eq!(third.kept.get("/usr/bin/clang --version"), Some(&100));
        // a new answer ends it
        let mut fourth = Raw {
            read_at: 400,
            ..mini()
        };
        fourth.keep_answered(&third);
        assert!(fourth.kept.is_empty() && id_of(&fourth).is_some());
        // with no answer before, there is nothing to keep
        let mut alone = silent(200);
        alone.keep_answered(&silent(100));
        assert_eq!(alone.clang, Answer::Late);
    }

    /// [D] A command of the identity that failed gives none: a failed `brew list` would else read as "no package", the
    /// same before and after an upgrade. A Mac without Homebrew has answered, and has one.
    #[test]
    fn a_failed_command_gives_no_identity() {
        let failed = Raw {
            brew_versions: Answer::Failed,
            ..mini()
        };
        assert_eq!(id_of(&failed), None);
        assert!(contract(&failed, Allow::default()).is_ok());
        let no_brew = Raw {
            brew_versions: "".into(),
            ..mini()
        };
        assert!(id_of(&no_brew).is_some());
    }

    /// [D] Whether the account is an administrator is asked only of a user that is known: a late `id -un` gives a late
    /// answer, and a serve then keeps both of its last reading, with no false lack.
    #[test]
    fn an_unknown_user_is_not_asked_about() {
        for unknown in [Answer::Late, Answer::Failed] {
            let got = admin_answer(&unknown, |name| panic!("asked about {name:?}"));
            assert_eq!(got, unknown);
        }
        let got = admin_answer(&"drgnx-runner".into(), |name| name.into());
        assert_eq!(got, "drgnx-runner".into());

        let mut silent = Raw {
            user: Answer::Late,
            admin: admin_answer(&Answer::Late, |_| Answer::Failed),
            read_at: 200,
            ..mini()
        };
        silent.keep_answered(&Raw {
            read_at: 100,
            ..mini()
        });
        assert!(contract(&silent, Allow::default()).is_ok());
    }
}
