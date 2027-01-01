//! Codex: what it is, and how its files read.

use crate::{Program, Provider, Reader, owned, service_name, str_at, text_in};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(crate) struct Codex;

impl Program for Codex {
    fn provider(&self) -> Provider {
        Provider::Codex
    }

    fn word(&self) -> &'static str {
        "codex"
    }

    fn name(&self) -> &'static str {
        "Codex"
    }

    fn sign(&self) -> &'static str {
        "X"
    }

    fn command(&self, id: &str) -> Vec<String> {
        vec!["codex".into(), "resume".into(), id.into()]
    }

    // `$CODEX_HOME`, else `~/.codex`
    fn root(&self, home: &Path, var: &dyn Fn(&str) -> Option<String>) -> PathBuf {
        match var("CODEX_HOME").filter(|s| !s.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => home.join(".codex"),
        }
    }

    fn known_skipped(&self) -> &'static [&'static str] {
        &["event_msg", "turn_context", "state"]
    }

    fn own_service(&self) -> &'static str {
        "OpenAI"
    }

    fn folder_variable(&self) -> &'static str {
        "CODEX_HOME"
    }

    fn line(&self, rd: &mut Reader, v: &Value) {
        rd.codex(v);
    }
}

impl Reader {
    // ---- Codex: `{timestamp, type, payload}` lines (session_meta, response_item, event_msg, compacted, …); an old
    // file has bare items after a head line

    pub(crate) fn codex(&mut self, v: &Value) {
        let at = str_at(v, "timestamp");
        let Some(kind) = str_at(v, "type") else {
            if str_at(v, "record_type").is_some() {
                return self.skip(str_at(v, "record_type").unwrap_or("state"));
            }
            if str_at(v, "id").is_some() {
                return self.codex_meta(v);
            }
            return self.skip("unknown");
        };
        self.stamp(at);
        let p = &v["payload"];
        match kind {
            "session_meta" => self.codex_meta(p),
            "response_item" => self.codex_item(p, at),
            "compacted" => {
                let fields = match str_at(p, "message") {
                    Some(m) => json!({"text": m}),
                    None => json!({}),
                };
                self.push("compaction", at, fields);
            }
            // an old file's bare item
            "message"
            | "reasoning"
            | "function_call"
            | "function_call_output"
            | "custom_tool_call"
            | "custom_tool_call_output"
            | "local_shell_call" => self.codex_item(v, at),
            other => self.skip(other),
        }
    }

    fn codex_meta(&mut self, p: &Value) {
        if let Some(s) = str_at(p, "model_provider") {
            self.served(service_name(s));
        }
        if let Some(id) = owned(p, "id") {
            self.id = Some(id);
        }
        if let Some(c) = owned(p, "cwd") {
            self.cwd = Some(c);
        }
        if let Some(b) = owned(&p["git"], "branch") {
            self.branch = Some(b);
        }
        if let Some(t) = str_at(p, "timestamp") {
            self.started = Some(t.to_owned());
            if self.updated.is_none() {
                self.updated = Some(t.to_owned());
            }
        }
    }

    fn codex_item(&mut self, p: &Value, at: Option<&str>) {
        match str_at(p, "type").unwrap_or("unknown") {
            "message" => {
                let text = text_in(&p["content"]);
                match str_at(p, "role") {
                    // what the CLI tells the model about the machine, not the user's words
                    Some("user")
                        if text.trim_start().starts_with("<environment_context>")
                            || text.trim_start().starts_with("<user_instructions>") => {}
                    Some("user") if !text.trim().is_empty() => self.prompt(&text, at),
                    Some("assistant") if !text.is_empty() => {
                        self.push("agent", at, json!({"text": text}));
                    }
                    _ => {}
                }
            }
            "reasoning" => {
                let text = text_in(&p["summary"]);
                if !text.is_empty() {
                    self.push("thought", at, json!({"text": text}));
                }
            }
            "function_call" | "custom_tool_call" | "local_shell_call" => {
                let name = str_at(p, "name").unwrap_or("shell");
                let input = p
                    .get("arguments")
                    .or_else(|| p.get("input"))
                    .or_else(|| p.get("action"));
                let fields = json!({"title": name, "status": "pending", "rawInput": input.cloned().unwrap_or(Value::Null)});
                self.tool(str_at(p, "call_id"), at, fields);
            }
            "function_call_output" | "custom_tool_call_output" => {
                if let Some(id) = str_at(p, "call_id") {
                    let output = match &p["output"] {
                        Value::String(s) => s.clone(),
                        o => str_at(o, "content")
                            .map(str::to_owned)
                            .unwrap_or_else(|| text_in(o)),
                    };
                    self.tool_done(id, false, output);
                }
            }
            other => self.skip(&format!("response_item/{other}")),
        }
    }
}
