//! The worker's second way to work: the colours of one text that it keeps. It is for the grammar of another maker, so
//! the hub never parses with it: the hub sends the text once and then each edit, and asks for rows. The answer is a
//! closed form: for each row, pieces of characters with the number of a colour of [`paint::Colour`]. The hub checks each
//! number before it uses it, and the worker's process stands still between two requests ([`super::Started`]).

use super::{
    Init, Launch, Live, MAX_FRAME, MAX_TEXT, START_DEADLINE, WorkerSpec, read_frame, send,
};
use serde::{Deserialize, Serialize};
use skald::paint::{self, Colour, Layer};
use std::cell::Cell;
use std::io::{Read, Write};
use std::ops::Range;
use tree_sitter::{Language, Parser, Tree};

/// The longest part of a text in one request.
pub const MAX_PART: usize = 128 << 10;
/// The most rows one request may ask for.
pub const ROWS_MOST: usize = 1000;
/// The most coloured pieces one row may have: a row with more has none.
pub const PIECES_MOST: usize = 2000;

/// DEL bytes at byte AT of the text are replaced by INS. The edits of a request apply in their order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub at: usize,
    pub del: usize,
    pub ins: String,
}

/// The pieces of one row: (first character, characters, number of the colour), in the order they paint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub row: u32,
    pub spans: Vec<(u32, u32, u8)>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
enum Ask {
    /// A part of a new text; with LAST it is the whole of it.
    Text { id: u64, part: String, last: bool },
    Rows {
        id: u64,
        edits: Vec<Edit>,
        want: Vec<Range<u32>>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
enum Answer {
    Ready {
        abi: usize,
    },
    /// The highlight query does not compile: the text reads plain.
    NoQuery,
    Taken {
        id: u64,
    },
    Rows {
        id: u64,
        rows: Vec<Row>,
    },
    Failed {
        id: u64,
        error: String,
    },
}

/// What the worker keeps of the one text.
#[derive(Default)]
struct Text {
    /// The parts of a text that is not whole yet.
    coming: String,
    text: String,
    /// The tree of `text`, once a row was asked for; its heavy parts beside it.
    tree: Option<(Tree, Vec<Range<usize>>)>,
    /// The first byte of each row.
    starts: Vec<usize>,
}

fn starts_of(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(at, _)| at + 1))
        .collect()
}

impl Text {
    fn take(&mut self, part: &str, last: bool) -> Result<(), String> {
        if part.len() > MAX_PART || self.coming.len() + part.len() > MAX_TEXT {
            return Err("the text is over its limit".to_owned());
        }
        self.coming.push_str(part);
        if last {
            self.text = std::mem::take(&mut self.coming);
            self.starts = starts_of(&self.text);
            self.tree = None;
        }
        Ok(())
    }

    /// The tree of the text after EDITS.
    fn parsed(&mut self, parser: &mut Parser, edits: &[Edit]) -> Result<(), String> {
        let old = match self.tree.take() {
            Some((tree, heavy)) if edits.is_empty() => {
                self.tree = Some((tree, heavy));
                return Ok(());
            }
            Some((tree, _)) => Some((tree, self.text.clone())),
            None => None,
        };
        for edit in edits {
            let end = edit
                .at
                .checked_add(edit.del)
                .filter(|&end| {
                    self.text.is_char_boundary(edit.at) && self.text.is_char_boundary(end)
                })
                .ok_or_else(|| "an edit is not within the text".to_owned())?;
            if self.text.len() - edit.del + edit.ins.len() > MAX_TEXT {
                return Err("the text is over its limit".to_owned());
            }
            self.text.replace_range(edit.at..end, &edit.ins);
        }
        self.starts = starts_of(&self.text);
        let old = old.map(|(mut tree, before)| {
            tree.edit(&paint::input_edit(before.as_bytes(), self.text.as_bytes()));
            tree
        });
        // the hub ends the process when a parse takes too long
        let tree = paint::parse_until(
            parser,
            self.text.as_bytes(),
            old.as_ref(),
            &saman::Cancel::new(),
        )
        .ok_or_else(|| "the parser gave no tree".to_owned())?;
        let heavy = paint::heavy(&tree);
        self.tree = Some((tree, heavy));
        Ok(())
    }

