//! `ratatoskr embed serve`: the vector server lives in `muninn` (re-exported here); the command's one call to the
//! running hub stays, since it starts the hub through its client.

pub use muninn::embed_serve::*;

/// One call to the running hub; prints what it answered (the token only when it is new).
pub fn run(b: &saman::Blocking, env: &runstav::paths::Env, cmd: EmbedCommand) -> i32 {
    let hub = crate::supervise::ensure_quiet(b, env, crate::supervise::ENSURE_TIMEOUT);
    if hub != 0 {
        return hub;
    }
    let (method, params) = match &cmd {
        EmbedCommand::Start {
            listen,
            plain,
            no_embed,
        } => (
            "embed/serve-start",
            serde_json::json!({"listen": listen, "plain": plain, "no_embed": no_embed}),
        ),
        EmbedCommand::Stop => ("embed/serve-stop", serde_json::json!({})),
        EmbedCommand::NewToken => ("embed/serve-token", serde_json::json!({})),
    };
    let answer = crate::client::Client::user(b, env, std::time::Duration::from_secs(5))
        .and_then(|mut c| c.call_of_command(method, params, std::time::Duration::from_secs(30)));
    let a = match answer {
        Ok(a) => a,
        Err(e) => {
            annall::err_line(&format!("ratatoskr embed serve: {e}"));
            return 1;
        }
    };
    let text = |k: &str| a.get(k).and_then(serde_json::Value::as_str);
    match cmd {
        EmbedCommand::Start { .. } => {
            annall::out_line(&format!("serving on {}", text("url").unwrap_or_default()));
            if let Some(c) = text("cert_sha256") {
                annall::out_line(&format!(
                    "certificate sha256 {c} (the client pins it on first use)"
                ));
            }
            match text("token") {
                Some(t) => annall::out_line(&format!(
                    "token {t}\n(shown once: put it in the client's key_env)"
                )),
                None => annall::out_line(
                    "the token is the one shown before (embed serve --new-token makes another)",
                ),
            }
        }
        EmbedCommand::Stop => annall::out_line(if a.as_bool() == Some(true) {
            "stopped"
        } else {
            "no vector server was running"
        }),
        EmbedCommand::NewToken => {
            annall::out_line(&format!(
                "token {}\n(shown once; the old one is refused from now)",
                text("token").unwrap_or_default()
            ));
        }
    }
    0
}
