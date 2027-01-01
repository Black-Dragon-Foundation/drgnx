//! Claude Code: what it is, and how its files read.

use crate::{Now, Program, Provider, Reader, Running, owned, str_at, text_in};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(crate) struct Claude;

impl Program for Claude {
    fn provider(&self) -> Provider {
        Provider::Claude
    }

    fn word(&self) -> &'static str {
        "claude"
    }

    fn name(&self) -> &'static str {
        "Claude"
    }

    fn sign(&self) -> &'static str {
        "C"
    }

    fn command(&self, id: &str) -> Vec<String> {
        vec!["claude".into(), "--resume".into(), id.into()]
    }

    // `$CLAUDE_CONFIG_DIR`, else `~/.claude`
    fn root(&self, home: &Path, var: &dyn Fn(&str) -> Option<String>) -> PathBuf {
        match var("CLAUDE_CONFIG_DIR").filter(|s| !s.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => home.join(".claude"),
        }
    }

    // the types a real install's transcripts hold besides the conversation (counted over one machine's files, names
    // only), and `progress` and `meta` (a user line with `isMeta`) from the reader's own history
    fn known_skipped(&self) -> &'static [&'static str] {
        &[
            "meta",
            "system",
            "progress",
            "attachment",
            "queue-operation",
            "last-prompt",
            "permission-mode",
            "mode",
            "file-history-snapshot",
            "file-history-delta",
            "api-request",
            "api-request-blob",
            "api-request-shape",
            "atis-latch",
            "agent-color",
            "agent-name",
            "frame-link",
            "session-owner",
            "pr-link",
            "bridge-session",
            "worktree-state",
            "tools-used",
            "cost-state",
            "artifact-autoreact-ledger",
            "artifact-comment-monitor",
        ]
    }

    // the form is not documented (seen: pid, procStart, sessionId, cwd, kind, status)
    fn notes(&self) -> Option<&'static str> {
        Some("sessions")
    }

    fn running(&self, note: &[u8]) -> Option<Running> {
        let v: Value = serde_json::from_slice(note).ok()?;
        let start = match &v["procStart"] {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        };
        Some(Running {
            pid: u32::try_from(v["pid"].as_u64()?).ok()?,
            start,
            session: str_at(&v, "sessionId")
                .filter(|s| !s.is_empty())?
                .to_owned(),
            cwd: str_at(&v, "cwd").map(str::to_owned),
            background: matches!(str_at(&v, "kind"), Some("bg" | "background")),
            now: match str_at(&v, "status") {
                Some("busy" | "working") => Now::Works,
                Some("waiting") => Now::Waits,
                Some("idle") => Now::Ready,
                _ => Now::Unknown,
            },
        })
    }

    fn own_service(&self) -> &'static str {
        "Anthropic"
    }

    fn folder_variable(&self) -> &'static str {
        "CLAUDE_CONFIG_DIR"
    }

    fn line(&self, rd: &mut Reader, v: &Value) {
        rd.claude(v);
    }
}

impl Reader {
    // ---- Claude Code: one JSON object per line, `type` user / assistant / system / summary / …

    pub(crate) fn claude(&mut self, v: &Value) {
        let kind = str_at(v, "type").unwrap_or("unknown");
        let at = str_at(v, "timestamp");
        self.stamp(at);
        if self.id.is_none() {
            self.id = owned(v, "sessionId");
        }
        // `cli` is a person's; `sdk-cli` (`claude -p`), `sdk-ts` and `sdk-py` are programs'
        self.by_program |= str_at(v, "entrypoint").is_some_and(|e| e.starts_with("sdk"));
        if self.cwd.is_none() {
            self.cwd = owned(v, "cwd");
        }
        if self.branch.is_none() {
            self.branch = owned(v, "gitBranch").filter(|b| b != "HEAD");
        }
        match kind {
            "summary" => self.summary = owned(v, "summary").or(self.summary.take()),
            "custom-title" => self.named = owned(v, "customTitle").or(self.named.take()),
            "ai-title" => {
                if let Some(t) = owned(v, "aiTitle").or_else(|| owned(v, "title")) {
                    self.summary = Some(t);
                }
            }
            "user" if v["isMeta"] == true => self.skip("meta"),
            "user" => self.claude_user(&v["message"]["content"], at),
            "assistant" => {
                // its file names no service, only the model that answered
                match str_at(&v["message"], "model") {
                    None | Some("<synthetic>") => {}
                    Some(m) if m.starts_with("claude") => self.served("Anthropic"),
                    Some(m) if m.contains('/') => self.served("OpenRouter"),
                    Some(m) => self.served(m),
                }
                self.claude_assistant(&v["message"]["content"], at);
            }
            "system" if str_at(v, "subtype") == Some("compact_boundary") => {
                self.push("compaction", at, json!({}));
            }
            other => self.skip(other),
        }
    }

    fn claude_user(&mut self, content: &Value, at: Option<&str>) {
        let mut said = Vec::new();
        match content {
            Value::String(s) => said.push(s.clone()),
            Value::Array(blocks) => {
                for b in blocks {
                    match str_at(b, "type") {
                        Some("text") => said.extend(owned(b, "text")),
                        Some("tool_result") => {
                            if let Some(id) = str_at(b, "tool_use_id") {
                                let failed = b["is_error"] == true;
                                self.tool_done(id, failed, text_in(&b["content"]));
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        let text = said.join("\n");
        if !text.trim().is_empty() {
            self.prompt(&text, at);
        }
    }

    fn claude_assistant(&mut self, content: &Value, at: Option<&str>) {
        let Value::Array(blocks) = content else {
            let text = text_in(content);
            if !text.is_empty() {
                self.push("agent", at, json!({"text": text}));
            }
            return;
        };
        for b in blocks {
            match str_at(b, "type") {
                Some("thinking") => {
                    if let Some(t) = str_at(b, "thinking") {
                        self.push("thought", at, json!({"text": t}));
                    }
                }
                Some("text") => {
                    if let Some(t) = str_at(b, "text") {
                        self.push("agent", at, json!({"text": t}));
                    }
                }
                Some("tool_use") => {
                    let name = str_at(b, "name").unwrap_or("tool");
                    let fields =
                        json!({"title": name, "status": "pending", "rawInput": b["input"]});
                    self.tool(str_at(b, "id"), at, fields);
                }
                _ => {}
            }
        }
    }
}
