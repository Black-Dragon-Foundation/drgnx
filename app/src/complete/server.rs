//! The rows of the language server in the list (docs/guide/completion.md): one question when the words are looked for,
//! and again while the server says that its answer is not all. A file that no server reads has none.

use mynd::Obj;
use mynd::view::{Before, Besides, ViewModel};
use runstav::methods::lsp::Item;
use serde_json::json;

use super::Row;
use crate::frame::App;
use crate::link::Msg;
use crate::lsp::Asked;

/// A question to the server of a file that has no answer yet.
pub(super) struct Question {
    pub os: u64,
    pub view: Obj<ViewModel>,
    /// The line of the word, and the column that it starts at.
    pub line: usize,
    pub column: usize,
    /// The user asked for the list.
    pub asked: bool,
    /// The rows, and whether the server has more for a longer word.
    pub got: Asked<(Vec<Row>, bool)>,
}

/// ITEM as a row of the file PATH, whose cursor is in LINE. A part of a range or an edit that is of another file or
/// does not fit is left out whole.
fn row_of(item: Item, path: &str, line: usize) -> Row {
    let from = item
        .range
        .filter(|r| r.path == path && r.line == line as u64 && r.end_line == r.line)
        .and_then(|r| usize::try_from(r.column).ok());
    let besides: Option<Vec<Besides>> = item
        .edits
        .into_iter()
        .map(|e| {
            let at = e.place;
            (at.path == path).then_some(Besides {
                line: usize::try_from(at.line).ok()?,
                column: usize::try_from(at.column).ok()?,
                end_line: usize::try_from(at.end_line).ok()?,
                end_column: usize::try_from(at.end_column).ok()?,
                text: e.text,
            })
        })
        .collect();
    Row {
        filter: item.filter.unwrap_or_else(|| item.label.clone()),
        label: item.label,
        insert: item.insert,
        detail: item.kind.or(item.detail).unwrap_or_default(),
        from,
        besides: besides.unwrap_or_default(),
        places: item.places,
    }
}

impl App {
    /// The server of the file of VIEW is asked what can be written at BEFORE; none when the hub is away.
    pub(super) fn complete_ask(
        &mut self,
        os: u64,
        view: Obj<ViewModel>,
        before: &Before,
        asked: bool,
    ) -> Option<Question> {
        let path = self.file_of_view(view)?;
        let place = json!({"line": before.line, "column": before.bytes});
        let (line, file) = (before.line, path.to_string_lossy().into_owned());
        let got = self.lsp_ask(
            "lsp/completion",
            &path,
            place,
            Msg::ServerWords,
            move |answer| {
                let rows = answer.items.into_iter();
                let rows = rows.map(|i| row_of(i, &file, line)).collect();
                (rows, answer.incomplete)
            },
        )?;
        Some(Question {
            os,
            view,
            line: before.line,
            column: super::start_of(before),
            asked,
            got,
        })
    }
}