    /// The pieces of each row of WANT that the text has.
    fn rows(&self, layer: &Layer, want: &[Range<u32>]) -> Result<Vec<Row>, String> {
        let asked: u64 = want
            .iter()
            .map(|w| u64::from(w.end.saturating_sub(w.start)))
            .sum();
        if asked > ROWS_MOST as u64 {
            return Err("too many rows".to_owned());
        }
        let Some((tree, heavy)) = &self.tree else {
            return Ok(Vec::new());
        };
        Ok(want
            .iter()
            .flat_map(Clone::clone)
            .filter_map(|row| {
                let at = usize::try_from(row).ok()?;
                let start = *self.starts.get(at)?;
                let end = self
                    .starts
                    .get(at + 1)
                    .map_or(self.text.len(), |next| next - 1);
                Some(Row {
                    row,
                    spans: self.spans(layer, tree, heavy, start..end),
                })
            })
            .collect())
    }

    fn spans(
        &self,
        layer: &Layer,
        tree: &Tree,
        heavy: &[Range<usize>],
        bytes: Range<usize>,
    ) -> Vec<(u32, u32, u8)> {
        if heavy
            .iter()
            .any(|part| part.start < bytes.end && bytes.start < part.end)
        {
            return Vec::new();
        }
        let line = &self.text[bytes.clone()];
        // the character of each byte of the row, when they are not the same
        let chars: Option<Vec<u32>> = (!line.is_ascii()).then(|| {
            let mut out = Vec::with_capacity(line.len() + 1);
            let mut n = 0;
            for c in line.chars() {
                out.resize(out.len() + c.len_utf8(), n);
                n += 1;
            }
            out.push(n);
            out
        });
        let char_of = |byte: usize| -> u32 {
            let at = byte - bytes.start;
            chars.as_ref().map_or(at as u32, |map| map[at])
        };
        let count = char_of(bytes.end) as usize;
        let mut out = Vec::new();
        let whole = layer.paint(
            tree.root_node(),
            &bytes,
            |part| &self.text.as_bytes()[part],
            (&Cell::new(0), paint::row_work(count)),
            |span, colour| {
                let (s, e) = (char_of(span.start), char_of(span.end));
                // one piece over the most is enough to know it
                if s < e && out.len() <= PIECES_MOST {
                    out.push((s, e - s, colour as u8));
                }
            },
        );
        if !whole || out.len() > PIECES_MOST {
            out.clear();
        }
        out
    }
}

