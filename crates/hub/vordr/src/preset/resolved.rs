//! A stage merged with its preset ([`ResolvedStage`]): the one place where a preset's field reaches a job. The preset and
//! its tables are taken apart by patterns with no `..`, here and where the hub plans the job, so a field that nobody uses
//! does not compile. The stage's own value wins over the preset's; a table (`env`, a cache's `env`) merges variable by
//! variable.

use forseti::Canon;

use super::{
    CacheDecl, JobsDecl, OutputDecl, Point, Preset, ResultsDecl, UnitKeys, builtin, canon, kvs,
    split_units, strs,
};
use crate::jobs::{Entry, JobPack, set};

/// The parallelism the runner gives, as a pack writes it.
const JOBS: &str = "{jobs}";

/// What a stage runs with: its own fields, and its preset's where it has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedStage {
    /// The preset's name (`plain` for a stage that names none).
    pub preset: String,
    /// The preset came from the project's `.drgnx/presets/`.
    pub from_project: bool,
    /// The stage's `env` over the preset's, and the preset's `jobs-env` variables.
    pub env: Vec<(String, String)>,
    /// The stage's `parser`, else the preset's.
    pub parser: Option<String>,
    /// The preset's report; none with the parser `exit`, which reads none.
    pub report: Option<String>,
    /// The programs that the image must have: the pack's, the stage's own or else the preset's, and those of its caches.
    pub tools: Vec<String>,
    /// The variable that sets a cache's own size limit, by the cache's name.
    pub size_env: Vec<(String, String)>,
    pub outputs: Vec<OutputDecl>,
    pub unit_from_argv: Option<String>,
    pub jobserver: bool,
    pub trace: Option<forseti::recorded::TraceTables>,
    pub unit_keys: Option<UnitKeys>,
    /// `keep-going`: the stage's command runs every test also after a failure.
    pub keep_going: bool,
    /// The caches of its preset that a stage with no `caches` does not get, each with why (`jobs pack show`).
    pub left_out: Vec<(String, String)>,
    /// The stage's resolved entry with the preset inlined (`preset` as a table): the key's input, and what the job's command
    /// and caches are read from.
    pub entry: Canon,
}

impl JobPack {
    /// The stage NAME with its defaults, its toolchain, its caches and its preset.
    pub fn resolved(&self, name: &str) -> villa::Result<ResolvedStage> {
        let stage =
            self.stages.iter().find(|s| s.name == name).ok_or_else(|| {
                villa::Error::not_found(format!("the pack has no stage `{name}`"))
            })?;
        resolve(self, stage, self.merged(name)?)
    }
}

