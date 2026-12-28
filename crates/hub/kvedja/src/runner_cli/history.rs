//! `runner telemetry`: the stored history of a runner, all its pages as one, and its text.
//!
//! test-pattern: [D] pure: the answers of the hub as JSON.

use serde_json::Value;

use super::WIDTH;

/// The whole history: FIRST is the first page, and NEXT answers the page of a cursor.
pub(super) fn pages(
    first: Value,
    _next: &mut dyn FnMut(&str) -> villa::Result<Value>,
) -> villa::Result<Value> {
    Ok(first)
}

/// A stored history as text: a line per series (its level, id and metric, the extremes over the whole span and the
/// number of points), then the markers.
pub(super) fn format(v: &Value) -> String {
    let series = v["series"].as_array().cloned().unwrap_or_default();
    let markers = v["markers"].as_array().cloned().unwrap_or_default();
    if series.is_empty() && markers.is_empty() {
        return "no samples in that span\n".into();
    }
    let mut out = String::new();
    for s in &series {
        let points = s["points"].as_array().cloned().unwrap_or_default();
        let fold = |k: &str, init: f64, f: fn(f64, f64) -> f64| {
            points.iter().filter_map(|p| p[k].as_f64()).fold(init, f)
        };
        out.push_str(
            &format!(
                "{} {} {}: min {:.2} max {:.2} last {:.2} ({} points)",
                s["level"].as_str().unwrap_or("?"),
                s["id"].as_str().unwrap_or("?"),
                s["metric"].as_str().unwrap_or("?"),
                fold("min", f64::INFINITY, f64::min),
                fold("max", f64::NEG_INFINITY, f64::max),
                points
                    .last()
                    .and_then(|p| p["last"].as_f64())
                    .unwrap_or(0.0),
                points.len(),
            )
            .chars()
            .take(WIDTH)
            .collect::<String>(),
        );
        out.push('\n');
    }
    for m in &markers {
        out.push_str(
            &format!(
                "@{} {} {} {}",
                m["at_ms"].as_u64().unwrap_or(0),
                m["id"].as_str().unwrap_or("?"),
                m["kind"].as_str().unwrap_or("?"),
                m["detail"].as_str().unwrap_or(""),
            )
            .chars()
            .take(WIDTH)
            .collect::<String>(),
        );
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn series(id: &str, at: &[u64]) -> Value {
        let points: Vec<Value> = at
            .iter()
            .map(|t| json!({"t": t, "min": t, "max": t, "mean": t, "last": t}))
            .collect();
        json!({"level": "job", "id": id, "metric": "cpu", "points": points})
    }

    // (review, 2026-12-28: `--since 1d` gave no history) Every page is asked for, and the history is one: a series goes on over
    // the pages, and a series that starts later is there too.
    #[test]
    fn the_pages_of_a_history_are_one_history() {
        let mark = |at: u64| json!({"at_ms": at, "id": "a", "kind": "paused", "detail": ""});
        let day = "2026-12-27.bin";
        let first = json!({"series": [series("a", &[1, 2])], "markers": [mark(1)], "next": "c3"});
        let mut asked = vec![];
        let whole = pages(first, &mut |cursor| {
            asked.push(cursor.to_string());
            Ok(match cursor {
                "c3" => json!({"series": [series("b", &[3]), series("a", &[3])], "markers": [],
                               "missing": [day], "next": "c4"}),
                _ => json!({"series": [series("b", &[4, 5])], "markers": [mark(4)], "missing": [day]}),
            })
        })
        .unwrap();
        assert_eq!(asked, ["c3", "c4"]);
        assert_eq!(
            whole,
            json!({"series": [series("a", &[1, 2, 3]), series("b", &[3, 4, 5])],
                   "markers": [mark(1), mark(4)], "missing": [day]})
        );
        let failed = pages(json!({"series": [], "next": "c"}), &mut |_| {
            Err(villa::Error::unavailable("r1 is not connected"))
        });
        assert!(failed.is_err(), "half a history is none");
    }

    // A day that could not be read is said, also when nothing else is there.
    #[test]
    fn a_day_that_is_not_there_is_said() {
        let text = format(&json!({"series": [], "markers": [], "missing": ["2026-12-27.bin"]}));
        assert!(text.contains("not read: 2026-12-27.bin"), "{text}");
        assert!(text.contains("no samples"), "{text}");
    }
}
