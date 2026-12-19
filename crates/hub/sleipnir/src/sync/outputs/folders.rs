//! Which pool folders the disk guard keeps: the toolchains in use, each stage's newest folder, and the rule that
//! removes one (spec: runner disk). Pure reads of the pool's records; moved out of `outputs` for its size.

use super::*;

/// The bare hex of every toolchain that PINS name (`toolchain:` pins of a running or queued job, [`TOOLCHAIN_PIN`]): a pool
/// folder of one of them is warm for a job ([`best_per_stage`]). The hub names the key the folders use, so it matches for
/// an image artifact and for a pulled image alike.
pub fn toolchains_named(pins: &forseti::disk::plan::PlanPins) -> BTreeSet<String> {
    [&pins.active, &pins.queued, &pins.user]
        .into_iter()
        .flatten()
        .filter_map(|id| id.strip_prefix(TOOLCHAIN_PIN))
        .map(|t| t.strip_prefix("sha256:").unwrap_or(t).to_string())
        .collect()
}

/// The role a pool folder's register id names (its partition is `<project>/<trust>/<role>/…`): none for an id that is no
/// pool folder's.
pub fn role_of_id(id: &str) -> Option<Role> {
    match id.strip_prefix(ID_PREFIX)?.split('/').nth(2)? {
        "author" => Some(Role::Author),
        "gate" => Some(Role::Gate),
        _ => None,
    }
}

/// The role a cache's register id names (`cache:cache/<project>/<trust>/<role>/<name>`): none for an id that is no cache's.
pub fn role_of_cache_id(id: &str) -> Option<Role> {
    match id.strip_prefix("cache:cache/")?.split('/').nth(2)? {
        "author" => Some(Role::Author),
        "gate" => Some(Role::Gate),
        _ => None,
    }
}

/// The toolchain a pool folder's register id names, as the bare hex of its image's identity (the folder's partition is
/// `<project>/<trust>/<role>/<toolchain>[~<lock>]/<output>/oK`): none for a folder of no toolchain (a host stage) or an
/// id that is no pool folder's.
pub fn toolchain_of_id(id: &str) -> Option<String> {
    let rel = id.strip_prefix(ID_PREFIX)?;
    let word = rel.split('/').nth(3)?;
    let word = word.split_once('~').map_or(word, |(t, _)| t);
    if word == "%" {
        return None;
    }
    let hex = word
        .strip_prefix("sha256%3A")
        .or_else(|| word.strip_prefix("sha256:"))
        .unwrap_or(word);
    Some(hex.to_string())
}

/// How recently a folder was used ([`Register::use_order`]): a higher value is newer.
type UseOrder = (u64, u64);

/// The pool folders of IDS (register ids) that the disk plan keeps until the stop floor: the newest folder of each stage
/// in each partition. A stage borrows its own folder again ([`Pick::Stage`]), so that folder is the warm one; the guard
/// takes the others first and never the one a queued job of the stage would borrow.
///
/// Only a folder of a LIVE toolchain is kept (the bare hex of the image artifacts that a running or queued job names, or
/// of the images those jobs run), or one of no toolchain: a folder of a toolchain no job names is warm for nothing. A new
/// image has a new key, and the folders of the old one (109 GB in the proof run 10g) are dead from then on; held as "the
/// newest of their stage" they sat over the quota for good.
pub fn best_per_stage<'a>(
    b: &saman::Blocking,
    root: &Path,
    reg: &Register,
    ids: impl IntoIterator<Item = &'a str>,
    live: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut best: BTreeMap<(PathBuf, String), (UseOrder, &'a str)> = BTreeMap::new();
    for id in ids {
        let Some(rel) = id.strip_prefix(ID_PREFIX) else {
            continue;
        };
        if toolchain_of_id(id).is_some_and(|t| !live.contains(&t)) {
            continue;
        }
        let dir = root.join(POOL).join(rel);
        let meta = read_meta(b, &dir);
        if meta.stage.is_empty() {
            continue;
        }
        let key = (
            dir.parent().map(Path::to_path_buf).unwrap_or_default(),
            meta.stage,
        );
        let used = reg.use_order(id);
        let slot = best.entry(key).or_insert((used, id));
        if used > slot.0 {
            *slot = (used, id);
        }
    }
    best.into_values().map(|(_, id)| id.to_string()).collect()
}

