//! What an agent said, as the parts that a list draws one under the other: its Markdown as paragraphs, rows of a list,
//! pieces of code and lines, from the editor's one reader (`crate::markdown`). A part has a size of its own at most, so
//! a long text is many rows and only those in view are laid out. Pure.

use mynd::Ink;

use crate::markdown::{self, Block, cut_runs};
pub(super) use crate::markdown::{Runs, shown};

/// The lines of a table in a part at most.
const LINES: usize = 40;

/// A part of a text.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Part {
    /// A paragraph, a heading, or what stands beside the mark of a row in a list (empty: the row goes on), DEEP lists
    /// inside.
    Words {
        runs: Runs,
        mark: Option<String>,
        deep: u32,
    },
    Code(Vec<String>),
    Rule,
}

impl Part {
    fn plain(text: &str) -> Part {
        Part::Words {
            runs: vec![(Ink::Plain, text.to_owned())],
            mark: None,
            deep: 0,
        }
    }

    /// Whether it is a row of a list that starts with its mark.
    pub(super) fn starts_row(&self) -> bool {
        matches!(self, Part::Words { mark: Some(m), .. } if !m.is_empty())
    }
}

/// TEXT, which is no Markdown, in parts: what the user said.
pub(super) fn plain(text: &str) -> Vec<Part> {
    all_in(Ink::Plain, text)
}

/// TEXT in parts that stand out: what a finding comes to.
pub(super) fn strong(text: &str) -> Vec<Part> {
    all_in(Ink::Strong, text)
}

fn all_in(ink: Ink, text: &str) -> Vec<Part> {
    let runs = vec![(ink, text.trim_end().to_owned())];
    let cut = cut_runs(runs);
    cut.into_iter()
        .map(|runs| Part::Words {
            runs,
            mark: None,
            deep: 0,
        })
        .collect()
}

/// ROWS of a table as lines of code: each column is as wide as its widest cell.
fn in_columns(rows: &[Vec<markdown::Cell>]) -> String {
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|r| r.iter().map(markdown::Cell::words).collect())
        .collect();
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let wide = |c: usize| {
        let cells = rows.iter().filter_map(|r| r.get(c));
        cells.map(|t| t.chars().count()).max().unwrap_or(0)
    };
    let wide: Vec<usize> = (0..columns).map(wide).collect();
    let mut out = String::new();
    for row in rows {
        for (cell, wide) in row.iter().zip(&wide) {
            out.push_str(cell);
            let rest = wide + 2 - cell.chars().count();
            out.extend(std::iter::repeat_n(' ', rest));
        }
        out.truncate(out.trim_end_matches(' ').len());
        out.push('\n');
    }
    out
}

/// The Markdown TEXT in parts.
pub(super) fn parts(text: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    for row in markdown::rows(text) {
        match row.block {
            Block::Words {
                runs, mark, deep, ..
            } => parts.push(Part::Words { runs, mark, deep }),
            Block::Code { lines, .. } => parts.push(Part::Code(lines)),
            Block::Table(rows) => {
                let table = in_columns(&rows);
                let lines: Vec<String> = table.trim_end().split('\n').map(shown).collect();
                parts.extend(lines.chunks(LINES).map(|some| Part::Code(some.to_vec())));
            }
            Block::Html(lines) => parts.push(Part::plain(&lines.join("\n"))),
            Block::Picture { alt, target } => {
                parts.push(Part::plain(if alt.is_empty() { &target } else { &alt }));
            }
            Block::Rule => parts.push(Part::Rule),
        }
    }
    if parts.is_empty() && !text.trim().is_empty() {
        parts.push(Part::plain(text.trim()));
    }
    parts
}
#[cfg(test)]
mod tests {
    use super::*;

    fn words(part: &Part) -> String {
        match part {
            Part::Words { runs, mark, deep } => {
                let said: String = runs.iter().map(|(_, t)| t.as_str()).collect();
                format!("{deep}{}|{said}", mark.as_deref().unwrap_or(""))
            }
            Part::Code(lines) => lines.join("/"),
            Part::Rule => "---".to_owned(),
        }
    }

    #[test]
    fn markdown_is_a_part_for_each_paragraph_row_and_piece_of_code() {
        let text = "# Why\nThe count\nstarts in `Retry`, **always**.\n\n1. one\n2. two\n   - deep\n\n---\n```rust\nlet a;\n\tlet b;\n```\n";
        let parts = parts(text);
        let said: Vec<String> = parts.iter().map(words).collect();
        assert_eq!(
            said,
            [
                "0|Why",
                "0|The count starts in Retry, always.",
                "01.|one",
                "02.|two",
                "1\u{2022}|deep",
                "---",
                "let a;/    let b;",
            ]
        );
        let Part::Words { runs, .. } = &parts[1] else {
            panic!("{parts:?}");
        };
        let inks: Vec<Ink> = runs.iter().map(|(i, _)| *i).collect();
        assert_eq!(
            inks,
            [Ink::Plain, Ink::Code, Ink::Plain, Ink::Strong, Ink::Plain]
        );
    }

    #[test]
    fn a_table_is_columns_and_half_a_fence_is_code() {
        let table = parts("| a | long |\n|---|---|\n| bcd | e |\n");
        assert_eq!(
            table,
            [Part::Code(vec!["a    long".into(), "bcd  e".into()])]
        );
        assert_eq!(parts("```\nstill"), [Part::Code(vec!["still".into()])]);
    }

    #[test]
    fn a_long_text_is_many_parts_and_no_word_is_lost_or_cut() {
        let text = "word ".repeat(3000);
        for parts in [parts(&text), plain(&text)] {
            assert!(parts.len() > 5, "{}", parts.len());
            let mut n = 0;
            for p in &parts {
                let Part::Words { runs, .. } = p else {
                    panic!("{p:?}");
                };
                let said: String = runs.iter().map(|(_, t)| t.as_str()).collect();
                assert!(said.len() < crate::markdown::LETTERS + 20);
                assert!(said.split_whitespace().all(|w| w == "word"));
                n += said.split_whitespace().count();
            }
            assert_eq!(n, 3000);
        }
        let code = format!("```\n{}```", "x\n".repeat(100));
        assert_eq!(parts(&code).len(), 3);
    }
}
