//! The `lines` reader: one unit a line, `NAME DIR DEP…`, blank lines and `#` comments skipped.

use super::Unit;

/// The units TEXT lists. A line with fewer than two words is refused, with its number.
pub fn read(text: &str) -> villa::Result<Vec<Unit>> {
    let mut out = vec![];
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut w = line.split_whitespace();
        let (Some(name), Some(dir)) = (w.next(), w.next()) else {
            return Err(villa::Error::invalid(format!(
                "line {}: a unit is `NAME DIR DEP…`",
                i + 1
            )));
        };
        out.push(Unit {
            name: name.to_string(),
            dir: dir.to_string(),
            deps: w.map(String::from).collect(),
        });
    }
    Ok(out)
}
