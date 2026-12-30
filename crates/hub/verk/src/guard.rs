//! The guard, the report rate limit and the text rules for what an agent sends (Task 7).
//!
//! - **The guard** (`drgnx-coord-mcp--guard`): every tool refuses an argument that names an identity
//!   ([`IDENTITY_ARGS`]), and every call of a caller whose identity is the user ([`Identity::check`]).  The tools'
//!   schemas leave those names out, so `mimir`'s typed check would refuse them as unknown keys; the guard is the
//!   second layer, run in [`Tool::check`] before the typed check and again in [`Tool::call`] with the Lisp text.
//!   Every coordination tool is a [`CoordTool`] wrapped by [`guarded`], so no tool can skip it.
//! - **The report limit** (`drgnx-coord-mcp--reporting`, `--held-report`, `--tell-held`): [`REPORT_RATE`] reports a
//!   minute per identity; more are held (nothing written) and a `rate` card tells the user, at most once an hour.
//! - **Text** (`drgnx-coord-mcp--line`, `--text-cut`): [`line`] and [`text_cut`].

use mimir::Fail;
use std::collections::{HashMap, VecDeque};

use mimir::{ArgsError, BoxFuture, Tool, ToolResult, typed};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{Coord, Ctx, Identity, Who};
use norn::write::cards::{NewCard, card_create};
use norn::write::meta::{get_text, put_text};
use urdr::graph::{Class, TxMeta};

/// The arguments that would name who calls (`drgnx-coord-mcp--identity-args`), a session's id among them: a session's
/// socket speaks only for that session, so no tool may take another's id (`session`, `sid`) from its arguments.
pub const IDENTITY_ARGS: [&str; 7] = [
    "agent", "from", "sender", "as", "identity", "session", "sid",
];

/// The first identity name among ARGS' keys (present even with a null value, as `plist-member` sees it).
pub fn identity_arg(args: &Value) -> Option<&'static str> {
    let keys = args.as_object()?;
    IDENTITY_ARGS.into_iter().find(|k| keys.contains_key(*k))
}

/// The guard's refusal of ARGS for WHO, with the Lisp text.
pub(crate) fn refuse_identity_args(args: &Value, who: &Identity) -> Result<(), Fail> {
    match identity_arg(args) {
        Some(k) => Err(Fail::args(format!(
            "No tool takes `{k}': you are {}, from the process that started this server",
            who.id().unwrap_or("nobody (this server only reads)")
        ))),
        None => Ok(()),
    }
}

/// A coordination tool's body: its typed arguments and what it does with them.  [`guarded`] makes it a `mimir`
/// tool.
pub trait CoordTool: Send + Sync + 'static {
    type Args: DeserializeOwned + JsonSchema + Send + 'static;
    /// The Lisp tool's name.
    const NAME: &'static str;
    /// The Lisp tool's description.
    const DESCRIPTION: &'static str;
    /// The tool's answer as text (JSON, or the Lisp's plain text), or its error's text.
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: Self::Args,
    ) -> BoxFuture<'a, Result<String, Fail>>;
}

struct Guarded<T>(T);

/// TOOL behind the guard, as a `mimir` tool of the coordination server.
pub fn guarded<T: CoordTool>(tool: T) -> Box<dyn Tool<Ctx>> {
    Box::new(Guarded(tool))
}

/// The text of the check's refusal of an identity name (the call's refusal is [`refuse_identity_args`]'s).
pub const NO_IDENTITY_ARG: &str = "tools never take an identity";

