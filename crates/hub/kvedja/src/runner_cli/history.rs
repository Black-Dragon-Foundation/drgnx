//! `runner telemetry`: the stored history of a runner, all its pages as one, and its text.
//!
//! test-pattern: [D] pure: the answers of the hub as JSON.

use serde_json::Value;

use super::WIDTH;

/// The whole history: FIRST is the first page, and NEXT answers the page of a cursor. An error of one page is the error of the
/// whole: a part of a history that does not say so would be read as all of it.
pub(super) fn pages(
    first: Value,
    next: &mut dyn FnMut(&str) -> villa::Result<Value>,
) -> villa::Result<Value> {
    let mut whole = first;
    let mut series = taken(&mut whole, "series");
    let mut markers = taken(&mut whole, "markers");
    let mut missing = taken(&mut whole, "missing");
    while let Some(cursor) = whole["next"].as_str().map(str::to_string) {
        let mut page = next(&cursor)?;
        for mut s in taken(&mut page, "series") {
            let same = |of: &&mut Value| ["level", "id", "metric"].iter().all(|k| of[*k] == s[*k]);
            match series.iter_mut().find(same) {
                Some(of) => {
                    let mut points = taken(of, "points");
                    points.extend(taken(&mut s, "points"));
                    of["points"] = points.into();
                }
                None => series.push(s),
            }
        }
        markers.extend(taken(&mut page, "markers"));
        for day in taken(&mut page, "missing") {
            if !missing.contains(&day) {
                missing.push(day);
            }
        }
        whole["next"] = page["next"].take();
    }
    whole["series"] = series.into();
    whole["markers"] = markers.into();
    whole["missing"] = missing.into();
    if let Some(fields) = whole.as_object_mut() {
        fields.remove("next");
        // the wire leaves an empty one out too
        fields
            .retain(|key, v| key != "missing" || v.as_array().is_some_and(|days| !days.is_empty()));
    }
    Ok(whole)
}

/// The list KEY out of V; an empty one where V has none.
fn taken(v: &mut Value, key: &str) -> Vec<Value> {
    match v[key].take() {
        Value::Array(list) => list,
        _ => vec![],
    }
}

/// A stored history as text: a line per series (its level, id and metric, the extremes over the whole span and the
/// number of points), then the markers, then the days that the runner could not read.
pub(super) fn format(v: &Value) -> String {
    let list = |key: &str| v[key].as_array().cloned().unwrap_or_default();
    let (series, markers) = (list("series"), list("markers"));
    let mut out = String::new();
    if series.is_empty() && markers.is_empty() {
        out.push_str("no samples in that span\n");
    }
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
    for day in v["missing"].as_array().into_iter().flatten() {
        out.push_str(&format!("not read: {}\n", day.as_str().unwrap_or("?")));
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
