//! `agents/config {id, option, value}` (Task 40): the user's mode and model switches, only inside the provider's lock.
//!
//! A mode is switched only to one on [`allowed_modes`] (the lock's own allow-list); any other is refused with the
//! reason ([`why_outside`]). A model is free within the profile (the agent refuses a model it does not have). The agent
//! is asked by `session/set_config_option`; one that lacks the method (`-32601`) gets `session/set_mode` or
//! `session/set_model` instead.

use super::lock::allowed_modes;
use crate::settings::profiles::Provider;

/// The provider's name as its profile writes it.
pub fn provider_name(p: Provider) -> &'static str {
    match p {
        Provider::Claude => "claude",
        Provider::Codex => "codex",
        Provider::Gemini => "gemini",
        Provider::Kimi => "kimi",
        Provider::DeepSeek => "deepseek",
        Provider::Agy => "agy",
    }
}

/// Why a mode off [`allowed_modes`] is not offered.
pub fn why_outside(p: Provider) -> &'static str {
    match p {
        Provider::Claude => {
            "its other modes (`acceptEdits`, `bypassPermissions`, `dontAsk`) run tools without asking, which skips the hub's matrix"
        }
        Provider::Codex => {
            "its lock pins the `read-only` preset, and every other preset runs tools without the hub's answer"
        }
        Provider::Gemini => {
            "its lock holds only in `default`; its other approval modes skip the admin policy's asks"
        }
        Provider::Kimi => {
            "its lock holds only in `default`; plan mode writes its plan file without asking the hooks"
        }
        Provider::DeepSeek => "it has no modes, and its lock is not proven yet",
        Provider::Agy => {
            "its lock is not proven, and its other modes (`accept-edits`, `plan`, `auto`) may run tools without the hub's answer"
        }
    }
}

/// Whether the user may set OPTION to VALUE on a session locked as PROVIDER; the refusal says why.
pub fn check(provider: Option<Provider>, option: &str, value: &str) -> villa::Result<()> {
    match option {
        // free within the profile, as a model is: the agent refuses a value it does not have
        "model" | "thought_level" => Ok(()),
        "mode" => {
            let Some(p) = provider else {
                return Err(villa::Error::invalid(
                    "this agent has no lock, so its mode cannot be switched",
                ));
            };
            if allowed_modes(p).contains(&value) {
                return Ok(());
            }
            let allowed = allowed_modes(p);
            let offered = if allowed.is_empty() {
                "none".to_owned()
            } else {
                allowed.join(", ")
            };
            Err(villa::Error::invalid(format!(
                "mode `{value}` is outside {}'s lock (allowed: {offered}): {}",
                provider_name(p),
                why_outside(p)
            )))
        }
        other => Err(villa::Error::invalid(format!(
            "`{other}` is not a switchable option (mode, model, thought_level)"
        ))),
    }
}

/// Asks the agent to set OPTION to VALUE: `session/set_config_option`, else (an agent without the method) the older
/// `session/set_mode` or `session/set_model`.
pub async fn apply(
    conn: &hermod::Conn,
    sid: &hermod::SessionId,
    option: &str,
    value: &str,
) -> Result<(), hermod::Error> {
    match conn.set_config_option(sid, option, value).await {
        Err(hermod::Error::Rpc { code: -32601, .. }) => match option {
            "mode" => conn.set_mode(sid, value).await,
            "model" => conn.set_model(sid, value).await,
            // no older method sets it: the agent's refusal stands
            _ => Err(hermod::Error::Rpc {
                code: -32601,
                message: format!("the agent has no method to set `{option}`"),
                data: None,
            }),
        },
        r => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_list_per_provider() {
        assert_eq!(allowed_modes(Provider::Claude), ["default", "plan"]);
        assert_eq!(allowed_modes(Provider::Gemini), ["default"]);
        assert_eq!(allowed_modes(Provider::Kimi), ["default"]);
        assert!(allowed_modes(Provider::Codex).is_empty());
        assert!(allowed_modes(Provider::DeepSeek).is_empty());
        assert_eq!(allowed_modes(Provider::Agy), ["default"]);
        assert_eq!(provider_name(Provider::Agy), "agy");
        let e = check(Some(Provider::Agy), "mode", "auto").unwrap_err();
        assert!(
            e.message().contains("agy")
                && e.message().contains("allowed: default")
                && e.message().contains("not proven"),
            "{e}"
        );
        assert!(check(Some(Provider::Agy), "mode", "default").is_ok());
        // the switch obeys the list
        assert!(check(Some(Provider::Claude), "mode", "plan").is_ok());
        let e = check(Some(Provider::Claude), "mode", "bypassPermissions").unwrap_err();
        assert!(
            e.message().contains("bypassPermissions")
                && e.message().contains("default, plan")
                && e.message().contains("matrix"),
            "{e}"
        );
        let e = check(Some(Provider::Codex), "mode", "auto").unwrap_err();
        assert!(
            e.message().contains("allowed: none") && e.message().contains("read-only"),
            "{e}"
        );
        assert!(
            check(Some(Provider::Kimi), "mode", "plan")
                .unwrap_err()
                .message()
                .contains("plan")
        );
        assert!(
            check(None, "mode", "default")
                .unwrap_err()
                .message()
                .contains("no lock")
        );
        // models are free within the profile, other options are not switchable
        assert!(check(Some(Provider::Codex), "model", "gpt-x").is_ok());
        assert!(check(Some(Provider::Claude), "thought_level", "high").is_ok());
        assert!(check(Some(Provider::Claude), "temperature", "1").is_err());
    }
}
