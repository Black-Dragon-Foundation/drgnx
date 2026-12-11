//! Places: the `os-release` parser, the system it names, the fallback table, the probe answers and the user's rc file
//! (the places standard's conformance test). The program-finding rows are in draugr's `tests/places.rs`.
//!
//! test-pattern: pure (D) over sample texts and a temp root; the environment is a value (`stig::Env`).

use std::path::{Path, PathBuf};

use stig::places::{self, Place, Places, System};
use stig::{Env, HOME_VAR};

const ARCH: &str = "NAME=\"Arch Linux\"\nPRETTY_NAME=\"Arch Linux\"\nID=arch\nBUILD_ID=rolling\n";
const NIXOS: &str = "ID=nixos\nVERSION_ID=\"25.11\"\nNAME=NixOS\n";
const UBUNTU: &str =
    "# a comment\n\nNAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\nID=ubuntu\nID_LIKE=debian\n";
const SUSE: &str = "NAME=\"openSUSE Tumbleweed\"\nID=\"opensuse-tumbleweed\"\nID_LIKE=\"opensuse suse\"\nVERSION_ID='20261201'\n";
const FEDORA: &str = "NAME=\"Fedora Linux\"\nVERSION_ID=45\nID=fedora\n";
const MINT: &str = "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n";
const CENTOS: &str = "ID=\"centos\"\nID_LIKE=\"rhel fedora\"\n";
const GENTOO: &str = "ID=gentoo\n";

fn env() -> Env {
    Env::new(&[(HOME_VAR, "/hm")], 1000)
}

#[test]
fn os_release_parses_quotes_and_id_like() {
    let arch = places::os_release_from(ARCH);
    assert_eq!(arch.id, "arch");
    assert!(arch.id_like.is_empty());
    assert_eq!(arch.version_id, None);

    let nixos = places::os_release_from(NIXOS);
    assert_eq!(nixos.id, "nixos");
    assert_eq!(nixos.version_id.as_deref(), Some("25.11"));

    let ubuntu = places::os_release_from(UBUNTU);
    assert_eq!(ubuntu.id, "ubuntu");
    assert_eq!(ubuntu.id_like, ["debian"]);

    let suse = places::os_release_from(SUSE);
    assert_eq!(suse.id, "opensuse-tumbleweed", "double quotes go");
    assert_eq!(suse.id_like, ["opensuse", "suse"], "a list is split");
    assert_eq!(
        suse.version_id.as_deref(),
        Some("20261201"),
        "single quotes go"
    );
}

#[test]
fn os_release_follows_the_link() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        eitri::fs::create_dir_all(b, root.join("etc")).unwrap();
        eitri::fs::create_dir_all(b, root.join("usr/lib")).unwrap();
        eitri::replace_file(b, &root.join("usr/lib/os-release"), ARCH.as_bytes()).unwrap();
        eitri::fs::symlink(b, "../usr/lib/os-release", root.join("etc/os-release")).unwrap();
        assert_eq!(
            places::os_release_in(b, root).unwrap().id,
            "arch",
            "the link"
        );

        // with no `etc/os-release`, `usr/lib/os-release` answers
        eitri::fs::remove_file(b, root.join("etc/os-release")).unwrap();
        assert_eq!(places::os_release_in(b, root).unwrap().id, "arch");

        // a plain file in `etc` wins over `usr/lib`
        eitri::replace_file(b, &root.join("etc/os-release"), NIXOS.as_bytes()).unwrap();
        assert_eq!(places::os_release_in(b, root).unwrap().id, "nixos");

        let empty = tempfile::tempdir().unwrap();
        let e = places::os_release_in(b, empty.path()).unwrap_err();
        assert_eq!(e.kind(), villa::Kind::NotFound);
    })
    .unwrap();
}

#[test]
fn system_from_each_sample() {
    let sys = |text: &str| places::system_for("linux", "x86_64", &places::os_release_from(text));
    assert_eq!(sys(FEDORA), System::Fedora);
    assert_eq!(sys(SUSE), System::Opensuse);
    assert_eq!(sys(UBUNTU), System::Ubuntu);
    assert_eq!(sys("ID=debian\n"), System::Debian);
    assert_eq!(sys(ARCH), System::Arch);
    assert_eq!(sys(NIXOS), System::Nixos);
    assert_eq!(sys(MINT), System::Ubuntu, "the first known ID_LIKE");
    assert_eq!(sys(CENTOS), System::Fedora);
    assert_eq!(sys(GENTOO), System::OtherLinux);
    let none = places::OsRelease::default();
    assert_eq!(
        places::system_for("macos", "aarch64", &none),
        System::MacosArm
    );
    assert_eq!(
        places::system_for("macos", "x86_64", &none),
        System::MacosIntel
    );
}

