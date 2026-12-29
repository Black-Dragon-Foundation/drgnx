//! One stage identity (runners rebuild, item 1): everything that decides what a stage's pass means, built once in the
//! hub's `plan_stage` and read by everyone after it: the join of a job in flight, the reuse of a pass, the keys of its
//! units, `jobs green`, and where it may be placed. No other code derives a stage's identity or a unit's key.
//!
//! - **Who:** the project, the role (a gate's pass is never an author's), the stage and its selection.
//! - **What:** the resolved canon's `entry_hash` (tools, `env`, argv and dialect are in it), the toolchain, the artifact
//!   keys it uses and the environment stamp.
//! - **Where:** the target architecture, which the plan chooses: a pass on one architecture never counts on another,
//!   and placement takes only a machine of it.
//!
//! A unit's key is `StageId::unit_key`; the whole tree's is the unit [`PROJECT`](crate::passkey::PROJECT).

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use crate::cachekey::Feed;
use crate::model::Role;
use crate::passkey::{self, Extras, StageKey, TreeFile, UnitDef};
use crate::recorded::Fact;
use crate::unitkey::OutputCfg;

/// What a stage's unit keys read besides its identity: the files its `inputs` and `key-ignore` pick, and the extras the
/// project file adds.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeyCfg {
    /// The stage has a `units` command: its keys need the unit list a job of it listed.
    pub lists: bool,
    pub inputs: Vec<String>,
    pub key_ignore: Vec<String>,
    pub extras: Extras,
}

/// A stage's identity.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StageId {
    pub project: String,
    pub role: Role,
    pub stage: String,
    /// `STAGE=a,b`: the selection words, or empty.
    pub selector: String,
    /// The hash of the stage's resolved canon.
    pub entry_hash: String,
    /// The toolchain's identity (`sha256:…`, the image's platform digest or an image artifact's key), or empty.
    pub toolchain: String,
    /// The keys of the artifacts the stage uses, sorted.
    pub artifacts: Vec<String>,
    /// The machine's toolchain stamp and platform.
    pub env_stamp: String,
    /// The target architecture (`x86_64`, `aarch64`).
    pub arch: String,
    pub key: KeyCfg,
    /// The facts a traced stage names (recorded keys): `Some` makes the stage's records manifests of what each unit read,
    /// under [`StageId::fixed_part`]; none: the declared keys.
    #[serde(default)]
    pub recorded: Option<Vec<Fact>>,
    /// A hash of the preset's `[trace]` patterns (a traced stage): in the fixed part, so a fix of a pattern misses every
    /// old manifest.
    #[serde(default)]
    pub recorder_tables: String,
    /// An output-keyed stage (unit keys): the facts it names and the specs of its views. `Some` makes the stage's
    /// records output keys; its fixed part has no recorder fields. A stage is never traced and output-keyed.
    #[serde(default)]
    /// Boxed: the identity is held across awaits in the hub's futures, which have a size limit.
    pub output: Option<Box<OutputCfg>>,
}

impl StageId {
    /// The fixed part of every manifest key of this stage for the machine facts FACTS (only the facts the stage names
    /// count); none for a stage that is neither traced nor output-keyed. An output-keyed stage has no recorder fields.
    pub fn fixed_part(&self, facts: &BTreeMap<String, String>) -> Option<String> {
        let named = self
            .recorded
            .as_ref()
            .or(self.output.as_ref().map(|o| &o.facts))?;
        let traced = self.recorded.is_some();
        let all = facts;
        // only the named facts. A fact that the machine could not say gives no key at all: a key must never be the same
        // for a machine whose fact is unknown and for one whose fact is known (audit R6)
        let mut said: BTreeMap<String, String> = BTreeMap::new();
        for f in named {
            said.insert(f.word().to_string(), facts.get(f.word())?.clone());
        }
        let facts = said;
        let platform = self.platform();
        let artifact_keys: Vec<(String, String)> = self
            .artifacts
            .iter()
            .map(|k| ("artifact".to_string(), k.clone()))
            .collect();
        Some(crate::recorded::fixed_part(&crate::recorded::FixedPart {
            entry_hash: &self.entry_hash,
            platform: &platform,
            arch: &self.arch,
            toolchain_key: &self.toolchain,
            artifact_keys: &artifact_keys,
            facts: &facts,
            recorder: if traced {
                all.get("recorder").map_or("", String::as_str)
            } else {
                ""
            },
            trace_tables: if traced { &self.recorder_tables } else { "" },
        }))
    }