/// What `tools/list` carries once per tool, trimmed without losing a meaning: the root's own description (the tool's
/// description says it), a scalar type's description (it restates the `pattern` / `maxLength` next to it) and an empty
/// `default` list (an absent list is empty).  Only the advertised schema changes; [`Tool::check`] uses the type.
fn compact_schema(schema: &mut Value) {
    fn scalar_with_limits(def: &Value) -> bool {
        def.get("type").is_some_and(Value::is_string)
            && (def.get("pattern").is_some() || def.get("maxLength").is_some())
    }
    fn drop_empty_defaults(v: &mut Value) {
        match v {
            Value::Object(m) => {
                if m.get("default")
                    .is_some_and(|d| d.as_array().is_some_and(Vec::is_empty))
                {
                    m.remove("default");
                }
                m.values_mut().for_each(drop_empty_defaults);
            }
            Value::Array(a) => a.iter_mut().for_each(drop_empty_defaults),
            _ => {}
        }
    }
    if let Some(root) = schema.as_object_mut() {
        root.remove("description");
        if let Some(Value::Object(defs)) = root.get_mut("$defs") {
            for def in defs.values_mut() {
                if scalar_with_limits(def) {
                    def.as_object_mut().map(|d| d.remove("description"));
                }
            }
        }
    }
    drop_empty_defaults(schema);
}

impl<T: CoordTool> Tool<Ctx> for Guarded<T> {
    fn name(&self) -> &'static str {
        T::NAME
    }

    fn description(&self) -> &'static str {
        T::DESCRIPTION
    }

    fn input_schema(&self) -> Value {
        let mut schema = typed::<T::Args>().schema();
        compact_schema(&mut schema);
        schema
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        if let Some(k) = identity_arg(args) {
            return Err(ArgsError {
                path: k.into(),
                message: NO_IDENTITY_ARG.into(),
            });
        }
        typed::<T::Args>().check(args)
    }

    fn call<'a>(&'a self, ctx: &'a Ctx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let (done, note) =
                match super::kept::judged(guarded_call(&self.0, &ctx.0, &ctx.1, args)).await {
                    Ok(out) => out,
                    Err(moved) => {
                        return ToolResult::Err(super::kept::said_of_writer(moved, T::NAME));
                    }
                };
            match done {
                Ok(mut text) => {
                    if let Some(note) = note {
                        text = format!("{text}\n{note}");
                    }
                    ToolResult::Ok {
                        text,
                        structured: None,
                    }
                }
                Err(mut fail) => {
                    if let Some(note) = note {
                        fail.message = format!("{}; {note}", fail.message);
                    }
                    let listed =
                        super::table::row_of(T::NAME).is_none_or(|r| r.codes.contains(&fail.code));
                    if !listed {
                        tracing::error!(
                            tool = T::NAME,
                            code = fail.code.word(),
                            "an error code that the tool's row does not list"
                        );
                    }
                    ToolResult::Err(fail)
                }
            }
        })
    }
}

/// The guard, then the tool: the identity first, then the identity arguments (`drgnx-coord-mcp--guard`'s order), then
/// the role rule of the tool's row ([`role_checked`]), then the typed arguments; the body gets the caller with its role
/// as read for this call.
async fn guarded_call<T: CoordTool>(
    tool: &T,
    coord: &Coord,
    who: &Identity,
    args: Value,
) -> Result<String, Fail> {
    who.check()?;
    refuse_identity_args(&args, who)?;
    let who = role_checked(coord, who, T::NAME).await?;
    let args = typed::<T::Args>().decode(&args).map_err(Fail::from)?;
    tool.run(coord, &who, args).await
}

/// The refusal's words for a chat that calls a tool that changes a record of the project.
pub const CHAT_CHANGES_NO_RECORD: &str = "a chat changes no record of the project";

/// The refusal's words for a caller other than the manager that calls a manager's tool.
pub const MANAGERS_ONLY: &str =
    "is the manager's: the user binds an agent as manager (`drgnx outside bind --role manager`)";

/// The role rule of the tool TOOL's row ([`super::table::TOOL_TABLE`]) for WHO, checked before the body runs. The role
/// is read once per call: a hub session's from its session record (a session the hub has no record of is a worker),
/// an outside agent's from the user's binding for its kind and folder, read now. The answer is WHO with that role,
/// which the body and the matrix use; a refusal names the role and the rule (an unbound agent: the bind command).
pub(crate) async fn role_checked(
    coord: &Coord,
    who: &Identity,
    tool: &str,
) -> Result<Identity, Fail> {
    let writes = super::table::row_of(tool).map_or(super::table::Writes::None, |r| r.writes);
    role_with(coord, who, tool, writes).await
}