#[test]
fn fallback_has_every_place_for_every_system() {
    let env = env();
    for system in System::ALL {
        for place in Place::ALL {
            let entries = places::fallback(system, place);
            // macOS has no icon theme folder: the app bundle carries its icon
            if system.is_macos() && place == Place::Icons {
                assert!(entries.is_empty(), "{system:?} {place:?}");
                continue;
            }
            assert!(
                !entries.is_empty(),
                "{system:?} has no fallback for {place:?}"
            );
            for e in entries {
                let path = e
                    .resolve(&env)
                    .unwrap_or_else(|| panic!("{system:?} {place:?} {e:?}"));
                assert!(path.is_absolute(), "{system:?} {place:?}: {path:?}");
            }
        }
    }
    // Fedora's `pkg-config` has no answer for bash-completion (its .pc is only in the devel package): the fallback is
    // the folder bash-completion reads
    let fedora = Places::resolve(&[(Place::BashCompletions, None)], System::Fedora, &env);
    assert!(
        fedora
            .get(Place::BashCompletions)
            .contains(&PathBuf::from("/usr/share/bash-completion/completions")),
        "{:?}",
        fedora.get(Place::BashCompletions)
    );
    // a per-user fallback is under the user's data folder
    assert!(fedora.get(Place::BashCompletions).contains(&PathBuf::from(
        "/hm/.local/share/bash-completion/completions"
    )));
}

#[test]
fn probe_answer_beats_fallback() {
    let env = env();
    let answers = [
        (
            Place::ManDir,
            Some("/usr/local/share/man:/usr/share/man\n".to_owned()),
        ),
        (
            Place::ZshFunctions,
            Some("/hm/f\n/usr/share/zsh/5.9/functions\n/usr/share/zsh/site-functions\n".to_owned()),
        ),
        (Place::FishCompletions, Some("relative/dir\n".to_owned())),
        (Place::BashCompletions, Some(String::new())),
        (Place::Icons, None),
    ];
    let p = Places::resolve(&answers, System::Fedora, &env);
    assert_eq!(
        p.get(Place::ManDir),
        [
            Path::new("/usr/local/share/man"),
            Path::new("/usr/share/man")
        ]
    );
    assert_eq!(
        p.get(Place::ZshFunctions),
        [Path::new("/usr/share/zsh/site-functions")],
        "only the folders that hold completion files"
    );
    let fallback_fish: Vec<PathBuf> = places::fallback(System::Fedora, Place::FishCompletions)
        .iter()
        .filter_map(|e| e.resolve(&env))
        .collect();
    assert_eq!(
        p.get(Place::FishCompletions),
        fallback_fish,
        "no absolute path: the fallback"
    );
    assert!(
        !p.get(Place::BashCompletions).is_empty(),
        "an empty answer is no answer"
    );
    assert!(!p.get(Place::Icons).is_empty(), "no answer: the fallback");
}

#[test]
fn parse_probe_reads_each_probe_shape() {
    assert_eq!(
        places::parse_probe(Place::ManDir, "/a/man:/b/man\n"),
        [PathBuf::from("/a/man"), PathBuf::from("/b/man")]
    );
    assert_eq!(
        places::parse_probe(
            Place::BashCompletions,
            "/usr/share/bash-completion/completions\n"
        ),
        [PathBuf::from("/usr/share/bash-completion/completions")]
    );
    assert_eq!(
        places::parse_probe(
            Place::FishCompletions,
            "/a/vendor_completions.d\n/b/vendor_completions.d\n"
        ),
        [
            PathBuf::from("/a/vendor_completions.d"),
            PathBuf::from("/b/vendor_completions.d")
        ]
    );
    assert!(places::parse_probe(Place::ManDir, "").is_empty());
    assert!(places::parse_probe(Place::ManDir, "man: command not found\n").is_empty());
}

#[test]
fn zdotdir_moves_the_rc() {
    let p = Places::resolve(&[], System::Fedora, &env());
    assert_eq!(p.user_rc("zsh", None), Some(PathBuf::from("/hm/.zshrc")));
    assert_eq!(
        p.user_rc("zsh", Some(Path::new("/hm/zd"))),
        Some(PathBuf::from("/hm/zd/.zshrc"))
    );
    assert_eq!(p.user_rc("bash", None), Some(PathBuf::from("/hm/.bashrc")));
    assert_eq!(p.user_rc("fish", None), None, "fish needs none");
    assert_eq!(p.user_rc("nushell", None), None);
    let mac = Places::resolve(&[], System::MacosArm, &env());
    assert_eq!(
        mac.user_rc("bash", None),
        Some(PathBuf::from("/hm/.bash_profile"))
    );
}

#[test]
fn nixos_system_bin_has_current_system() {
    let p = Places::resolve(&[], System::Nixos, &env());
    assert!(
        p.get(Place::SystemBin)
            .contains(&PathBuf::from("/run/current-system/sw/bin")),
        "{:?}",
        p.get(Place::SystemBin)
    );
    let fedora = Places::resolve(&[], System::Fedora, &env());
    assert!(
        fedora
            .get(Place::SystemBin)
            .contains(&PathBuf::from("/usr/bin"))
    );
    let intel = Places::resolve(&[], System::MacosIntel, &env());
    assert!(
        intel
            .get(Place::SystemBin)
            .contains(&PathBuf::from("/usr/local/bin"))
    );
    let arm = Places::resolve(&[], System::MacosArm, &env());
    assert!(
        arm.get(Place::SystemBin)
            .contains(&PathBuf::from("/opt/homebrew/bin"))
    );
}
