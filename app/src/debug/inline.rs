//! The values of the chosen frame at the ends of the lines that name them (docs/guide/debugging.md, "Values in the
//! text"). Grey text of the view: no part of the file. It is made again from what the view holds, each turn.

use std::ops::Range;

use mot::Token;
use mynd::view::Ghost;
use runstav::path_text;

use super::rows::Data;
use crate::frame::App;

/// How far above the stopped line a name is looked for, when no line names the function of the frame.
const ABOVE: usize = 100;
/// The most that one line shows.
const SHOWN: usize = 60;

fn part_of_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether LINE has NAME as a whole word.
fn names(line: &str, name: &str) -> bool {
    line.match_indices(name).any(|(at, _)| {
        !line[..at].chars().next_back().is_some_and(part_of_name)
            && !line[at + name.len()..]
                .chars()
                .next()
                .is_some_and(part_of_name)
    })
}

/// LINE, whose first char is at START, with a blank for each char in QUIET.
fn code_of(line: &str, start: usize, quiet: &[Range<usize>]) -> String {
    let chars = line.chars().enumerate();
    chars
        .map(
            |(i, c)| match quiet.iter().any(|q| q.contains(&(start + i))) {
                true => ' ',
                false => c,
            },
        )
        .collect()
}

/// The last part of a frame's name (`orbit::solve` and `Orbit.solve` are `solve`).
fn function_of(frame: &str) -> &str {
    let frame = frame.split('(').next().unwrap_or_default();
    frame.rsplit([':', '.']).next().unwrap_or_default().trim()
}

/// Whether LINE begins the function FUNCTION: its name with a `(` or a `<` after it.
fn begins(line: &str, function: &str) -> bool {
    !function.is_empty()
        && line.match_indices(function).any(|(at, _)| {
            !line[..at].chars().next_back().is_some_and(part_of_name)
                && line[at + function.len()..].starts_with(['(', '<'])
        })
}

fn cut(text: String) -> String {
    match text.char_indices().nth(SHOWN) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text,
    }
}

/// What to show for VARS in LINES, the lines of the text up to and with the stopped one, the stopped one last: each
/// variable once, at the nearest line that names it, not above the line that begins FUNCTION. Each row is the index in
/// LINES and the words.
fn placed(lines: &[String], function: &str, vars: &[(&str, &str)]) -> Vec<(usize, String)> {
    let mut left: Vec<(&str, &str)> = vars
        .iter()
        .copied()
        .filter(|(n, _)| !n.is_empty() && n.chars().all(part_of_name))
        .collect();
    let mut rows = Vec::new();
    for (at, line) in lines.iter().enumerate().rev().take(ABOVE) {
        let mut here = Vec::new();
        left.retain(|(name, value)| {
            let found = names(line, name);
            if found {
                let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
                here.push(format!("{name} = {value}"));
            }
            !found
        });
        if !here.is_empty() {
            rows.push((at, cut(here.join(", "))));
        }
        if begins(line, function) {
            break;
        }
    }
    rows
}

/// The file of the chosen frame, its line (from 1), its function, and the variables it has.
type Frame<'a> = (&'a str, u32, &'a str, Vec<(&'a str, &'a str)>);

fn chosen(data: &Data) -> Option<Frame<'_>> {
    let stop = data.session()?.stop.as_ref()?;
    let frame = stop.frames.iter().find(|f| f.id == stop.frame)?;
    let scopes = stop.scopes.iter().filter(|s| !s.expensive);
    let vars = scopes.flat_map(|s| &s.variables);
    Some((
        frame.path.as_deref()?,
        frame.line,
        function_of(&frame.name),
        vars.map(|v| (v.name.as_str(), v.value.as_str())).collect(),
    ))
}

impl App {
    /// Each turn: the views of the file of the chosen frame show its values; every other view shows none. Whether
    /// something changed on the screen.
    pub(crate) fn sync_inline_values(&mut self) -> bool {
        // one for each project that has a stopped program
        let frames: Vec<Frame<'_>> = self
            .debugger
            .values()
            .filter(|_| self.fixed.inline_values)
            .filter_map(|d| chosen(&d.data))
            .collect();
        let docs = self.docs.docs();
        let mut shown = Vec::new();
        for (path, view) in self.tab_views() {
            let name = path_text::encode(&path);
            let ghosts = frames
                .iter()
                .find(|f| f.0 == name)
                .and_then(|(_, line, function, vars)| {
                    let doc = docs.view_doc(view).ok()?;
                    let read = docs.text_doc(doc, |d| {
                        let last = (*line as usize).checked_sub(d.begins().line + 1)?;
                        let first = last.saturating_sub(ABOVE - 1);
                        let buffer = d.buffer();
                        let lines: Vec<(Range<usize>, String)> = (first..=last)
                            .map_while(|l| {
                                let at = buffer.line_chars(l)?;
                                Some((at.clone(), buffer.slice(at)))
                            })
                            .collect();
                        Some((first, lines))
                    });
                    let (first, lines) = read.ok()??;
                    // a word of a comment or of a string is no use of the variable
                    let lines: Vec<String> = lines
                        .into_iter()
                        .map(|(at, line)| code_of(&line, at.start, &docs.quiet_parts(doc, at)))
                        .collect();
                    let rows = placed(&lines, function, vars);
                    let ghost = |(at, text)| Ghost {
                        line: first + at,
                        text,
                        token: Token::Subtle,
                    };
                    Some(rows.into_iter().map(ghost).collect())
                })
                .unwrap_or_default();
            shown.push((view, ghosts));
        }
        let documents = self.docs.documents();
        shown.into_iter().fold(false, |changed, (view, ghosts)| {
            documents.set_ghosts(view, "debug", ghosts) | changed
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_value_stands_once_at_the_nearest_line_of_its_function_that_names_it() {
        let lines: Vec<String> = [
            "let step = 0;",
            "fn solve(body: Body) {",
            "    let step = 128;",
            "    let steps = body.mass;",
            "    run(step);",
        ]
        .map(str::to_owned)
        .to_vec();
        let vars = [
            ("step", "128"),
            ("body", "Body {\n  ..}"),
            ("[0]", "1"),
            ("gone", "2"),
        ];
        let rows = placed(&lines, function_of("orbit::solve"), &vars);
        assert_eq!(
            rows,
            vec![
                (4, "step = 128".to_owned()),
                (3, "body = Body { ..}".to_owned()),
            ]
        );
        // the word in a comment or a string is blanked before the look
        let line = "a(\"step\") // body";
        let code = code_of(line, 10, &[12..18, 20..27]);
        assert!(!names(&code, "step") && !names(&code, "body"), "{code}");
        let long = "x".repeat(200);
        let rows = placed(&["v".to_owned()], "", &[("v", &long)]);
        assert_eq!(rows[0].1.chars().count(), SHOWN + 1);
    }
}
