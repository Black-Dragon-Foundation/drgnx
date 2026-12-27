//! The scene file of the window bench driver (`ui_scene`): one step a line, as JSON. A step is a command of `ritari`'s
//! control channel (an object with a `cmd`, sent as it is), or one of four of the driver's own: `wait_frames`, `repeat`,
//! `measure` and `expect`. No other script language (docs/develop/ui.md, "The window bench").

use serde_json::Value;

/// What a `measure` step reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measure {
    /// The editor's wakeups (`vag::wakeups`) in the next SECS seconds.
    Wakeups,
}

/// What an `expect` step holds the answers to.
#[derive(Clone, Debug, PartialEq)]
pub enum Expect {
    /// The measure NAME read at most MAX.
    AtMost { what: String, max: f64 },
}

/// One step of a scene.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// A command of ritari's control channel, as the file has it.
    Command(Value),
    /// Wait for N vblanks of the output (counted from ritari's `log`, never a sleep).
    WaitFrames(u64),
    /// Run STEPS COUNT times, one run each EVERY frames.
    Repeat {
        count: u64,
        every: u64,
        steps: Vec<Step>,
    },
    /// Measure WHAT for SECS seconds.
    Measure {
        what: Measure,
        secs: u64,
    },
    Expect(Expect),
}

fn bad(line: usize, why: &str) -> villa::Error {
    villa::Error::invalid(format!("Scene line {line}: {why}"))
}

fn count(v: &Value, key: &str, line: usize) -> villa::Result<u64> {
    match v.get(key).and_then(Value::as_u64) {
        Some(n) if n > 0 => Ok(n),
        _ => Err(bad(line, &format!("`{key}` is a whole number above 0."))),
    }
}

fn step(v: &Value, line: usize) -> villa::Result<Step> {
    let Some(o) = v.as_object() else {
        return Err(bad(line, "a step is an object."));
    };
    if let Some(c) = o.get("cmd") {
        return match c.as_str() {
            Some(_) => Ok(Step::Command(v.clone())),
            None => Err(bad(line, "`cmd` is a name.")),
        };
    }
    if o.contains_key("wait_frames") {
        return Ok(Step::WaitFrames(count(v, "wait_frames", line)?));
    }
    if o.contains_key("repeat") {
        let every = match o.get("every_frames") {
            None => 1,
            Some(_) => count(v, "every_frames", line)?,
        };
        let Some(list) = o.get("do").and_then(Value::as_array) else {
            return Err(bad(line, "`repeat` needs a `do` list."));
        };
        let steps = list
            .iter()
            .map(|s| step(s, line))
            .collect::<villa::Result<Vec<_>>>()?;
        return Ok(Step::Repeat {
            count: count(v, "repeat", line)?,
            every,
            steps,
        });
    }
    if let Some(m) = o.get("measure") {
        return match m.as_str() {
            Some("wakeups") => Ok(Step::Measure {
                what: Measure::Wakeups,
                secs: count(v, "secs", line)?,
            }),
            _ => Err(bad(line, "`measure` is `wakeups`.")),
        };
    }
    if let Some(e) = o.get("expect") {
        let (Some(what), Some(max)) = (
            e.get("measure").and_then(Value::as_str),
            e.get("at_most").and_then(Value::as_f64),
        ) else {
            return Err(bad(
                line,
                "`expect` is `{\"measure\": NAME, \"at_most\": N}`.",
            ));
        };
        return Ok(Step::Expect(Expect::AtMost {
            what: what.to_owned(),
            max,
        }));
    }
    Err(bad(
        line,
        "a step is a `cmd`, `wait_frames`, `repeat`, `measure` or `expect`.",
    ))
}

/// The steps of the scene TEXT: a line each, a blank line or one that starts with `#` is skipped.
pub fn parse(text: &str) -> villa::Result<Vec<Step>> {
    let mut steps = Vec::new();
    for (i, l) in text.lines().enumerate() {
        let l = l.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let v: Value =
            serde_json::from_str(l).map_err(|e| bad(i + 1, &format!("it is not JSON ({e}).")))?;
        steps.push(step(&v, i + 1)?);
    }
    Ok(steps)
}