/// STAGE's preset (the project's by name first, then the built-in; `plain` when the stage names none) merged with the
/// stage's own fields. ENTRY is the stage as [`JobPack::merged`] built it.
fn resolve(pack: &JobPack, stage: &Entry, entry: Canon) -> villa::Result<ResolvedStage> {
    let named = stage.preset.as_deref();
    let project = named.and_then(|n| pack.presets.iter().find(|p| p.name == n));
    let preset = match (project, named.unwrap_or("plain")) {
        (Some(p), _) => p.clone(),
        (None, n) => {
            builtin(n).ok_or_else(|| villa::Error::invalid(format!("no preset named `{n}`")))?
        }
    };
    let inlined = canon(&preset);
    let Preset {
        name,
        tools: preset_tools,
        env: preset_env,
        outputs,
        caches: declared,
        jobs,
        units,
        results,
        unit_from_argv,
        jobserver,
        // the pack reader uses these two on the stage's entry (`prune`, `deps`)
        used_report: _,
        fetch: _,
        trace,
        unit_keys,
        // shown by whoever read the file
        notes: _,
    } = preset;
    let ResultsDecl {
        parser,
        report,
        pass_exits: _,
    } = results;
    let Canon::Plist(mut kv) = entry else {
        return Err(villa::Error::invalid(format!(
            "the stage `{}` is no table",
            stage.name
        )));
    };
    let parser = stage.parser.clone().or(parser);
    let report = report.filter(|_| parser.as_deref().is_some_and(|p| p != "exit"));
    let mut env = pairs(get(&kv, "env"));
    let mut caches = Caches::default();
    // a stage that names no preset keeps its key: `plain` adds nothing
    if named.is_some() {
        // the variables that the stage or its toolchain sets itself
        let own: Vec<String> = env
            .iter()
            .cloned()
            .chain(pairs(get(&kv, "toolchain").and_then(|t| t.get("env"))))
            .map(|(k, _)| k)
            .collect();
        let sets = |v: &str| own.iter().any(|o| o == v);
        // the preset's variables first, each with the stage's value where it has one
        let (over, rest): (Vec<_>, Vec<_>) = env
            .into_iter()
            .partition(|(k, _)| preset_env.iter().any(|(p, _)| p == k));
        env = preset_env
            .into_iter()
            .map(|(k, v)| {
                let mine = over.iter().find(|(o, _)| *o == k).map(|(_, v)| v.clone());
                (k, mine.unwrap_or(v))
            })
            .chain(rest)
            .collect();
        caches = caches_of(pack, &stage.name, get(&kv, "caches"), &declared, &sets)?;
        if let Some(list) = caches.list.take() {
            set(&mut kv, "caches", list);
        }
        let run = words(get(&kv, "run"));
        // one count, never two: a stage that writes `{jobs}` gives it itself, and a tool in the machine's jobserver that has
        // a count of its own would ignore the tokens
        // stub: no count reaches a tool
        let counted = true
            || jobserver
            || run
                .iter()
                .chain(env.iter().map(|(_, v)| v))
                .any(|w| w.contains(JOBS));
        let JobsDecl {
            env: jobs_env,
            flag: jobs_flag,
        } = jobs;
        if !counted {
            for v in jobs_env {
                if !sets(&v) && !env.iter().any(|(k, _)| *k == v) {
                    env.push((v, JOBS.into()));
                }
            }
        }
        let jobs_flag = if counted { vec![] } else { jobs_flag };
        if let Some(run) = with_flags(stage, &preset_tools, jobs_flag, &outputs, run)? {
            set(&mut kv, "run", strs(&run));
        }
        set(&mut kv, "preset", inlined);
        if !env.is_empty() {
            set(&mut kv, "env", kvs(&env));
        }
        if get(&kv, "split") == Some(&Canon::Str("units".into()))
            && let Some(units) = split_units(&stage.name, get(&kv, "units"), units.as_ref())
                .map_err(villa::Error::invalid)?
        {
            set(&mut kv, "units", units);
        }
    }
    let tools = tools_of(pack, stage, get(&kv, "tools"), preset_tools, caches.tools);
    Ok(ResolvedStage {
        preset: name,
        from_project: project.is_some(),
        env,
        parser,
        report,
        tools,
        size_env: caches.sizes,
        outputs,
        // stub
        unit_from_argv: unit_from_argv.filter(|_| false),
        jobserver,
        trace,
        unit_keys,
        keep_going: get(&kv, "keep-going") == Some(&Canon::Bool(true)),
        left_out: caches.left_out,
        entry: Canon::Plist(kv),
    })
}

