# The text pane

A file's tab shows the file's text with line numbers and syntax colour. The user can only read it.

## Who owns what

| State | Owner | Writer |
|---|---|---|
| which files the tabs show, and each tab's place | the table in `app/src/pane.rs` | the UI thread |
| a file's text, its views, their scroll and cursors | `mynd::DocStore` | `DocStore` |
| a file's colours | one `skuggsja::Highlighter` for each document, in `mynd` | the draw of a view |
| the grammars | loaded once, on a thread (`App::load_grammars`) | nothing: read only |

`App::sync_panes` makes the table match the tabs after each change of the workbench. A tab's place is the document
`source:<tab>`; `app/chrome/window.luau` embeds the place of the group's active tab.

## Reading a file

The thread that draws never reads a file. Each read has its own thread, so a folder that does not answer stops no
other file, and the tab of such a file closes as any other. Only the files of the tabs that show are read. The answer
goes to the UI thread through a channel, and `Msg::Pane` wakes it. An answer for a file that no tab shows now is
dropped.

The file is mapped and read only (`skjal::Document::view_file`). A file with a zero byte in its first 8 KiB is not
text.

## Colours

The grammars come from the same files as the hub's (`skald::registry::grammar_paths`). A parse runs on its own pool
and wakes the UI thread when it ends. A view draws the colours only of the text that the parse read
(`Highlighter::sync` compares the buffer's `local_version`). A file above `view.highlight-above` shows no colour.

A row's text is one item for each piece of one colour (`skuggsja::highlight::segments`), with 254 pieces at most.

## Rows

A view shows one row for each line of the text. The empty place after a last newline is not a line, so it has no row
and no number. An empty file has one row, number 1.
