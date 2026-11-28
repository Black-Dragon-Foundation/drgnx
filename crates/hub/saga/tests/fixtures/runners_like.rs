// A plan shaped like the runners cut-over of 2026-11-27 (`include!`d by saga's and stjorn's tests): a lane table with
// an `Owns` column, six waves of seven tasks with their estimates in the headings, tasks 1–30 `**Status:** review`,
// 31–35 `done`, 36–42 with no status line.
fn runners_like() -> String {
    let mut t = String::from(
        "# Runners cut-over — implementation plan\n\n\
         **Goal:** the runners replace the shell checks.\n\n\
         ## Lanes\n\n\
         | Lane | Owns (only this lane edits) | Waits for |\n\
         |---|---|---|\n\
         | A | `crates/hub/leidangr/`, `crates/hub/sleipnir/` | — |\n\
         | B | `crates/hub/ratatoskr/src/runner_cli.rs` | A3 |\n\n",
    );
    for w in 0..6 {
        t.push_str(&format!("## Wave {w} — part {w} (Sonnet; {} days)\n\n", w + 2));
        for i in 0..7 {
            let n = w * 7 + i + 1;
            t.push_str(&format!("### Task {n}: thing {n}\n\n"));
            match n {
                1..=30 => t.push_str(&format!(
                    "**Status:** review — built on task/runners-w{w}, in review\n\n"
                )),
                31..=35 => t.push_str("**Status:** done — merged\n\n"),
                _ => {}
            }
            t.push_str(&format!(
                "**Files:**\n- Create `crates/hub/leidangr/src/t{n}.rs`\n- Modify `crates/hub/leidangr/src/lib.rs`\n\n"
            ));
            if n > 1 {
                t.push_str(&format!("**Depends:** Task {}\n\n", n - 1));
            }
            if n % 5 == 0 {
                t.push_str("**Estimate:** 0.5 days\n\n");
            }
            t.push_str("Prose of the task.\n\n- [ ] write it\n- [ ] test it\n\n");
        }
    }
    t.push_str("## Mutations\n\n| m | Task |\n|---|---|\n| 1 | 1 |\n");
    t
}
