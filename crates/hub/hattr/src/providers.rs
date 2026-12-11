//! The AI runtime settings (ai.eld folded into settings.el): provider entries, role chains, and the provider table
//! the gateway takes (design §11.1's table), as core/drgnx-ai.el and
//! `drgnx-hub--provider-json` (core/drgnx-hub-client.el) have them.

use runstav::methods::gateway::{ProviderConfig, ProviderKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A provider: an id → `(:name :kind :url :key-env :caps :price :messages :auth)`, as `ai.presets` and
/// `ai.providers` hold it.  Never a key (`:key-env` names the variable that holds it).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ProviderEntry {
    /// The alist key.
    #[serde(skip_deserializing)]
    pub id: String,
    pub name: Option<String>,
    pub kind: Option<ProviderKind>,
    pub url: Option<String>,
    pub key_env: Option<String>,
    #[serde(default)]
    pub caps: Vec<String>,
    /// `(IN . OUT)`, US dollars per million tokens.
    pub price: Option<(f64, f64)>,
    #[serde(default)]
    pub messages: bool,
    /// It speaks OpenAI's Responses API (`:responses`), for a Codex agent's chain.
    #[serde(default)]
    pub responses: bool,
    /// `x-api-key`: the key goes in that header (else `Authorization: Bearer`).
    pub auth: Option<String>,
    /// Document text may be sent to it (a `vectors`, `tei` or `ollama` server on another machine).
    #[serde(default)]
    pub trusted: bool,
}

/// A role's chain: `(ROLE (PROVIDER . MODEL)…)`, tried in order.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct RoleChain {
    pub role: String,
    pub chain: Vec<ChainStep>,
}

/// `(PROVIDER . MODEL)`; `(PROVIDER)` is the provider's own model.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ChainStep {
    pub provider: String,
    pub model: Option<String>,
}

/// The providers in effect: the PRESETS, with each of the USER's entries replacing the preset of its id and going
/// first, as `ai.providers' (core/drgnx-ai.el) orders them.
pub fn effective<'a>(
    presets: &'a [ProviderEntry],
    user: &'a [ProviderEntry],
) -> Vec<&'a ProviderEntry> {
    let mut all: Vec<&ProviderEntry> = presets.iter().collect();
    for (at, p) in user.iter().enumerate() {
        all.retain(|q| q.id != p.id);
        all.insert(at.min(all.len()), p);
    }
    all
}

/// ROLE's chain in effect: the user's, else the shipped one (empty when neither names the role).
pub fn role_chain(user: &[RoleChain], shipped: &[RoleChain], role: &str) -> Vec<ChainStep> {
    user.iter()
        .chain(shipped)
        .find(|r| r.role == role)
        .map(|r| r.chain.clone())
        .unwrap_or_default()
}

/// The provider table: each provider in effect as `config/providers` takes it, and the ones left out because the
/// hub would refuse them (a URL that is not a provider's), each with why.  A provider with no URL or kind is left
/// out silently, as the editor's encoder leaves it out.
pub fn table(
    presets: &[ProviderEntry],
    user: &[ProviderEntry],
) -> (Vec<ProviderConfig>, Vec<String>) {
    let (mut table, mut skipped) = (Vec::new(), Vec::new());
    for p in effective(presets, user) {
        let Some(json) = wire(p) else { continue };
        match serde_json::from_value::<ProviderConfig>(json) {
            Ok(c) => table.push(c),
            Err(e) => skipped.push(format!("{}: {e}", p.id)),
        }
    }
    (table, skipped)
}

/// P as `config/providers`' JSON (design §11.1's table), or none when it cannot be a provider.
fn wire(p: &ProviderEntry) -> Option<Value> {
    let (kind, url) = (p.kind?, p.url.as_ref()?);
    let auth = match (&p.key_env, p.auth.as_deref()) {
        (None, _) => "none",
        (Some(_), Some("x-api-key")) => "x-api-key",
        (Some(_), _) => "bearer",
    };
    let mut caps: Vec<&str> = Vec::new();
    for c in &p.caps {
        if matches!(c.as_str(), "chat" | "fim" | "embed") && !caps.contains(&c.as_str()) {
            caps.push(c);
        }
    }
    let mut v = json!({"id": p.id, "kind": kind, "base": url, "auth": auth, "messages": p.messages, "responses": p.responses, "caps": caps});
    if let Some((input, output)) = p.price {
        v["price"] = json!({"input": input, "output": output});
    }
    if p.trusted {
        v["trusted"] = json!(true);
    }
    Some(v)
}