/// The worker's side, from after [`Init`]: builds the query, says that it is ready and answers until R ends.
pub(super) fn serve(
    language: &Language,
    query: &str,
    r: &mut impl Read,
    w: &mut impl Write,
) -> Result<(), String> {
    let Ok(layer) = Layer::of(language, query) else {
        return send(w, &Answer::NoQuery).map_err(|e| e.to_string());
    };
    let mut parser = Parser::new();
    parser
        .set_language(language)
        .map_err(|e| format!("the grammar does not load: {e}"))?;
    let abi = language.abi_version();
    send(w, &Answer::Ready { abi }).map_err(|e| e.to_string())?;
    let mut kept = Text {
        starts: vec![0],
        ..Text::default()
    };
    while let Some(body) = read_frame(r, MAX_FRAME).map_err(|e| e.to_string())? {
        let ask: Ask = serde_json::from_slice(&body).map_err(|e| format!("a request: {e}"))?;
        let answer = match ask {
            Ask::Text { id, part, last } => match kept.take(&part, last) {
                Ok(()) => Answer::Taken { id },
                Err(error) => Answer::Failed { id, error },
            },
            Ask::Rows { id, edits, want } => match kept
                .parsed(&mut parser, &edits)
                .and_then(|()| kept.rows(&layer, &want))
            {
                Ok(rows) => Answer::Rows { id, rows },
                Err(error) => Answer::Failed { id, error },
            },
        };
        send(w, &answer).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The rows of an answer of the worker, when each number of it can be used: a row that was asked for, each at most once
/// and in order, a known colour, a piece that ends within the longest text, and not too many. Whether a piece lies
/// within its row is for the one that has the text.
fn checked(rows: Vec<Row>, want: &[Range<u32>]) -> Result<Vec<Row>, String> {
    if rows.len() > ROWS_MOST {
        return Err("the worker answered too many rows".to_owned());
    }
    let mut wanted = want.iter().flat_map(Clone::clone);
    for row in &rows {
        if !wanted.any(|w| w == row.row) {
            return Err(format!(
                "the worker answered row {}, not asked for",
                row.row
            ));
        }
        if row.spans.len() > PIECES_MOST {
            return Err(format!(
                "the worker answered too many pieces in row {}",
                row.row
            ));
        }
        for &(start, len, colour) in &row.spans {
            let end = start.checked_add(len);
            if len == 0
                || end.is_none_or(|end| end as usize > MAX_TEXT)
                || Colour::of_number(u32::from(colour)).is_none()
            {
                return Err(format!(
                    "the worker answered a piece that is none in row {}",
                    row.row
                ));
            }
        }
    }
    Ok(rows)
}

/// Why there are no colours from a worker.
fn gone(why: String) -> villa::Error {
    villa::Error::unavailable(why)
}

/// The hub's side: one worker with one text. After a failure it is over: the caller starts another.
pub struct Colours {
    live: Option<Live>,
    next: u64,
    /// About the bytes the worker's text has, for the time of a request.
    bytes: usize,
}

impl Colours {
    /// Starts a worker for the grammar of SPEC with the highlight query QUERY; none when the query does not compile.
    pub fn start(
        b: &saman::Blocking,
        launch: &dyn Launch,
        spec: &WorkerSpec,
        query: String,
    ) -> villa::Result<Option<Colours>> {
        let init = Init {
            colours: Some(query),
            ..Init::default()
        };
        let init = serde_json::to_vec(&init).map_err(|e| gone(e.to_string()))?;
        let mut live = launch
            .start_colours(b, spec)
            .and_then(Live::over)
            .map_err(gone)?;
        let first = live
            .ask(b, init, START_DEADLINE)
            .and_then(|first| match first {
                Answer::Ready { .. } => live.stand(b, true).map(|()| true),
                Answer::NoQuery => Ok(false),
                _ => {
                    Err("the worker's first word was not the one that says it is ready".to_owned())
                }
            });
        match first {
            Ok(true) => Ok(Some(Colours {
                live: Some(live),
                next: 0,
                bytes: 0,
            })),
            Ok(false) => {
                live.end();
                Ok(None)
            }
            Err(e) => {
                live.end();
                Err(gone(e))
            }
        }
    }

    /// Sends PART (at most [`MAX_PART`] bytes) of a new text; with LAST it is the whole text.
    pub fn text(&mut self, b: &saman::Blocking, part: &str, last: bool) -> villa::Result<()> {
        if part.len() > MAX_PART {
            return Err(villa::Error::invalid("the part is over its limit"));
        }
        let id = self.next;
        let ask = Ask::Text {
            id,
            part: part.to_owned(),
            last,
        };
        // the text before this one is counted too: a limit of time, not of bytes
        self.bytes = (self.bytes + part.len()).min(MAX_TEXT);
        match self.answer(b, &ask).map_err(gone)? {
            Answer::Taken { id: of } if of == id => Ok(()),
            other => Err(gone(self.over(other))),
        }
    }

    /// Applies EDITS to the text and gives the pieces of the rows of WANT.
    pub fn rows(
        &mut self,
        b: &saman::Blocking,
        edits: Vec<Edit>,
        want: &[Range<u32>],
    ) -> villa::Result<Vec<Row>> {
        let id = self.next;
        let more: usize = edits.iter().map(|e| e.ins.len()).sum();
        self.bytes = (self.bytes + more).min(MAX_TEXT);
        let ask = Ask::Rows {
            id,
            edits,
            want: want.to_vec(),
        };
        match self.answer(b, &ask).map_err(gone)? {
            Answer::Rows { id: of, rows } if of == id => checked(rows, want)
                .inspect_err(|_| self.end())
                .map_err(gone),
            other => Err(gone(self.over(other))),
        }
    }

    /// Ends the worker after an answer that is not the request's, and says why.
    fn over(&mut self, answer: Answer) -> String {
        self.end();
        // no word of the process is repeated: it is a stranger's, and it has the text
        match answer {
            Answer::Failed { .. } => "the worker says that it failed".to_owned(),
            _ => "the worker's answer is not the one asked for".to_owned(),
        }
    }

    /// Wakes the worker, sends ASK, reads its answer within the time of a parse of the text, and lets it stand still
    /// again.
    fn answer(&mut self, b: &saman::Blocking, ask: &Ask) -> Result<Answer, String> {
        let body = serde_json::to_vec(ask).map_err(|e| e.to_string())?;
        let within = paint::parse_time(self.bytes);
        let Some(live) = self.live.as_mut() else {
            return Err("the worker has ended".to_owned());
        };
        self.next += 1;
        let got = live
            .stand(b, false)
            .and_then(|()| live.ask(b, body, within))
            .and_then(|answer| live.stand(b, true).map(|()| answer));
        if got.is_err() {
            self.end();
        }
        got
    }

    pub fn end(&mut self) {
        if let Some(mut live) = self.live.take() {
            live.end();
        }
    }
}

impl Drop for Colours {
    fn drop(&mut self) {
        self.end();
    }
}

impl Live {
    /// BODY to the worker and its next answer, both within WITHIN. The reason of a failure never holds what the
    /// process wrote: it is a stranger's.
    fn ask(
        &self,
        b: &saman::Blocking,
        body: Vec<u8>,
        within: std::time::Duration,
    ) -> Result<Answer, String> {
        if self.unsolicited() {
            return Err("the worker wrote what was not asked for".to_owned());
        }
        self.send(b, body, within)?;
        match saman::recv_timeout(b, &self.replies, within) {
            Ok(Ok(body)) => serde_json::from_slice(&body)
                .map_err(|_| "the worker's answer did not read".to_owned()),
            Ok(Err(e)) => Err(format!("the worker ended: {e}")),
            Err(_) => Err(format!(
                "the worker did not answer within {} s",
                within.as_secs()
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(row: u32, spans: &[(u32, u32, u8)]) -> Row {
        Row {
            row,
            spans: spans.to_vec(),
        }
    }

    // Fault: a number of the worker is used as it came (a row that was not asked for, a row twice, a colour that is
    // none, a piece past the longest text, a sum that wraps, more pieces than the most).
    #[test]
    fn each_number_of_an_answer_is_checked_before_it_is_used() {
        let want = [2..4, 7..8];
        let good = vec![row(2, &[(0, 3, 0), (1, 1, 6)]), row(7, &[])];
        assert_eq!(checked(good.clone(), &want), Ok(good));
        let many: Vec<(u32, u32, u8)> = vec![(0, 1, 0); PIECES_MOST + 1];
        for bad in [
            vec![row(4, &[])],
            vec![row(2, &[]), row(2, &[])],
            vec![row(7, &[]), row(2, &[])],
            vec![row(2, &[(0, 1, 7)])],
            vec![row(2, &[(0, 0, 0)])],
            vec![row(2, &[(u32::MAX, 2, 0)])],
            vec![row(2, &[(MAX_TEXT as u32, 1, 0)])],
            vec![row(2, &many)],
        ] {
            assert!(checked(bad.clone(), &want).is_err(), "{bad:?}");
        }
    }

    // Fault: an answer of more rows than one request may ask for is taken.
    #[test]
    fn an_answer_of_more_than_the_most_rows_is_none() {
        let most = ROWS_MOST as u32;
        let rows = |n: u32| (0..n).map(|at| row(at, &[])).collect::<Vec<_>>();
        let asked = 0..most + 1;
        let want = std::slice::from_ref(&asked);
        assert!(checked(rows(most), want).is_ok());
        assert!(checked(rows(most + 1), want).is_err());
    }

    // Fault: an edit outside the text or within a character, or a part over the most, is taken.
    #[test]
    fn the_worker_refuses_an_edit_that_is_not_within_the_text() {
        let mut parser = Parser::new();
        for (at, del) in [(2, 0), (0, 4), (usize::MAX, 1), (4, 0)] {
            let mut kept = Text::default();
            kept.take("a\u{e9}", true).unwrap();
            let edit = Edit {
                at,
                del,
                ins: String::new(),
            };
            assert!(kept.parsed(&mut parser, &[edit]).is_err(), "{at} {del}");
        }
        assert!(
            Text::default()
                .take(&"x".repeat(MAX_PART + 1), true)
                .is_err()
        );
    }
}
