//! The standing instruction (the writing style) as each CLI reads it from a file: Kimi Code's `$KIMI_CODE_HOME/AGENTS.md`,
//! DeepSeek Harness's `personaSuffix` in its overlay's `system-prompt` entry, Antigravity's always-on global rule
//! `~/.gemini/config/rules/drgnx-writing-style.md`.  The mock logs what it finds as the `style` line's `file`; the
//! connection's own fields (`systemPrompt`, `_meta`) are read in `mod.rs`.

use super::Kind;
use serde_json::Value;
use std::path::Path;

/// The rule file Antigravity reads, below its home.
const AGY_RULE: &str = ".gemini/config/rules/drgnx-writing-style.md";

/// The text KIND's CLI finds in its file with ARGV (null: it has none, or it is a CLI that takes none from a file).
pub fn file_text(b: &saman::Blocking, kind: &Kind, argv: &[String]) -> Value {
    let text = match kind {
        Kind::Kimi => std::env::var_os("KIMI_CODE_HOME")
            .and_then(|h| eitri::fs::read_to_string(b, Path::new(&h).join("AGENTS.md")).ok()),
        Kind::Dsh => persona_suffix(b, argv),
        Kind::Agy => std::env::var_os(stig::HOME_VAR)
            .and_then(|h| eitri::fs::read_to_string(b, Path::new(&h).join(AGY_RULE)).ok()),
        _ => None,
    };
    text.map_or(Value::Null, Value::String)
}

/// The `personaSuffix` of the overlay ARGV's `--patch FILE` names: the line's value is a JSON string.
fn persona_suffix(b: &saman::Blocking, argv: &[String]) -> Option<String> {
    let file = argv
        .iter()
        .position(|a| a == "--patch")
        .and_then(|i| argv.get(i + 1))?;
    let text = eitri::fs::read_to_string(b, file).ok()?;
    text.lines()
        .find_map(|l| l.trim().strip_prefix("personaSuffix:"))
        .and_then(|v| serde_json::from_str::<String>(v.trim()).ok())
}
