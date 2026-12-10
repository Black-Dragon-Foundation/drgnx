//! `report.md` of a stopped run: what the streams hold, the caps, the spend, the worst stall of a worktree look, the
//! `agents run` lines and the lint.  The counts are read from the files, never kept apart.

use std::path::Path;

use serde_json::Value;

/// What a run came to.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Facts {
    pub name: String,
    pub status: String,
    pub exchanges: u64,
    pub connections: u64,
    pub lines: u64,
    pub caps: Option<Value>,
    pub spend: Option<f64>,
    pub worst_stall_ms: Option<u64>,
    pub runs: Vec<Value>,
    pub lint: Vec<String>,
}

/// The counts of the streams in RUN: `llm.jsonl` lines, `acp/*.jsonl` files and their lines; the caps and the stall from
/// the manifest.  The rest of the facts are the caller's.
pub(super) fn gather(b: &saman::Blocking, run: &Path) -> Facts {
    let lines = |p: &Path| {
        eitri::fs::read_to_string(b, p)
            .map_or(0, |t| t.lines().filter(|l| !l.is_empty()).count() as u64)
    };
    let exchanges = lines(&run.join("llm.jsonl"));
    let mut connections = 0;
    let mut acp_lines = 0;
    if let Ok(dir) = eitri::fs::read_dir(b, run.join("acp")) {
        for e in dir.filter_map(Result::ok) {
            if e.path().extension().is_some_and(|x| x == "jsonl") {
                connections += 1;
                acp_lines += lines(&e.path());
            }
        }
    }
    let manifest: Value = eitri::fs::read_to_string(b, run.join("manifest.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    Facts {
        exchanges,
        connections,
        lines: acp_lines,
        caps: manifest.get("caps").filter(|c| c.is_object()).cloned(),
        worst_stall_ms: manifest["stats"]["worst_effects_stall_ms"]
            .as_f64()
            .map(|ms| ms.round() as u64),
        ..Facts::default()
    }
}

/// The report as Markdown.
pub(super) fn render(f: &Facts) -> String {
    let mut out = format!("# Recording {}\n\nstatus: {}\n", f.name, f.status);
    out.push_str(&format!("exchanges: {}\n", f.exchanges));
    out.push_str(&format!("connections: {}\n", f.connections));
    out.push_str(&format!("lines: {}\n", f.lines));
    if let Some(Value::Object(caps)) = &f.caps
        && !caps.is_empty()
    {
        let parts: Vec<String> = ["usd", "minutes", "weekly_pct"]
            .iter()
            .filter_map(|k| caps.get(*k).map(|v| format!("{k} {v}")))
            .collect();
        out.push_str(&format!("caps: {}\n", parts.join(", ")));
    }
    match f.spend {
        Some(s) => out.push_str(&format!("spend: ${s:.4}\n")),
        None => out.push_str("spend: not read\n"),
    }
    if let Some(ms) = f.worst_stall_ms {
        out.push_str(&format!("worst stall: {ms} ms\n"));
    }
    for r in &f.runs {
        out.push_str(&format!(
            "agents run: {} exit {}\n",
            r["script"].as_str().unwrap_or("?"),
            r["exit"]
        ));
    }
    if f.lint.is_empty() {
        out.push_str("lint: clean\n");
    } else {
        out.push_str(&format!("lint: {} finding\n", f.lint.len()));
        for l in &f.lint {
            out.push_str(&format!("- {l}\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Pattern D (pure): the report names each count, the spend, the stall and the lint, one line each.
    #[test]
    fn a_report_names_the_counts() {
        let f = Facts {
            name: "2026-12-06-kimi".into(),
            status: "complete".into(),
            exchanges: 3,
            connections: 2,
            lines: 41,
            caps: Some(json!({"usd": 1.5, "minutes": 20})),
            spend: Some(0.0123),
            worst_stall_ms: Some(5),
            runs: vec![json!({"script": "standard.toml", "exit": 0, "session": "a1"})],
            lint: vec![],
        };
        let text = render(&f);
        for want in [
            "# Recording 2026-12-06-kimi",
            "status: complete",
            "exchanges: 3",
            "connections: 2",
            "lines: 41",
            "caps: usd 1.5, minutes 20",
            "spend: $0.0123",
            "worst stall: 5 ms",
            "agents run: standard.toml exit 0",
            "lint: clean",
        ] {
            assert!(text.contains(want), "{want:?} is not in\n{text}");
        }
        let none = Facts {
            lint: vec!["llm.jsonl:12: key-prefix (sk-o…)".into()],
            ..Facts::default()
        };
        let text = render(&none);
        assert!(text.contains("lint: 1 finding"), "{text}");
        assert!(text.contains("llm.jsonl:12: key-prefix (sk-o…)"), "{text}");
        assert!(text.contains("spend: not read"), "{text}");
    }

    // Pattern D (files in a temp dir): the counts come from the streams.
    #[test]
    fn the_counts_come_from_the_streams() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let p = dir.path();
            eitri::fs::create_dir_all(b, p.join("acp")).unwrap();
            eitri::fs::write(b, p.join("llm.jsonl"), "{\"seq\":1}\n{\"seq\":2}\n").unwrap();
            eitri::fs::write(
                b,
                p.join("acp/1.jsonl"),
                "{\"seq\":3}\n{\"seq\":4}\n{\"seq\":5}\n",
            )
            .unwrap();
            eitri::fs::write(b, p.join("acp/2.jsonl"), "{\"seq\":6}\n").unwrap();
            eitri::fs::write(
                b,
                p.join("manifest.json"),
                r#"{"caps":{"usd":2},"stats":{"worst_effects_stall_ms":7}}"#,
            )
            .unwrap();
            let f = gather(b, p);
            assert_eq!((f.exchanges, f.connections, f.lines), (2, 2, 4));
            assert_eq!(f.worst_stall_ms, Some(7));
            assert_eq!(f.caps, Some(json!({"usd": 2})));
        })
        .unwrap();
    }
}