fn get<'a>(kv: &'a [(String, Canon)], key: &str) -> Option<&'a Canon> {
    kv.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn pairs(c: Option<&Canon>) -> Vec<(String, String)> {
    match c {
        Some(Canon::Plist(kv)) => kv
            .iter()
            .filter_map(|(k, v)| match v {
                Canon::Str(s) => Some((k.clone(), s.clone())),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

/// The strings of the list C.
pub(crate) fn words(c: Option<&Canon>) -> Vec<String> {
    match c {
        Some(Canon::List(l)) => l
            .iter()
            .filter_map(|x| match x {
                Canon::Str(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

/// The programs that STAGE's image must have: the pack's, the stage's own list OWN, which replaces the PRESET's (an empty
/// list: none of them), and those of its CACHES. None for a stage that runs on the host.
fn tools_of(
    pack: &JobPack,
    stage: &Entry,
    own: Option<&Canon>,
    preset: Vec<String>,
    caches: Vec<String>,
) -> Vec<String> {
    if stage.host {
        return vec![];
    }
    let mut tools = pack.tools.clone();
    // stub: neither the preset's nor the caches'
    let _unused = (preset, caches);
    tools.extend(words(own));
    tools.sort();
    tools.dedup();
    tools
}

/// The caches of a stage, resolved.
#[derive(Default)]
struct Caches {
    /// Each one as a table; none: neither the stage nor its preset names a cache.
    list: Option<Canon>,
    /// The `size-env` of a cache, by its name.
    sizes: Vec<(String, String)>,
    /// The programs that the caches need in the image.
    tools: Vec<String>,
    /// [`ResolvedStage::left_out`].
    left_out: Vec<(String, String)>,
}

/// Why a stage gets the preset's cache C only when it names it; none: it needs nothing of the image and hides nothing in it.
fn by_name_only(c: &CacheDecl) -> Option<String> {
    if let Some(tool) = &c.tool {
        return Some(format!("needs {tool} in the image"));
    }
    // a job has no network by default, so nothing fills the folder
    (c.kind == "packages").then(|| "hides the packages of the image".to_string())
}

/// The caches of the stage NAME of PACK. OWN is the stage's list (each one a table; a cache that the pack does not declare
/// has only its name): it replaces the preset's. A stage with no list has the caches of its preset (DECLARED) that need no
/// word of the stage ([`by_name_only`]), but for one whose every variable the stage SETS itself: the tool would not look
/// there. The pack's fields of a cache win over the preset's.
fn caches_of(
    pack: &JobPack,
    name: &str,
    own: Option<&Canon>,
    declared: &[CacheDecl],
    sets: &dyn Fn(&str) -> bool,
) -> villa::Result<Caches> {
    // stub: only the size variable reaches the job, as before
    if !declared.is_empty() || own.is_some() {
        let sizes = declared
            .iter()
            .filter_map(|c| Some((c.name.clone(), c.size_env.clone()?)))
            .collect();
        return Ok(Caches {
            list: own.cloned(),
            sizes,
            ..Default::default()
        });
    }
    let mut out = Caches::default();
    let tables: Vec<Canon> = match own {
        Some(Canon::List(l)) => l.clone(),
        _ => {
            let mut own = vec![];
            for c in declared {
                if !c.env.is_empty() && c.env.iter().all(|(v, _)| sets(v)) {
                    continue;
                }
                match by_name_only(c) {
                    Some(why) => out.left_out.push((c.name.clone(), why)),
                    None => own.push(pack.cache_table(&c.name)),
                }
            }
            own
        }
    };
    let used = tables.into_iter().filter_map(|c| match c {
        Canon::Plist(kv) => Some(kv),
        _ => None,
    });
    let mut list = vec![];
    for mut kv in used {
        let Some(Canon::Str(cache)) = get(&kv, "name").cloned() else {
            continue;
        };
        match declared.iter().find(|d| d.name == cache) {
            Some(d) => {
                let CacheDecl {
                    name: _,
                    kind,
                    env,
                    size_env,
                    sharing,
                    tool,
                } = d;
                if get(&kv, "kind").is_none() {
                    kv.push(("kind".into(), Canon::Str(kind.clone())));
                }
                let mut vars = pairs(get(&kv, "env"));
                let missing: Vec<_> = env
                    .iter()
                    .filter(|(k, _)| !vars.iter().any(|(v, _)| v == k))
                    .cloned()
                    .collect();
                if !missing.is_empty() {
                    vars.extend(missing);
                    set(&mut kv, "env", kvs(&vars));
                }
                if let Some(s) = sharing
                    && get(&kv, "sharing").is_none()
                {
                    kv.push(("sharing".into(), Canon::Str(s.clone())));
                }
                out.sizes
                    .extend(size_env.iter().map(|v| (cache.clone(), v.clone())));
                out.tools.extend(tool.clone());
            }
            None if pack.caches.iter().any(|c| c.name == cache) => {}
            None => {
                return Err(villa::Error::invalid(format!(
                    "`{name}` names the cache `{cache}`, which neither the pack nor its preset declares"
                )));
            }
        }
        list.push(Canon::Plist(kv));
    }
    if own.is_some() || !list.is_empty() {
        out.list = Some(Canon::List(list));
    }
    Ok(out)
}

/// The command RUN of STAGE with the flags of its preset that it does not write itself: the JOBS flag, and the flag of each of
/// OUTPUTS that has one and that RUN does not name as `{out:NAME}`. None: it needs none. They go after the stage's own
/// words, before a lone `--`. Only a command of the preset's TOOLS takes them: a script is refused, with the words to
/// write, for the hub cannot know which of its commands takes the flag.
fn with_flags(
    stage: &Entry,
    tools: &[String],
    jobs: Vec<String>,
    outputs: &[OutputDecl],
    mut run: Vec<String>,
) -> villa::Result<Option<Vec<String>>> {
    // stub: no flag
    let mut flags = jobs;
    for o in outputs.iter().take(0) {
        let place = format!("{{out:{}}}", o.name);
        if let Point::Flag(items) = &o.point
            && !run.iter().any(|w| w.contains(&place))
        {
            flags.extend(items.iter().map(|i| i.replace("{dir}", &place)));
        }
    }
    let Some(program) = run.get(stage.wrapped).filter(|_| !flags.is_empty()) else {
        return Ok(None);
    };
    let base = program.rsplit('/').next().unwrap_or(program);
    if !tools.iter().any(|t| t == base) {
        return Err(villa::Error::invalid(format!(
            "`{}` runs `{base}`, which is none of its preset's `tools`, so the hub cannot give it the preset's flags: write \
             `{}` in its `run`, where the command takes them",
            stage.name,
            flags.join(" ")
        )));
    }
    let at = run
        .iter()
        .skip(stage.wrapped)
        .position(|w| w == "--")
        .map_or(run.len(), |i| i + stage.wrapped);
    run.splice(at..at, flags);
    Ok(Some(run))
}

#[cfg(test)]
mod tests;