/// [`role_checked`] for a tool with the rule WRITES of its own: a tool with many ops (`tx`) has the rule of the op that is
/// called, not of its first row.
pub(crate) async fn role_with(
    coord: &Coord,
    who: &Identity,
    tool: &str,
    mut writes: super::table::Writes,
) -> Result<Identity, Fail> {
    use super::table::Writes;
    use norn::matrix::Role;
    // the loop's records are the manager's when the user set it so (`work.loop-records-need-manager`), read now
    if writes == Writes::BoundNotChat
        && super::table::LOOP_RECORDS.contains(&tool)
        && coord.hub().loop_records_need_manager()
    {
        writes = Writes::Manager;
    }
    // the role, read once for this call
    let (who, role) = match who {
        // a hub session its record names no role for is a worker
        Identity::Session { sid, .. } => (
            who.clone(),
            Some(coord.hub().session_role(sid).await.unwrap_or(Role::Worker)),
        ),
        Identity::Outside {
            kind,
            home: Some(home),
            ..
        } => {
            let (kind, home) = (kind.clone(), home.clone());
            let role = coord
                .db()
                .read(move |c| Ok(norn::bindings::role_at(c, &kind, &home)?))
                .await
                .map_err(crate::fail::of_coord)?;
            (who.clone().with_role(role), role)
        }
        Identity::Outside { .. } => (who.clone().with_role(None), None),
        // a caller with no identity only reads: the body says so, but it is never a manager
        Identity::None if writes == Writes::Manager => {
            return Err(Fail::needs_user(format!("{tool} {MANAGERS_ONLY}")));
        }
        Identity::None => return Ok(who.clone()),
    };
    let outside = matches!(who, Identity::Outside { .. });
    let word = |r: Role| match r {
        Role::Manager => "manager",
        Role::Worker => "worker",
        Role::Chat => "chat",
    };
    match (writes, role) {
        (Writes::None | Writes::Any, _) => Ok(who),
        // an outside agent the user did not bind: the bind command to ask for
        (Writes::Bound | Writes::BoundNotChat | Writes::Manager, None) if outside => Err(
            Fail::needs_user(super::identity::outside_refusal(tool, &who)),
        ),
        // the tools that change files: a chat has its own two for that, and is told their names
        (Writes::BoundNotChat, Some(Role::Chat)) if matches!(tool, "change" | "tx") => {
            Err(Fail::refused(format!(
                "{tool}: you act as chat here, and {CHAT_CHANGES_NO_RECORD} with {tool}; to change a file use \
                 edit_file {{path, old, new}} or write_file {{path, content}}"
            )))
        }
        (Writes::BoundNotChat, Some(Role::Chat)) => Err(Fail::refused(format!(
            "{tool}: you act as chat here, and {CHAT_CHANGES_NO_RECORD}; read it, or tell the user (work op=note, \
             work op=ask, work op=send)"
        ))),
        (Writes::Manager, Some(r)) if r != Role::Manager => Err(Fail::needs_user(format!(
            "{tool} {MANAGERS_ONLY}; you act as {} here",
            word(r)
        ))),
        _ => Ok(who),
    }
}

// ---- the report limit ----

/// Reports one identity may make a minute (`drgnx-coord-report-rate`).
pub const REPORT_RATE: usize = 20;
/// The user is told of held reports at most this often per identity, in seconds.
const TELL_EVERY: f64 = 3600.0;

/// The report limit's memory (`drgnx-coord-mcp--reports`, `--told`), per identity.  One per hub, so it counts an
/// agent's reports across its connections; a hub started again starts counting again, and the store's
/// `rate-told:ID` keeps the card to one an hour.
#[derive(Default)]
pub struct Rates {
    /// When each identity's recent reports came, newest first.
    reports: HashMap<String, VecDeque<f64>>,
    /// When the user was last told an identity's reports were held.
    told: HashMap<String, f64>,
}

/// Past this many identities in [`Rates`], a report prunes what can no longer change an answer.
const PRUNE_AT: usize = 256;

