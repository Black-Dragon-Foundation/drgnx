//! Claude Code writes its own memory of a project with no question. The managed ask rules of a session bring one for
//! it, so the hub answers yes itself: to a write in the memory folder of this session's project, and nowhere else.

use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use super::plock;

/// The memory folder of the project at CWD under the login dir LOGIN (`~/.claude`).
fn folder(login: &Path, cwd: &Path) -> Option<PathBuf> {
    Some(plock::claude_project(login, cwd)?.join("memory"))
}

/// The file that the request TOOL writes, when it is a write of one file and names no other.
fn written(tool: &Value) -> Option<PathBuf> {
    if tool.get("kind")?.as_str()? != "edit" {
        return None;
    }
    let file = tool.pointer("/rawInput/file_path")?.as_str()?;
    let same = |list: &str| {
        tool.get(list).and_then(Value::as_array).is_none_or(|all| {
            all.iter()
                .all(|one| one.get("path").is_none_or(|p| p.as_str() == Some(file)))
        })
    };
    (same("locations") && same("content")).then(|| PathBuf::from(file))
}

/// Whether TOOL writes a file of Claude Code's own memory of the project at CWD. A link that leads out of that folder
/// is not one.
pub(super) fn is_own_memory(
    b: &saman::Blocking,
    login: &Path,
    cwd: &Path,
    tool: Option<&Value>,
) -> bool {
    let (Some(file), Some(memory)) = (tool.and_then(written), folder(login, cwd)) else {
        return false;
    };
    let Ok(below) = file.strip_prefix(&memory) else {
        return false;
    };
    if below.components().next().is_none()
        || !below
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return false;
    }
    // the deepest part that exists, links resolved, is still in the folder
    let Ok(real) = eitri::fs::canonicalize(b, &memory) else {
        // no folder yet: the write makes it, so it holds no link; its parents are the login dir's own
        return !eitri::fs::present(b, &memory);
    };
    file.ancestors()
        .find(|a| eitri::fs::symlink_metadata(b, a).is_ok())
        .and_then(|a| eitri::fs::canonicalize(b, a).ok())
        .is_some_and(|a| a.starts_with(&real))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write_of(path: &Path) -> Value {
        json!({"kind": "edit", "locations": [{"path": path}], "rawInput": {"file_path": path, "content": "x"}})
    }

    #[test]
    fn only_a_write_in_this_projects_memory_is_its_own() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let (login, cwd) = (dir.path().join(".claude"), dir.path().join("work"));
            let memory = folder(&login, &cwd).unwrap();
            let other = folder(&login, &dir.path().join("other")).unwrap();
            let own = |path: &Path| is_own_memory(b, &login, &cwd, Some(&write_of(path)));
            assert!(own(&memory.join("note.md")), "no folder yet");
            eitri::fs::create_dir_all(b, &memory).unwrap();
            assert!(own(&memory.join("note.md")));
            assert!(own(&memory.join("topic/note.md")));
            assert!(!own(&memory), "the folder itself");
            assert!(!own(&memory.join("../settings.json")));
            assert!(!own(&other.join("note.md")), "another project's memory");
            assert!(!own(&login.join("settings.json")));
            eitri::fs::symlink(b, dir.path(), memory.join("out")).unwrap();
            assert!(!own(&memory.join("out/note.md")), "a link out");
            // not a write, a write that names a second file, and a command
            let note = memory.join("note.md");
            let mut two = write_of(&note);
            two["locations"] = json!([{"path": note}, {"path": login.join("settings.json")}]);
            let read = json!({"kind": "read", "rawInput": {"file_path": note}});
            let run = json!({"kind": "execute", "rawInput": {"command": "x", "file_path": note}});
            for call in [two, read, run] {
                assert!(!is_own_memory(b, &login, &cwd, Some(&call)), "{call}");
            }
        })
        .unwrap();
    }
}
