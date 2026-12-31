# Markdown (contributors)

`app/src/markdown.rs` is the one reader of Markdown in the editor. It makes rows (`Block`), each with the lines of the
source that it came from, its quote depth and the word of a GitHub note. A row is bounded (2000 letters, 40 lines), so
a list lays out only the rows in view. It loads nothing and runs nothing: a picture and a link are words and an
address, and HTML is its own text. What an agent said (`app/src/agents/words.rs`) uses it.

## The page of a file

`app/src/markdown/page.rs` keeps one `Reading` for each tab that shows a page: its rows, its list, its selection and
the two scroll places. The rows are made from the file as the store has it, so unsaved text shows. The keys of a tile
go to the page list, never to the hidden text. A page and its text share the tab; the tab title gets ` (page)` and
the book icon (`Editor::mark_file_tabs` in `pane.rs`). With the page in a tile beside the text, the side that was
scrolled leads (`follow_readings`).

## Links

`app/src/markdown/links.rs` decides what a link does. A web or mail address goes to the system's opener with a short
list of environment values; nothing else is started. `followable` names the targets that are links at all; the others
show as words with their address. A path stays inside the project. When the words of a link name another host than it
goes to, or the host is not ASCII, the first click only tells. Tests keep the address instead of the opener
(`keep_outside`, `asked_outside`).
