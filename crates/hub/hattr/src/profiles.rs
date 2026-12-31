//! The agents' runtime settings (`agents.*` in settings.toml): profiles, routes, the MCP servers and
//! OpenRouter's restrictions, decoded as the Lisp schema `drgnx-agents-config-schema` (core/drgnx-agents.el) has
//! them.  The Lisp schema is the oracle (call 6): a key it does not name is ignored there and here.

use std::marker::PhantomData;

use runstav::methods::gateway::DataCollection;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

/// What a message to a busy agent does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Queue,
    Steer,
    Interrupt,
}

/// The five tracker tools: on by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackerTools {
    On,
    Off,
}

/// Whose CLI a profile starts, so `agents::lock` knows which lock it gets (`:provider
/// claude|codex|kimi|deepseek|agy`): Kimi Code's `kimi acp`, DeepSeek Harness's `dsh --profile acp`, Antigravity
/// CLI's `agy acp`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Claude,
    Codex,
    Kimi,
    #[serde(rename = "deepseek")]
    DeepSeek,
    /// Google's Antigravity CLI (`agy acp`), the only Google agent CLI the hub runs.
    Agy,
}

/// An agent profile (call 6): a name → `(:command LIST :env ("NAME=value"…) :mode M :ai ENV :model M
/// :tracker-tools on|off :doc LINE)`, and the built-in profiles' `:job-safe`.  Consumed by phases 5 and 6.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct AgentProfile {
    /// The alist key.
    #[serde(skip_deserializing)]
    pub name: String,
    /// The program and its arguments.
    pub command: Vec<String>,
    /// `NAME=value` pairs added to its environment.
    #[serde(default)]
    pub env: Vec<String>,
    pub mode: Option<Mode>,
    /// The provider environment it gets (`claude-openrouter`, …).
    pub ai: Option<String>,
    pub model: Option<String>,
    pub tracker_tools: Option<TrackerTools>,
    pub doc: Option<String>,
    /// Whose CLI it starts (`:provider`); none: `AgentProfile::provider` guesses from the command's file names.
    pub provider: Option<Provider>,
    /// A job may run it (the built-in Claude profiles).
    #[serde(default)]
    pub job_safe: bool,
    /// `:acp-v2 auto|off`: whether the hub asks the agent for ACP v2 (a draft); none: `auto` for the profiles named
    /// `claude` and `codex`, `off` for every other ([`AgentProfile::acp_v2`]).
    #[serde(default)]
    pub acp_v2: Option<AcpV2>,
    /// `:login user`: a Codex profile that runs on the user's own ChatGPT sign-in (`~/.codex`), for the user's own
    /// chats only; a job refuses it.  None: a Codex profile with an `ai` chain signs in through the hub's gateway.
    #[serde(default)]
    pub login: Option<Login>,
    /// The agent program of an extension, made from the extension's record at each read; no setting writes it. Such
    /// a profile has no provider: it gets no lock, no login folder and no job.
    #[serde(skip)]
    pub extension: Option<ExtensionAgent>,
}

/// Whose extension an agent profile is, and what it may reach.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionAgent {
    pub id: String,
    /// `name:443`, the only hosts its sessions reach.
    pub hosts: Vec<String>,
}

/// Whose sign-in a Codex profile runs on (`:login`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Login {
    /// The user's own (`~/.codex/auth.json`).
    User,
}

/// Whether the hub asks an agent for ACP v2 (`:acp-v2`).  `auto` asks, and an agent that answers 1 gets v1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AcpV2 {
    Auto,
    Off,
}

impl AgentProfile {
    /// The ACP v2 setting in effect.
    pub fn acp_v2(&self) -> AcpV2 {
        self.acp_v2
            .unwrap_or(if matches!(self.name.as_str(), "claude" | "codex") {
                AcpV2::Auto
            } else {
                AcpV2::Off
            })
    }

    /// The provider: `:provider` when set, else the first of claude, codex, kimi, dsh and agy that a file name in
    /// the command contains (the Lisp's `drgnx-agents--command-agent`); none for anything else (no lock, "not
    /// enforced").
    pub fn provider(&self) -> Option<Provider> {
        // a program of an extension is what its card says and nothing else, whatever its file is called
        if self.extension.is_some() {
            return None;
        }
        self.provider.or_else(|| {
            self.command.iter().find_map(|a| {
                let name = std::path::Path::new(a)
                    .file_name()?
                    .to_str()?
                    .to_lowercase();
                [
                    ("claude", Provider::Claude),
                    ("codex", Provider::Codex),
                    ("kimi", Provider::Kimi),
                    ("dsh", Provider::DeepSeek),
                    ("agy", Provider::Agy),
                    ("antigravity", Provider::Agy),
                ]
                .into_iter()
                .find_map(|(k, p)| name.contains(k).then_some(p))
            })
        })
    }
}

/// Which profiles do a job role: `(ROLE . "name")` or `(ROLE "a" "b")`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AgentRoute {
    pub role: String,
    pub profiles: Vec<String>,
}

/// Which providers OpenRouter may use for the agents' requests: `(:only SLUGS :ignore SLUGS :data-collection
/// deny|allow :zdr t)`.  Any other key is refused.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OpenRouterRestrictions {
    pub only: Option<Vec<String>>,
    pub ignore: Option<Vec<String>>,
    pub data_collection: Option<DataCollection>,
    pub zdr: Option<bool>,
}

/// An alist `((KEY . VALUE)…)` in its order (a map would sort it).
pub(crate) struct Alist<V>(pub Vec<(String, V)>);

impl<'de, V: Deserialize<'de>> Deserialize<'de> for Alist<V> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V2<V>(PhantomData<V>);
        impl<'de, V: Deserialize<'de>> Visitor<'de> for V2<V> {
            type Value = Alist<V>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an alist ((KEY . VALUE) …)")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Alist<V>, A::Error> {
                let mut out = Vec::new();
                while let Some(k) = map.next_key::<String>()? {
                    out.push((k, map.next_value()?));
                }
                Ok(Alist(out))
            }
        }
        d.deserialize_map(V2(PhantomData))
    }
}

/// A provider slug: `^[A-Za-z0-9][A-Za-z0-9._/-]*$`.
pub(crate) fn slug(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gemini CLI is no provider (the user, 2026-11-30: Antigravity only): `gemini` is no `:provider` word, and a
    /// command named for it guesses none.
    #[test]
    fn gemini_is_no_provider_kind() {
        assert!(serde_json::from_str::<Provider>("\"gemini\"").is_err());
        let p = AgentProfile {
            name: "g".into(),
            command: vec!["/usr/bin/gemini".into(), "--acp".into()],
            env: Vec::new(),
            mode: None,
            ai: None,
            model: None,
            tracker_tools: None,
            doc: None,
            provider: None,
            job_safe: false,
            extension: None,
            acp_v2: None,
            login: None,
        };
        assert_eq!(p.provider(), None);
    }
}