impl Rates {
    /// Forget the identities whose newest report is over a minute old (their count is zero again) and whose held
    /// notice is over [`TELL_EVERY`] old: neither can change what a report is told.
    fn prune(&mut self, now: f64) {
        self.reports
            .retain(|_, r| r.front().is_some_and(|&at| at > now - 60.0));
        self.told.retain(|_, &mut at| now - at < TELL_EVERY);
    }
}

/// The answer of a held report.
fn held_text() -> String {
    format!(
        "HELD: more than {REPORT_RATE} reports a minute ({REPORT_RATE} a minute is the limit) — this one was not recorded.  Report less often: one work op=report_edit names many paths."
    )
}

/// `string-to-number`: text that is not a number reads as 0.
fn lisp_number(s: &str) -> f64 {
    s.trim().parse().unwrap_or(0.0)
}

impl Coord {
    /// `None` when ME may report now (the report is counted); else the answer of a held report, nothing written
    /// (`drgnx-coord-mcp--held-report`).  JOB is the job a `rate` card belongs to.
    pub async fn held_report(&self, me: &str, job: Option<&str>) -> Option<String> {
        let now = self.now();
        let tell = {
            let mut rates = saman::lock(&self.rates);
            if rates.reports.len() > PRUNE_AT {
                rates.prune(now);
            }
            let recent = rates.reports.entry(me.to_owned()).or_default();
            let keep = recent.iter().take_while(|&&at| at > now - 60.0).count();
            recent.truncate(keep);
            if recent.len() < REPORT_RATE {
                recent.push_front(now);
                return None;
            }
            match rates.told.get(me) {
                Some(&told) if now - told < TELL_EVERY => false,
                _ => {
                    rates.told.insert(me.to_owned(), now);
                    true
                }
            }
        };
        if tell {
            self.tell_held(me, job, now).await;
        }
        Some(held_text())
    }

    /// Tell the user (a `rate` card) that ME's reports are held, unless the store says it was told within the hour
    /// (`drgnx-coord-mcp--tell-held`).  Best effort: a failed write tells nobody and fails nothing.
    async fn tell_held(&self, me: &str, job: Option<&str>, now: f64) {
        let (who, job) = (me.to_owned(), job.map(str::to_owned));
        // the card is the hub's note to the user, not the agent's own write
        let meta = TxMeta::new("hub", Class::System, "mcp:rate-card");
        let told = self
            .db
            .write(meta, move |tx| {
                let key = format!("rate-told:{who}");
                let stamp = get_text(tx.sql(), &key)?;
                if let Some(last) = stamp.as_deref().map(lisp_number)
                    && now - last < TELL_EVERY
                {
                    return Ok(Some(last));
                }
                put_text(tx, &key, &now.to_string())?;
                card_create(
                    tx,
                    NewCard {
                        job,
                        task: None,
                        kind: Some("rate".into()),
                        title: Some(format!(
                            "{who} reports too fast: more than {REPORT_RATE} a minute are held, not recorded"
                        )),
                        data: Some(json!({"agent": who, "rate": REPORT_RATE})),
                    },
                    now,
                )?;
                Ok(None)
            })
            .await;
        match told {
            Ok(Some(last)) => {
                saman::lock(&self.rates).told.insert(me.to_owned(), last);
            }
            Ok(None) => self.hub.notify(),
            Err(e) => tracing::debug!("the rate card for {me} was not written: {e}"),
        }
    }
}

// ---- text ----

fn is_control(c: char) -> bool {
    runstav::text::CONTROL.iter().any(|r| r.contains(&c))
}

/// `string-trim`'s default: spaces, tabs, newlines and returns at both ends.
pub fn lisp_trim(s: &str) -> &str {
    s.trim_matches([' ', '\t', '\n', '\r'])
}