/// The toolchain each output's pool used last, as the bare hex ([`toolchain_of_id`]): for every `<project>/<trust>/<role>/
/// <output>` the toolchain of the folder borrowed most recently (equal times keep every one of them), read from the
/// folders' own records. A runner that has no job names no toolchain at all ([`toolchains_named`]), yet what it built last
/// is the warm start of the next run: that toolchain is live until another is used.
pub fn newest_toolchains<'a>(
    reg: &Register,
    ids: impl IntoIterator<Item = &'a str>,
) -> BTreeSet<String> {
    let mut newest: BTreeMap<String, (UseOrder, BTreeSet<String>)> = BTreeMap::new();
    for id in ids {
        let Some(rel) = id.strip_prefix(ID_PREFIX) else {
            continue;
        };
        let parts: Vec<&str> = rel.split('/').collect();
        // `<project>/<trust>/<role>/<toolchain>/<output>/oK`
        let (Some(toolchain), [project, trust, role, _, output, _]) =
            (toolchain_of_id(id), parts.as_slice())
        else {
            continue;
        };
        let at = reg.use_order(id);
        let slot = newest
            .entry(format!("{project}/{trust}/{role}/{output}"))
            .or_insert_with(|| (at, BTreeSet::new()));
        if at > slot.0 {
            *slot = (at, BTreeSet::new());
        }
        if at == slot.0 {
            slot.1.insert(toolchain);
        }
    }
    newest.into_values().flat_map(|(_, t)| t).collect()
}

/// What the plan does with the pool folders of IDS ([`pool_folders`]).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PoolFolders {
    /// The newest folder of each stage of a live toolchain: held until the stop floor ([`best_per_stage`]).
    pub kept: BTreeSet<String>,
    /// The folders of a toolchain that is not live: no job can borrow them again, so the plan takes them before any other
    /// item (`PlanPins::dead`).
    pub dead: BTreeSet<String>,
    /// The role of each pool folder ([`role_of_id`]): the plan splits the quota by it.
    pub roles: BTreeMap<String, Role>,
    /// The role of each cache ([`role_of_cache_id`]): the plan never takes the cache of a role with a job.
    pub cache_roles: BTreeMap<String, Role>,
}

/// The pool folders of IDS, sorted for the plan. A toolchain is live when a running or queued job names it (PINS) or its
/// output's pool used it last ([`newest_toolchains`]); a folder of any other is dead: a superseded image has a new key
/// and its folders are never borrowed again.
pub fn pool_folders<'a, I>(
    b: &saman::Blocking,
    root: &Path,
    reg: &Register,
    ids: I,
    pins: &forseti::disk::plan::PlanPins,
) -> PoolFolders
where
    I: IntoIterator<Item = &'a str> + Clone,
{
    let mut live = toolchains_named(pins);
    live.extend(newest_toolchains(reg, ids.clone()));
    let dead = ids
        .clone()
        .into_iter()
        .filter(|id| id.starts_with(ID_PREFIX))
        .filter(|id| toolchain_of_id(id).is_some_and(|t| !live.contains(&t)))
        .map(str::to_string)
        .collect();
    let roles = ids
        .clone()
        .into_iter()
        .filter_map(|id| role_of_id(id).map(|r| (id.to_string(), r)))
        .collect();
    let cache_roles = ids
        .clone()
        .into_iter()
        .filter_map(|id| role_of_cache_id(id).map(|r| (id.to_string(), r)))
        .collect();
    PoolFolders {
        kept: best_per_stage(b, root, reg, ids, &live),
        dead,
        roles,
        cache_roles,
    }
}

/// Which rule of the guard's order took pool folder ID (a register id): it holds nothing, no stage borrowed it, or it is
/// a stage's older folder. None: ID is no pool folder. The plan's `Why::Folder` carries it.
pub fn removal_class(
    b: &saman::Blocking,
    root: &Path,
    id: &str,
) -> Option<forseti::disk::FolderRule> {
    use forseti::disk::FolderRule;
    let dir = root.join(POOL).join(id.strip_prefix(ID_PREFIX)?);
    Some(if blocks_bytes(b, &dir.join("data")) == 0 {
        FolderRule::Empty
    } else if read_meta(b, &dir).stage.is_empty() {
        FolderRule::NoStage
    } else {
        FolderRule::NotNewest
    })
}

/// The entries under DIR that a prune takes: those whose name carries a unit key (KEY, or a bare 16-hex folder name of
/// cargo's per-unit layout, `build/<package>/<hash>/`) that USED does not name. A folder with no key of its own is searched
/// down to two levels (the package folders of that layout). SEEN counts the entries that carried a unit key, used or not:
/// zero in a folder that has files means the rule does not fit the tool's layout.
pub(super) fn unused_units(
    b: &saman::Blocking,
    dir: &Path,
    (key, used): (&regex::Regex, &BTreeSet<&str>),
    depth: u8,
    seen: &mut usize,
) -> Vec<PathBuf> {
    let mut out = vec![];
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return out;
    };
    for e in rd.flatten() {
        let name = e.file_name();
        let name = name.to_str().unwrap_or_default();
        let bare = name.len() == 16 && name.bytes().all(|c| c.is_ascii_hexdigit());
        let unit = if bare {
            Some(format!("-{name}"))
        } else {
            key.find_iter(name).last().map(|m| m.as_str().to_string())
        };
        match unit {
            Some(u) => {
                *seen += 1;
                if !used.contains(u.as_str()) {
                    out.push(e.path());
                }
            }
            None if depth > 0 && e.file_type().is_ok_and(|t| t.is_dir()) => {
                out.extend(unused_units(b, &e.path(), (key, used), depth - 1, seen));
            }
            None => {}
        }
    }
    out
}