    /// The identity as 64 hex digits: what two jobs of one stage at one tree join on, with the tree.
    pub fn digest(&self) -> String {
        let mut f = Feed(Sha256::new());
        f.str("stage-id-v1");
        f.str(&self.platform());
        f.str(&self.stage);
        f.str(&self.selector);
        f.str(&self.entry_hash);
        f.0.update((self.key.lists as u8).to_le_bytes());
        for list in [&self.key.inputs, &self.key.key_ignore] {
            f.0.update((list.len() as u64).to_le_bytes());
            for s in list {
                f.str(s);
            }
        }
        let x = &self.key.extras;
        for s in x.files.iter().chain(&x.whole_tree).chain(&x.global_dirs) {
            f.str(s);
        }
        for (a, b) in &x.deps {
            f.str(a);
            f.str(b);
        }
        for (u, ps) in &x.key_paths {
            f.str(u);
            for p in ps {
                f.str(p);
            }
        }
        // a traced stage keeps manifests, not declared passes: its records never mix with an untraced stage's
        if let Some(facts) = &self.recorded {
            f.str("recorded");
            let mut words: Vec<&str> = facts.iter().map(|x| x.word()).collect();
            words.sort();
            words.dedup();
            for w in words {
                f.str(w);
            }
        }
        // an output-keyed stage keeps output keys: its records never mix with a declared stage's
        if let Some(o) = &self.output {
            f.str("output");
            let mut words: Vec<&str> = o.facts.iter().map(|x| x.word()).collect();
            words.sort();
            words.dedup();
            for w in words {
                f.str(w);
            }
            f.str("stage-files");
            for s in &o.stage_files {
                f.str(s);
            }
            f.str("extra-all");
            for p in &o.extra_all {
                f.str(&format!("{p:?}"));
            }
            for (unit, list) in &o.extra {
                f.str(unit);
                for p in list {
                    f.str(&format!("{p:?}"));
                }
            }
            f.str("git");
            for u in &o.git {
                f.str(u);
            }
        }
        hex(f)
    }

    /// What a job of this identity joins and is reused by at the tree TREE_KEY.
    pub fn join_key(&self, tree_key: &str) -> String {
        let mut f = Feed(Sha256::new());
        f.str("stage-join-v1");
        f.str(&self.digest());
        f.str(tree_key);
        hex(f)
    }

    /// The whole input key of the stage at the tree FILES: its identity (project, role, toolchain, artifacts, stamp,
    /// architecture, entry) and the path, the mode and the content of each file, the uncommitted ones too. Only the files
    /// that `key-ignore` names are left out: a build puts every other file under its tool, also one that `inputs` does not
    /// name. The commit is not in it.
    pub fn whole_key(&self, files: &[TreeFile]) -> String {
        let ignored = |p: &str| {
            let mut globs = self.key.key_ignore.iter();
            globs.any(|g| crate::artifact::glob_match(g, p))
        };
        let mut read: Vec<&TreeFile> = files.iter().filter(|t| !ignored(&t.path)).collect();
        read.sort();
        let mut f = Feed(Sha256::new());
        f.str("stage-whole-v1");
        f.str(&self.digest());
        f.0.update((read.len() as u64).to_le_bytes());
        for t in read {
            f.str(&t.path);
            f.0.update(t.mode.unwrap_or(0).to_le_bytes());
            f.str(&t.blob);
        }
        hex(f)
    }

