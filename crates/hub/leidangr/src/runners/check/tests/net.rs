//! The network of a check's jobs: the hosts, the identity of a networked entry with the scripts that it runs, and the base's.
//! test-pattern: [D] pure, the trees are given by hand.

use super::*;
use crate::runners::netid;

/// One tree: `(path, mode, text)`, each blob the hash of its text.
#[derive(Default)]
struct Commit {
    tree: MapTree,
    files: Vec<TreeFile>,
}

fn commit(rows: &[(&str, u32, &str)]) -> Commit {
    let blob = |t: &str| forseti::passkey::entry_hash(t)[..40].to_string();
    let bytes = |t: &str| t.as_bytes().to_vec();
    Commit {
        tree: MapTree(
            rows.iter()
                .map(|(p, _, t)| (p.to_string(), bytes(t)))
                .collect(),
        ),
        files: rows
            .iter()
            .map(|(p, m, t)| TreeFile::new(p.to_string(), *m, blob(t)))
            .collect(),
    }
}

impl Files for Commit {
    fn files(&self) -> &[TreeFile] {
        &self.files
    }
    fn text(&self, b: &saman::Blocking, path: &str) -> Option<String> {
        self.tree.text(b, path)
    }
}

/// A source whose tree's pack and base's pack differ.
struct Split {
    tree: String,
    base: Option<String>,
    base_files: Commit,
}

impl Source for Split {
    fn tree(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
        Ok(Some(self.tree.clone()))
    }
    fn base(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
        Ok(self.base.clone())
    }
    fn overlay(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
        Ok(None)
    }
    fn presets(&self, _role: forseti::Role) -> villa::Result<Vec<(String, String)>> {
        Ok(vec![])
    }
    fn base_files(&self) -> &dyn Files {
        &self.base_files
    }
}

/// A source with no files at its base.
fn split(tree: &str, base: Option<&str>) -> Split {
    Split {
        tree: tree.into(),
        base: base.map(String::from),
        base_files: Commit::default(),
    }
}

/// The pack with the stage `lint` holding `hosts`.
fn net_pack(hosts: &str) -> String {
    pack_text(D).replace(
        "run = [\"true\"]\nclass = \"light\"",
        &format!("run = [\"true\"]\nclass = \"light\"\nhosts = {hosts}"),
    )
}

fn plan_of(b: &saman::Blocking, src: &Split, role: Role, w: &[&str]) -> Vec<Planned> {
    let f = jobpack::discover(b, role, src).unwrap().unwrap();
    plan_with(b, &f, role, false, "stamp-a", w).unwrap()
}

/// The network of the first artifact of `lint` for a check of ROLE of the tree BRANCH, whose pack is PACK here and at the
/// base, over the base's files BASE.
fn fetch_net(
    b: &saman::Blocking,
    pack: &str,
    role: Role,
    branch: &Commit,
    base: Commit,
) -> villa::Result<forseti::Derived> {
    let src = Split {
        tree: pack.into(),
        base: Some(pack.into()),
        base_files: base,
    };
    let f = jobpack::discover(b, role, &src)?.unwrap();
    let rows = |files: &[TreeFile]| -> Vec<(String, String)> {
        let row = |f: &TreeFile| (f.path.clone(), f.blob.clone());
        files.iter().map(row).collect()
    };
    let (listing, of_base) = (rows(&branch.files), rows(&src.base_files.files));
    let facts = TreeFacts {
        tree_key: "tree-1",
        listing: &listing,
        files: &branch.files,
        base_listing: (role == Role::Gate).then_some(&of_base[..]),
        base_files: &src.base_files,
        now: 0,
        overlay: &[],
        env_stamp: "s",
        mac: None,
        mac_needs: &[],
        image: None,
        project: "p",
        arch: &|_, _| "x86_64".to_string(),
        tree: &branch.tree,
    };
    let words = words(&["lint"]);
    let req = Request {
        check: "c1",
        role,
        fresh: false,
        words: &words,
        image: None,
    };
    let tags = &mut TagDigests::default();
    let planned = graph(b, &f, &req, &facts, &NoRegistry, tags, vec![])?;
    let build = planned[0].job.artifacts[0].build.as_ref();
    Ok(build.expect("a build").derived.clone())
}

