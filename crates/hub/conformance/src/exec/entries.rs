//! The `expect_entries` step.

use super::*;

impl Runner<'_> {
    /// `expect_entries`: the `agent-entries` events of session `id` on `conn`, gathered, hold an entry for each pattern of
    /// `contains` (an entry is `[index, {…}]`; a pattern names the pair or the object). One event or many: the hub's timing.
    pub(super) fn expect_entries(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(None).ok();
        let id = self.text(b, idx, step, "id")?;
        let wants = self.subst(
            b,
            idx,
            step.obj
                .get("contains")
                .ok_or("expect_entries needs \"contains\"")?,
            false,
        );
        let wants = wants
            .as_array()
            .ok_or("\"contains\" is a list of patterns")?
            .clone();
        let within = ms(&step.obj, "within_ms", 5000);
        let name = str_of(&step.obj, "conn").unwrap_or("c").to_string();
        let conn = self
            .conns
            .get_mut(&name)
            .ok_or_else(|| format!("no connection named {name:?}"))?;
        conn.expect_entries(b, &id, &wants, within, &mut self.caps)
    }
}