    /// The platform text every unit key of the stage carries: who (project, role), what it runs on (toolchain, stamp,
    /// artifacts) and where (architecture).
    pub fn platform(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}|{}",
            self.project,
            self.role.name(),
            self.toolchain,
            self.artifacts.join(","),
            self.env_stamp,
            self.arch
        )
    }

    /// The architecture a job of this stage is placed on.
    pub fn arch(&self) -> &str {
        &self.arch
    }

    fn stage_key<'a>(&'a self, platform: &'a str) -> StageKey<'a> {
        StageKey {
            stage: &self.stage,
            options: &self.selector,
            platform,
            entry_hash: &self.entry_hash,
            inputs: &self.key.inputs,
            key_ignore: &self.key.key_ignore,
        }
    }

    /// The key of every unit of UNITS at the tree FILES (path, mode, git blob id). The unit `.` is the whole tree.
    pub fn unit_keys(&self, units: &[UnitDef], files: &[TreeFile]) -> BTreeMap<String, String> {
        self.unit_keys_steps(units, files, &mut passkey::Steps::default())
    }

    /// [`StageId::unit_keys`], and the steps of its walk added to STEPS ([`passkey::Steps`]).
    pub fn unit_keys_steps(
        &self,
        units: &[UnitDef],
        files: &[TreeFile],
        steps: &mut passkey::Steps,
    ) -> BTreeMap<String, String> {
        let platform = self.platform();
        passkey::unit_keys_steps(
            &self.stage_key(&platform),
            units,
            files,
            &self.key.extras,
            steps,
        )
    }

    /// Whether the keys of this stage need its unit list: it lists units, and none of them is keyed by claims (a stage
    /// with `key-paths` is asked for its one whole-tree key).
    pub fn needs_listing(&self) -> bool {
        self.key.lists && self.key.extras.key_paths.is_empty()
    }

    /// The keys `jobs green` asks for: a stage with `key-paths` its one whole-tree key (the unit `.`), any other the
    /// keys of UNITS.
    pub fn gate_keys(&self, units: &[UnitDef], files: &[TreeFile]) -> BTreeMap<String, String> {
        self.gate_keys_steps(units, files, &mut passkey::Steps::default())
    }

    /// [`StageId::gate_keys`], and the steps of its walk added to STEPS.
    pub fn gate_keys_steps(
        &self,
        units: &[UnitDef],
        files: &[TreeFile],
        steps: &mut passkey::Steps,
    ) -> BTreeMap<String, String> {
        if self.key.extras.key_paths.is_empty() {
            self.unit_keys_steps(units, files, steps)
        } else {
            self.unit_key_steps(passkey::PROJECT, &[], files, steps)
                .map(|k| BTreeMap::from([(passkey::PROJECT.to_string(), k)]))
                .unwrap_or_default()
        }
    }

    /// The key of UNIT among UNITS at FILES: the one function; the whole tree is `unit_key(".", …)`.
    pub fn unit_key(&self, unit: &str, units: &[UnitDef], files: &[TreeFile]) -> Option<String> {
        self.unit_key_steps(unit, units, files, &mut passkey::Steps::default())
    }

    /// [`StageId::unit_key`], and the steps of its walk added to STEPS.
    pub fn unit_key_steps(
        &self,
        unit: &str,
        units: &[UnitDef],
        files: &[TreeFile],
        steps: &mut passkey::Steps,
    ) -> Option<String> {
        let platform = self.platform();
        let key = self.stage_key(&platform);
        if unit == passkey::PROJECT {
            // the whole tree: every file the stage reads, whatever the units are
            let extras = Extras {
                key_paths: vec![],
                ..self.key.extras.clone()
            };
            return passkey::unit_keys_steps(&key, &[], files, &extras, steps)
                .remove(passkey::PROJECT);
        }
        passkey::unit_keys_steps(&key, units, files, &self.key.extras, steps).remove(unit)
    }
}