/// The pack whose stage `lint` uses the fetch `pull`, with the lines LINES in its entry.
fn fetch_pack(lines: &str) -> String {
    pack_text(D).replace(
        "[[stage]]\nname = \"lint\"",
        &format!(
            "[[artifact]]\nname = \"pull\"\nkind = \"fetch\"\ntoolchain = \"gcc\"\nhosts = [\"crates.io:443\"]\n{lines}\n\n\
             [[stage]]\nname = \"lint\"\nuses = [{{ artifact = \"pull\", use = \"cow\" }}]"
        ),
    )
}

const GET: &str = "pins = [\"get.sh\", \"Data.lock\"]\nsteps = [[\"bash\", \"get.sh\"]]";

fn get(script: &str, lock: &str) -> Commit {
    commit(&[("Data.lock", 0o100644, lock), ("get.sh", 0o100644, script)])
}

/// [D] pure: a stage's job gets exactly the hosts its entry declares, and a stage without `hosts` gets none and no
/// networked identity
#[test]
fn an_entry_with_hosts_gets_exactly_them_and_one_without_gets_none() {
    saman::entry(|b| {
        let src = split(&net_pack("[\"crates.io:443\", \"*.crates.io:443\"]"), None);
        let p = plan_of(b, &src, Role::Author, &["lint", "after"]);
        let by = |n: &str| p.iter().find(|x| x.stage == n).unwrap().job.derived.clone();
        assert_eq!(by("lint").hosts, ["crates.io:443", "*.crates.io:443"]);
        assert_eq!(by("lint").net_hash.len(), 64, "{:?}", by("lint").net_hash);
        assert!(by("after").hosts.is_empty());
        assert!(by("after").net_hash.is_empty());
    })
    .unwrap();
}

/// [D] pure: a gate's networked stage has the base pack's hosts, never the branch's; the gate's entry is the base's,
/// so it needs no `NAME@HASH`
#[test]
fn a_gates_networked_stage_has_the_base_hosts() {
    saman::entry(|b| {
        let src = split(
            &net_pack("[\"evil.example:443\"]"),
            Some(&net_pack("[\"crates.io:443\"]")),
        );
        let lint = |role| plan_of(b, &src, role, &["lint"])[0].job.derived.clone();
        let gate = lint(Role::Gate);
        assert_eq!(gate.hosts, ["crates.io:443"]);
        assert_eq!(gate.net_base.as_deref(), Some(gate.net_hash.as_str()));
        assert_eq!(lint(Role::Author).hosts, ["evil.example:443"]);
    })
    .unwrap();
}

/// [D] pure: an author's networked entry carries the base's identity of the entry of that name: the same when the
/// base has it as it is (a new lock file changes no identity), another when the branch changed it, none when the
/// base has no such entry
#[test]
fn an_authors_changed_networked_entry_waits_for_name_at_hash() {
    saman::entry(|b| {
        let same = net_pack("[\"crates.io:443\"]");
        let net = |tree: &str, base: Option<&str>| {
            plan_of(b, &split(tree, base), Role::Author, &["lint"])[0]
                .job
                .derived
                .clone()
        };
        let d = net(&same, Some(&same));
        assert_eq!(d.net_base.as_deref(), Some(d.net_hash.as_str()));
        let changed = net(&same.replace("[\"true\"]", "[\"false\"]"), Some(&same));
        assert!(changed.net_base.is_some());
        assert_ne!(changed.net_base.as_deref(), Some(changed.net_hash.as_str()));
        assert!(net(&same, None).net_base.is_none());
        // an entry that gains a host is another entry
        let more = net(
            &net_pack("[\"crates.io:443\", \"x.example:443\"]"),
            Some(&same),
        );
        assert_ne!(more.net_base.as_deref(), Some(more.net_hash.as_str()));
    })
    .unwrap();
}

