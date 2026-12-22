//! The log line of what one attempt cost the disk (docs/develop/sleipnir.md, "What a job writes"): the bytes it read and
//! wrote, and each layer it ran in with its size at the close and its end.

/// One layer an attempt ran in, as its release left it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LayerEnd {
    /// The folder's register id and the layer's name (`output:…/target/o2/l3`), as the pool's own lines name them.
    pub layer: String,
    /// The bytes its upper folder took at the close.
    pub bytes: u64,
    /// It waits for a merge; else it is dropped (nothing good in it, or a view that never merges).
    pub kept: bool,
}

impl LayerEnd {
    /// The layer of lease L as it is before its close, as one that is dropped; none: the job ran in no layer.
    pub fn of(b: &saman::Blocking, l: &crate::sync::outputs::Lease) -> Option<LayerEnd> {
        let layer = l.layer.as_ref()?;
        Some(LayerEnd {
            layer: format!("{}/{}", l.id, layer.name()),
            bytes: crate::sync::register::blocks_bytes(b, &layer.upper),
            kept: false,
        })
    }
}

/// The line for attempt WHO of stage STAGE, from its RESULT and the LAYERS it ran in.
pub(super) fn line(
    who: &str,
    stage: &str,
    result: &serde_json::Value,
    layers: &[LayerEnd],
) -> String {
    let mut out = format!("sleipnir serve: {who} ({stage}): disk: ");
    match (result["io_mib"].as_u64(), result["written_mib"].as_u64()) {
        (Some(all), Some(written)) => {
            let read = all.saturating_sub(written);
            out += &format!("read {read} MiB, wrote {written} MiB");
        }
        _ => out += "read 0 MiB, wrote 0 MiB",
    }
    for l in layers {
        let (mib, end) = (
            l.bytes.div_ceil(1024 * 1024),
            if !l.kept {
                "kept for a merge"
            } else {
                "dropped"
            },
        );
        out += &format!("; layer {}: {mib} MiB, {end}", l.layer);
    }
    out
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D): a result and layer ends in, a line out.
    use super::*;

    const MIB: u64 = 1024 * 1024;

    /// [D] Reads and writes apart, and each layer by its name, its size and its end.
    #[test]
    fn the_line_names_reads_writes_and_each_layers_end() {
        let result = serde_json::json!({ "io_mib": 3520, "written_mib": 3400 });
        let layers = [
            LayerEnd {
                layer: "output:p/target/o2/l3".into(),
                bytes: 2100 * MIB,
                kept: true,
            },
            LayerEnd {
                layer: "output:p/objects/o1/l1".into(),
                bytes: MIB / 2,
                kept: false,
            },
        ];
        assert_eq!(
            line("a3f.1", "suite", &result, &layers),
            "sleipnir serve: a3f.1 (suite): disk: read 120 MiB, wrote 3400 MiB; layer output:p/target/o2/l3: 2100 MiB, \
             kept for a merge; layer output:p/objects/o1/l1: 1 MiB, dropped"
        );
    }

    /// [D] An attempt with no figures (it never started) says so; it is no zero.
    #[test]
    fn an_attempt_with_no_figures_says_so() {
        assert_eq!(
            line("a3f.1", "suite", &serde_json::Value::Null, &[]),
            "sleipnir serve: a3f.1 (suite): disk: not measured"
        );
    }
}