fn hex(f: Feed) -> String {
    f.0.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> StageId {
        StageId {
            project: "p1".into(),
            role: Role::Gate,
            stage: "test".into(),
            selector: String::new(),
            entry_hash: "e1".into(),
            toolchain: "sha256:aa".into(),
            artifacts: vec!["k1".into()],
            env_stamp: "stamp".into(),
            arch: "x86_64".into(),
            key: KeyCfg::default(),
            recorded: None,
            recorder_tables: String::new(),
            output: None,
        }
    }

    fn tree() -> Vec<TreeFile> {
        vec![
            TreeFile::new("src/a.rs", 0o100644, "b1"),
            TreeFile::new("crates/x/lib.rs", 0o100644, "b2"),
        ]
    }

    fn unit(name: &str, dir: &str) -> UnitDef {
        UnitDef {
            name: name.into(),
            dir: dir.into(),
            deps: vec![],
        }
    }

    // [D] pure (A3): two packs that differ only in another stage's entry (the pack file's blob) give equal unit keys; a
    // change in this stage's own entry (its `env`: another entry hash) or in an artifact it uses (another key) changes them
    #[test]
    fn the_pack_file_is_not_in_a_key_but_the_stages_own_entry_and_artifacts_are() {
        let units = [unit("x", "crates/x"), unit("y", "crates/y")];
        let with_pack = |blob: &str| {
            let mut t = tree();
            t.push(TreeFile::new(crate::passkey::PACK_FILE, 0o100644, blob));
            t
        };
        let base = id().unit_keys(&units, &with_pack("j1"));
        assert_eq!(id().unit_keys(&units, &with_pack("j2")), base);
        assert_eq!(
            id().unit_key(".", &units, &with_pack("j1")),
            id().unit_key(".", &units, &with_pack("j2"))
        );
        let env = StageId {
            entry_hash: "e2".into(),
            ..id()
        };
        assert_ne!(env.unit_keys(&units, &with_pack("j1")), base);
        let artifact = StageId {
            artifacts: vec!["k2".into()],
            ..id()
        };
        assert_ne!(artifact.unit_keys(&units, &with_pack("j1")), base);
    }

    // [D] pure: every field of the identity changes it (the `env` of a stage is in the entry hash)
    #[test]
    fn each_part_of_the_identity_changes_the_digest_and_every_unit_key() {
        let base = id();
        assert_eq!(base.digest().len(), 64);
        let units = [unit("x", "crates/x"), unit("y", "crates/y")];
        let was = base.unit_keys(&units, &tree());
        assert_eq!(was.len(), 2);
        let edits: Vec<(&str, StageId)> = vec![
            (
                "project",
                StageId {
                    project: "p2".into(),
                    ..id()
                },
            ),
            (
                "role",
                StageId {
                    role: Role::Author,
                    ..id()
                },
            ),
            (
                "stage",
                StageId {
                    stage: "lint".into(),
                    ..id()
                },
            ),
            (
                "selector",
                StageId {
                    selector: "a".into(),
                    ..id()
                },
            ),
            // a stage whose `env` changed has another resolved canon, so another entry hash: it is not reused
            (
                "entry_hash",
                StageId {
                    entry_hash: "e2".into(),
                    ..id()
                },
            ),
            (
                "toolchain",
                StageId {
                    toolchain: "sha256:bb".into(),
                    ..id()
                },
            ),
            (
                "artifacts",
                StageId {
                    artifacts: vec!["k2".into()],
                    ..id()
                },
            ),
            (
                "env_stamp",
                StageId {
                    env_stamp: "other".into(),
                    ..id()
                },
            ),
            (
                "arch",
                StageId {
                    arch: "aarch64".into(),
                    ..id()
                },
            ),
        ];
        for (what, e) in edits {
            assert_ne!(e.digest(), base.digest(), "{what}: the digest");
            assert_ne!(
                e.unit_keys(&units, &tree()),
                was,
                "{what}: the unit keys carry it too"
            );
        }
    }

    // [D] pure: the hub's and the runner's architectures differ: the one identity says which one a pass is of
    #[test]
    fn the_arch_is_a_placement_constraint_and_part_of_every_key() {
        let on_x86 = id();
        let on_arm = StageId {
            arch: "aarch64".into(),
            ..id()
        };
        assert_eq!(on_x86.arch(), "x86_64");
        assert_eq!(on_arm.arch(), "aarch64");
        assert_ne!(
            on_x86.unit_key(".", &[], &tree()),
            on_arm.unit_key(".", &[], &tree()),
            "a pass on one architecture is no pass on another"
        );
        assert!(on_x86.platform().contains("x86_64"));
    }

    // [D] pure: one function; the whole tree is the unit `.`, and a key follows the tree
    #[test]
    fn one_unit_key_function_and_the_whole_tree_is_the_dot_unit() {
        let s = id();
        let whole = s.unit_key(".", &[], &tree()).expect("the whole tree's key");
        assert_eq!(whole.len(), 64);
        assert_eq!(s.unit_keys(&[], &tree()).get("."), Some(&whole));
        let mut moved = tree();
        moved[0].blob = "b9".into();
        assert_ne!(s.unit_key(".", &[], &moved), Some(whole));
        let units = [unit("x", "crates/x"), unit("y", "crates/y")];
        assert!(s.unit_key("x", &units, &tree()).is_some());
        assert_eq!(
            s.unit_key("zz", &units, &tree()),
            None,
            "a unit the stage does not have"
        );
    }

    // [D] pure: green asks the whole tree's one key of a stage with `key-paths`, the unit keys of any other
    #[test]
    fn green_asks_the_whole_key_of_a_claiming_stage_and_the_unit_keys_of_the_others() {
        let plain = StageId {
            key: KeyCfg {
                lists: true,
                ..KeyCfg::default()
            },
            ..id()
        };
        let units = [unit("x", "crates/x"), unit("y", "crates/y")];
        assert!(plain.needs_listing());
        assert_eq!(
            plain.gate_keys(&units, &tree()).keys().collect::<Vec<_>>(),
            vec!["x", "y"]
        );
        let claiming = StageId {
            key: KeyCfg {
                lists: true,
                extras: Extras {
                    key_paths: vec![("x".into(), vec!["docs/x/".into()])],
                    ..Extras::default()
                },
                ..KeyCfg::default()
            },
            ..id()
        };
        assert!(
            !claiming.needs_listing(),
            "the whole tree's key needs no list"
        );
        let keys = claiming.gate_keys(&units, &tree());
        assert_eq!(keys.keys().collect::<Vec<_>>(), vec!["."]);
        assert_eq!(keys.get("."), claiming.unit_key(".", &[], &tree()).as_ref());
        let flat = StageId {
            key: KeyCfg::default(),
            ..id()
        };
        assert!(
            !flat.needs_listing(),
            "a stage that lists nothing has the one unit"
        );
    }

    // [D] pure: a joining job is the same identity at the same tree, and no other
    #[test]
    fn two_jobs_join_only_at_one_identity_and_one_tree() {
        let s = id();
        assert_eq!(s.join_key("t1"), id().join_key("t1"));
        assert_ne!(s.join_key("t1"), s.join_key("t2"));
        assert_ne!(
            s.join_key("t1"),
            StageId {
                role: Role::Author,
                ..id()
            }
            .join_key("t1")
        );
    }

    // [D] pure: a build's key moves with each file of its tree (the content, the mode, a file that `inputs` does not name),
    // and not with an ignored file or the order of the listing
    #[test]
    fn a_whole_key_moves_with_every_file_but_an_ignored_one() {
        let build = StageId {
            key: KeyCfg {
                inputs: vec!["src/**".into()],
                key_ignore: vec!["docs/**".into()],
                ..KeyCfg::default()
            },
            ..id()
        };
        let base = build.whole_key(&tree());
        let with = |t: TreeFile| {
            let mut files = tree();
            files.retain(|f| f.path != t.path);
            files.push(t);
            build.whole_key(&files)
        };
        assert_eq!(with(TreeFile::new("docs/a.md", 0o100644, "d1")), base);
        assert_eq!(with(TreeFile::new("src/a.rs", 0o100644, "b1")), base);
        assert_ne!(with(TreeFile::new("src/a.rs", 0o100644, "b9")), base);
        assert_ne!(with(TreeFile::new("src/a.rs", 0o100755, "b1")), base);
        assert_ne!(with(TreeFile::new("crates/x/lib.rs", 0o100644, "b9")), base);
        assert_ne!(with(TreeFile::new("new.txt", 0o100644, "n1")), base);
        let gate = StageId {
            role: Role::Author,
            ..build.clone()
        };
        assert_ne!(gate.whole_key(&tree()), base);
    }

    mod rk;
    mod uk;
}
