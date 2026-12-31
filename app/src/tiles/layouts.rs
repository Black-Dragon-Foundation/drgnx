//! Saved layouts: the arrangement of a window's tiles, with no tab in it, under a name. The setting `tiles.layouts` is
//! their one store; each entry is `NAME=SHAPE`, where SHAPE is `t` (a tile) or `r(..)` (parts side by side) or `c(..)`
//! (parts one under the other), each part as `share:SHAPE`, the share in thousandths.

use smidja::{Axis, Origin, Shape, WorkbenchRead as _};

use crate::frame::{App, Changed};

/// The setting: the saved layouts.
const SAVED: &str = "tiles.layouts";
/// The most layouts that are kept.
const MOST: usize = 16;

fn write(shape: &Shape, out: &mut String) {
    match shape {
        Shape::Tile => out.push('t'),
        Shape::Split { axis, parts } => {
            out.push(if *axis == Axis::Row { 'r' } else { 'c' });
            out.push('(');
            for (i, (share, part)) in parts.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&format!("{:.0}:", share * 1000.0));
                write(part, out);
            }
            out.push(')');
        }
    }
}

/// The shape at the start of TEXT, and what is behind it. DEPTH bounds a text that a hand has written.
fn read(text: &str, depth: usize) -> Option<(Shape, &str)> {
    if let Some(rest) = text.strip_prefix('t') {
        return Some((Shape::Tile, rest));
    }
    let (axis, rest) = match (text.strip_prefix("r("), text.strip_prefix("c(")) {
        (Some(rest), _) => (Axis::Row, rest),
        (_, Some(rest)) => (Axis::Column, rest),
        _ => return None,
    };
    let mut rest = rest;
    let mut parts = Vec::new();
    let deeper = depth.checked_sub(1)?;
    loop {
        let (share, behind) = rest.split_once(':')?;
        let share: u16 = share.parse().ok().filter(|s| *s > 0)?;
        let (part, behind) = read(behind, deeper)?;
        parts.push((f32::from(share) / 1000.0, part));
        if let Some(behind) = behind.strip_prefix(',') {
            rest = behind;
            continue;
        }
        let behind = behind.strip_prefix(')')?;
        return (parts.len() > 1).then_some((Shape::Split { axis, parts }, behind));
    }
}

fn entry(name: &str, shape: &Shape) -> String {
    let mut out = format!("{name}=");
    write(shape, &mut out);
    out
}

/// The layouts of ENTRIES that can be read.
fn parse(entries: &[String]) -> Vec<(String, Shape)> {
    entries
        .iter()
        .filter_map(|e| {
            let (name, shape) = e.split_once('=')?;
            let (shape, rest) = read(shape, 8)?;
            rest.is_empty().then(|| (name.to_owned(), shape))
        })
        .collect()
}

impl App {
    fn saved_layouts(&self) -> villa::Result<Vec<String>> {
        self.settings().get::<Vec<String>>(SAVED)
    }

    /// The name of the layout that window OS had last.
    fn layout_of_window(&mut self, os: u64) -> Option<String> {
        let w = *self.wins.get(&os)?;
        let snap = self.workbench.snapshot(&mut self.engine);
        let draft = snap.read();
        draft.layout_name(w).map(str::to_owned)
    }

    /// Keep the arrangement of window OS under the next free name.
    pub(crate) fn save_layout(&mut self, b: &saman::Blocking, os: u64) -> villa::Result<Changed> {
        let shape = {
            let w = *self
                .wins
                .get(&os)
                .ok_or_else(|| villa::Error::invalid("There is no such window."))?;
            let snap = self.workbench.snapshot(&mut self.engine);
            snap.read().shape(w)
        }
        .ok_or_else(|| villa::Error::invalid("There is no such window."))?;
        let mut entries = self.saved_layouts()?;
        if entries.len() >= MOST {
            return Err(villa::Error::refused(format!(
                "{MOST} layouts are saved. Delete one first."
            )));
        }
        let names: Vec<String> = parse(&entries).into_iter().map(|(n, _)| n).collect();
        let name = (1..)
            .map(|n| format!("Layout {n}"))
            .find(|n| !names.contains(n))
            .unwrap_or_default();
        entries.push(entry(&name, &shape));
        self.change_setting(b, SAVED, serde_json::json!(entries))
    }

    /// Give window OS the saved layout behind the one that it had last.
    pub(crate) fn next_layout(&mut self, os: u64) -> villa::Result<Changed> {
        let saved = parse(&self.saved_layouts()?);
        if saved.is_empty() {
            return Err(villa::Error::refused("No layout is saved."));
        }
        let last = self.layout_of_window(os);
        let at = last.and_then(|n| saved.iter().position(|(x, _)| *x == n));
        let (name, shape) = &saved[at.map_or(0, |i| (i + 1) % saved.len())];
        self.intent(os, |d, w| d.reshape(w, shape, name, Origin::User).map(drop))
            .map_err(|r| villa::Error::refused(r.to_string()))?;
        self.keys_follow_tile(os);
        Ok(self.all_dirty())
    }

    /// Forget the layout that window OS had last.
    pub(crate) fn delete_layout(&mut self, b: &saman::Blocking, os: u64) -> villa::Result<Changed> {
        let last = self.layout_of_window(os);
        let mut entries = self.saved_layouts()?;
        let had = entries.len();
        entries.retain(|e| e.split_once('=').map(|(n, _)| n) != last.as_deref());
        if entries.len() == had {
            return Err(villa::Error::refused(
                "This window shows no saved layout. Go to one first.",
            ));
        }
        self.change_setting(b, SAVED, serde_json::json!(entries))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_layout_reads_as_it_was_written() {
        let shape = Shape::Split {
            axis: Axis::Row,
            parts: vec![
                (0.6, Shape::Tile),
                (
                    0.4,
                    Shape::Split {
                        axis: Axis::Column,
                        parts: vec![(0.5, Shape::Tile), (0.5, Shape::Tile)],
                    },
                ),
            ],
        };
        let line = entry("Layout 1", &shape);
        assert_eq!(line, "Layout 1=r(600:t,400:c(500:t,500:t))");
        assert_eq!(parse(&[line]), [("Layout 1".to_owned(), shape)]);
        assert_eq!(parse(&["x=r(1:t)".into(), "y=r(".into()]), []);
    }
}
