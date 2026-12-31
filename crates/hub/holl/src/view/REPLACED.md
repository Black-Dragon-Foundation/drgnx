# Replaced — not compiled
Replaced by: docs/specs/drgnx/2026-11-23-living-document-ui-design.md §"What replaces views as rows"; viewer plan Wave 7 (Explorer, Search view)
Deleted when: viewer plan Wave 7 close-out and Living Document UI plan, last task (close-out): delete the files listed here, then this file. The debug, extensions and minimap parts: lane V close-out (`docs/plans/drgnx/2026-12-22-classic-views.md` Batch 15), after the user says yes.

Reference code from the ratatoskr split (Wave 0b): not compiled, not formatted, not linted, not run. Hrafn indexes it; a search hit here is reference.

`scm.rs`: its second copy of the git commands is deleted; `laekr::git_actions` serves them.

`hrafn::grep` is gone (Hrafn h6): the uses of it in `search/` and `files.rs` (`Query`, `Match`, `line_regex`, `line_matches`, `searched`, `Ignore`, `CONTEXT_CHARS`) map to `hrafn::exact` (`ExactQuery`, `ExactHit`, `scan`, `visible_name` with `Caller`) when the viewer plan rebuilds the view.

`git.rs`: its watch of a repository (`watch_repo`, `git_dirs`, `Heard`, the settle limits) is replaced by `../repo_watch.rs`.

icons data: etc/icons/files.toml (was files.eld); view/icons.rs reads the old path