/// TEXT as one line of at most MAX characters (`drgnx-coord-mcp--line`): each run of control characters (newline
/// and tab among them) one space, trimmed, cut with no `…`; `None` when absent or blank.  For names (80), branches,
/// plans, commands, options and task labels (200).
pub fn line(text: Option<&str>, max: usize) -> Option<String> {
    let text = text?;
    let mut out = String::with_capacity(text.len());
    let mut run = false;
    for c in text.chars() {
        if is_control(c) {
            if !run {
                out.push(' ');
            }
            run = true;
        } else {
            out.push(c);
            run = false;
        }
    }
    let line = lisp_trim(&out);
    (!line.is_empty()).then(|| line.chars().take(max).collect())
}

/// The longest question or message text an agent sends, in characters (`drgnx-coord-mcp--text-max`).
pub const TEXT_MAX: usize = 2000;

/// TEXT (WHAT names it in the error) cleaned for the user to read and how many characters were cut off
/// (`drgnx-coord-mcp--text-cut`): control characters other than newline and tab become spaces, trimmed, at most
/// [`TEXT_MAX`] characters.  An error when it is absent or blank.
pub(crate) fn text_cut(text: Option<&str>, what: &str) -> Result<(String, usize), Fail> {
    let clean: String = text
        .unwrap_or("")
        .chars()
        .map(|c| {
            if is_control(c) && !matches!(c, '\n' | '\t') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let clean = lisp_trim(&clean);
    if clean.is_empty() {
        return Err(Fail::args(format!("{what} is required")));
    }
    let n = clean.chars().count();
    Ok((
        clean.chars().take(TEXT_MAX).collect(),
        n.saturating_sub(TEXT_MAX),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Hub, SessionRow};
    use serde::Deserialize;
    use std::path::PathBuf;
    use std::sync::Arc;

    struct NoHub;

    impl Hub for NoHub {
        fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
            Box::pin(async { None::<Vec<SessionRow>> })
        }
        fn notify(&self) {}
    }

    /// A hub whose setting `work.loop-records-need-manager` is ON, and whose sessions are workers.
    struct LoopHub(bool);

    impl Hub for LoopHub {
        fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
            Box::pin(async { None::<Vec<SessionRow>> })
        }
        fn notify(&self) {}
        fn session_role<'a>(&'a self, _sid: &'a str) -> BoxFuture<'a, Option<norn::matrix::Role>> {
            Box::pin(async { Some(norn::matrix::Role::Worker) })
        }
        fn loop_records_need_manager(&self) -> bool {
            self.0
        }
    }

    #[test]
    fn the_setting_makes_the_loop_records_the_managers_and_no_other_row() {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let who = Identity::Session {
                agent: "s-1".into(),
                sid: "s1".into(),
                profile: None,
                job: None,
                task: None,
                home: PathBuf::from("/w"),
            };
            for (on, dispatch_ok) in [(false, true), (true, false)] {
                let coord = Coord::new(
                    norn::scope::testkit::coord_at(dir.path().join(format!("work{on}.db"))).await,
                    Arc::new(LoopHub(on)),
                );
                for name in ["dispatch", "ruling_add"] {
                    let r = role_checked(&coord, &who, name).await;
                    assert_eq!(
                        r.is_ok(),
                        dispatch_ok,
                        "{name} with the setting {on}: {r:?}"
                    );
                    if !dispatch_ok {
                        assert!(r.unwrap_err().message.contains(MANAGERS_ONLY), "{name}");
                    }
                }
                // a row that is not the loop's is the setting's no matter what
                assert!(role_checked(&coord, &who, "plan_write").await.is_ok());
            }
        })
    }

    /// A tool whose schema lists `agent` (no coordination tool's does): only the guard stands in the way.
    #[derive(Deserialize, JsonSchema)]
    struct Loose {
        #[allow(dead_code)]
        agent: Option<String>,
    }

    struct Ran;

    impl CoordTool for Ran {
        type Args = Loose;
        const NAME: &'static str = "loose";
        const DESCRIPTION: &'static str = "a tool that would take an identity";
        fn run<'a>(
            &'a self,
            _: &'a Coord,
            _: &'a Identity,
            _: Loose,
        ) -> BoxFuture<'a, Result<String, Fail>> {
            Box::pin(async { Ok::<String, Fail>("ran".to_string()) })
        }
    }

    #[test]
    fn refuses_identity_names_even_if_a_schema_allowed_them() {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let coord = Coord::new(
                norn::scope::testkit::coord_at(dir.path().join("work.db")).await,
                Arc::new(NoHub),
            );
            let tool = guarded(Ran);
            assert_eq!(tool.description(), "a tool that would take an identity");
            assert!(tool.input_schema().to_string().contains("agent"));
            let who = Identity::Session {
                agent: "s-1".into(),
                sid: "s1".into(),
                profile: None,
                job: None,
                task: None,
                home: PathBuf::from("/w"),
            };
            let ctx = (Arc::new(coord), who);
            // the schema takes `agent`, so the typed check alone would let it through
            assert!(typed::<Loose>().check(&json!({"agent": "s-2"})).is_ok());
            let e = tool.check(&json!({"agent": "s-2"})).unwrap_err();
            assert_eq!(
                (e.path.as_str(), e.message.as_str()),
                ("agent", NO_IDENTITY_ARG)
            );
            match tool.call(&ctx, json!({"agent": "s-2"})).await {
                ToolResult::Err(fail) => assert_eq!(
                    fail.message,
                    "No tool takes `agent': you are s-1, from the process that started this server"
                ),
                ToolResult::Ok { text, .. } | ToolResult::Rich { text, .. } => {
                    panic!("the guard let it run: {text}")
                }
            }
            for k in IDENTITY_ARGS {
                let mut args = serde_json::Map::new();
                args.insert(k.into(), Value::Null);
                assert!(tool.check(&Value::Object(args)).is_err(), "{k}");
            }
            // without an identity name the tool runs
            assert!(tool.check(&json!({})).is_ok());
            assert!(matches!(
                tool.call(&ctx, json!({})).await,
                ToolResult::Ok { .. }
            ));
        })
    }

    /// The report limit's memory is bounded: past [`PRUNE_AT`] identities a report forgets those a minute quiet whose
    /// notice has expired, and keeps a recent reporter and a recent notice.
    #[test]
    fn the_report_memory_forgets_what_can_no_longer_matter() {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let coord = Coord::new(
                norn::scope::testkit::coord_at(dir.path().join("work.db")).await,
                Arc::new(NoHub),
            );
            let now = coord.now();
            {
                let mut r = saman::lock(&coord.rates);
                for n in 0..=PRUNE_AT {
                    r.reports
                        .insert(format!("old-{n}"), VecDeque::from([now - 3600.0]));
                    r.told.insert(format!("old-{n}"), now - 2.0 * TELL_EVERY);
                }
                r.reports.insert("busy".into(), VecDeque::from([now - 1.0]));
                r.told.insert("busy".into(), now - 1.0);
            }
            assert!(coord.held_report("me", None).await.is_none());
            let r = saman::lock(&coord.rates);
            let mut kept: Vec<&str> = r.reports.keys().map(String::as_str).collect();
            kept.sort_unstable();
            assert_eq!(kept, ["busy", "me"]);
            assert_eq!(
                r.told.keys().map(String::as_str).collect::<Vec<_>>(),
                ["busy"]
            );
        })
    }

    #[test]
    fn line_is_the_lisp_line() {
        assert_eq!(line(None, 200), None);
        assert_eq!(line(Some(" \n\t "), 200), None);
        assert_eq!(
            line(Some("  a\n\n\tb\u{202e}c  "), 200).as_deref(),
            Some("a b c")
        );
        assert_eq!(line(Some("abcdef"), 3).as_deref(), Some("abc"), "no …");
    }

    #[test]
    fn text_cut_keeps_newlines_and_counts_the_cut() {
        assert_eq!(
            text_cut(Some("  a\nb\u{7}c\t "), "text"),
            Ok(("a\nb c".to_string(), 0))
        );
        assert_eq!(
            text_cut(Some("   "), "question").unwrap_err().message,
            "question is required"
        );
        let (t, cut) = text_cut(Some(&"é".repeat(2005)), "text").unwrap();
        assert_eq!((t.chars().count(), cut), (TEXT_MAX, 5));
    }
}