/// [D] pure: a fetch artifact is planned as a `fetch` build with its hosts; the same pins give one key for an
/// author and a gate (each role keeps its own committed copy), and another pin gives another key
#[test]
fn a_gate_and_an_author_fetch_of_one_key_build_per_role() {
    saman::entry(|b2| {
        let text = |pins: &str| fetch_pack(&format!("pins = [\"{pins}\"]\nsteps = [[\"get\"]]"));
        let src = split(&text("Cargo.lock"), Some(&text("Cargo.lock")));
        let used = |role| plan_of(b2, &src, role, &["lint"])[0].job.artifacts[0].clone();
        let (a, g) = (used(Role::Author), used(Role::Gate));
        assert_eq!(a.key, g.key);
        let build = a.build.as_ref().expect("a build spec");
        let b = build.derived.build.as_ref().expect("a build");
        assert_eq!(b.kind, "fetch");
        assert_eq!(build.derived.hosts, ["crates.io:443"]);
        let other = split(&text("Other.lock"), None);
        assert_ne!(
            plan_of(b2, &other, Role::Author, &["lint"])[0]
                .job
                .artifacts[0]
                .key,
            a.key
        );
    })
    .unwrap();
}

/// [D] pure: the identity of a fetch has the content of the script that its step runs, and not the content of a lock file
#[test]
fn a_changed_script_is_another_identity_and_a_changed_lock_file_is_not() {
    saman::entry(|b| {
        let net = |branch: Commit| {
            fetch_net(b, &fetch_pack(GET), Role::Author, &branch, get("one", "l1")).unwrap()
        };
        let lock = net(get("one", "l2"));
        assert_eq!(lock.net_base.as_deref(), Some(lock.net_hash.as_str()));
        let script = net(get("two", "l1"));
        assert_eq!(script.net_base, lock.net_base);
        assert_ne!(script.net_hash, lock.net_hash);
        let says = netid::says(&script.net_hash, script.net_base.as_deref(), None);
        assert!(says.contains("`get.sh`"), "{says}");
    })
    .unwrap();
}

/// [D] pure: a gate of a branch runs the branch's pinned script, so its identity has that content and is the author's; the
/// base's identity has the base's content, so the gate asks
#[test]
fn a_gates_identity_has_the_script_that_it_runs() {
    saman::entry(|b| {
        let net = |role, script| {
            let branch = get(script, "l1");
            fetch_net(b, &fetch_pack(GET), role, &branch, get("one", "l1")).unwrap()
        };
        let gate = net(Role::Gate, "two");
        assert_ne!(gate.net_base.as_deref(), Some(gate.net_hash.as_str()));
        assert_eq!(gate.net_hash, net(Role::Author, "two").net_hash);
        let same = net(Role::Gate, "one");
        assert_eq!(same.net_base.as_deref(), Some(same.net_hash.as_str()));
    })
    .unwrap();
}

/// [D] pure: a gate's fetch gets the base's `config` files, so a script among them that the branch changed is not what the
/// gate runs and asks nothing there; the author's run of it asks
#[test]
fn a_gate_reads_a_config_script_of_the_base() {
    saman::entry(|b| {
        let pack = fetch_pack(
            "pins = [\"Data.lock\"]\nconfig = [\"get.sh\"]\nsteps = [[\"bash\", \"get.sh\"]]",
        );
        let net = |role| fetch_net(b, &pack, role, &get("two", "l1"), get("one", "l1")).unwrap();
        let (gate, author) = (net(Role::Gate), net(Role::Author));
        assert_eq!(gate.net_base.as_deref(), Some(gate.net_hash.as_str()));
        assert!(gate.net_hash.contains("+get.sh="), "{}", gate.net_hash);
        assert_ne!(author.net_hash, gate.net_hash);
    })
    .unwrap();
}

/// [D] pure: a fetch whose step runs a file of the tree that neither `pins` nor `config` names is refused by the file's
/// name: the fetch would not get it. A name in the text of a shell can be another file, so it refuses nothing
#[test]
fn a_fetch_that_runs_a_file_it_does_not_get_is_refused() {
    saman::entry(|b| {
        let plan = |step: &str| {
            let pack = fetch_pack(&format!("pins = [\"Data.lock\"]\nsteps = [{step}]"));
            let tree = get("one", "l1");
            fetch_net(b, &pack, Role::Author, &tree, get("one", "l1"))
        };
        let refused = plan("[\"bash\", \"-e\", \"get.sh\"]").unwrap_err();
        for has in ["`pull`", "`get.sh`", "`pins`"] {
            assert!(refused.message().contains(has), "{has}: {refused}");
        }
        for ok in [
            "[\"sh\", \"-c\", \"cd {out} && sh get.sh\"]",
            "[\"cp\", \"get.sh\", \"{out}\"]",
        ] {
            assert!(plan(ok).is_ok(), "{ok}");
        }
    })
    .unwrap();
}
