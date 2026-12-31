# Markdown as a page

`Ctrl+K Shift+V` (`C-c m` with the Emacs keys), or Show as page in the card of commands, shows a `.md` file as a page
in the same tab, and again shows its text. The page follows the text as it is in the editor, also before you save.
`Ctrl+K V` (`C-c M`) shows the page in a tile at the right of the text, so you read it while you write. The setting
`markdown.open-as` (`text` or `page`) says how a file that you open for the first time shows.
The book button at the end of the tab row does the same as `Ctrl+K Shift+V`. Both ways keep the place, and the text
beside a page moves with it. The tab of a page has the book and "(page)" in its name.

The editor gets nothing from the network for a page: a picture of the web shows its name, its address and why there is
no picture, and HTML shows as its own text. The address is a link: only a click opens it, in your browser. The page is
for reading.

## Pictures

A page shows the PNG, JPEG, GIF (its first picture) and WebP files of the project, at most as wide as the column. A
path from `/` starts at the project's folder. drgnx reads a picture only when its file, after all links are followed,
is in the project (with no project: in the folder of the page's file or below), is not private, and has at most 32 MB
and 40 million pixels. Else its row says why. Only the pictures in view stay in memory, and a picture whose file changes
is read again. When the hub does not answer, the row says that drgnx cannot check the picture, and it is read when the
hub is back.

- **Select and copy:** drag over the words; `Ctrl+C` copies them as read, `Ctrl+A` takes the whole page. A selection
  starts in the words, a heading or a table's cell; code is copied when a selection goes over it, or with the Copy
  button above the block.
- **Links:** a click follows a link, also in a heading or a table. A web or mail address goes to your browser and a notice shows the address. When
  the words of a link name another host than it goes to, or the host has letters that are not ASCII, the first click
  only tells you and the second one opens it. A path opens the file in drgnx, at its line for `#L12`; a link does not
  leave the project, and no file is started. `#heading` goes to a heading of the same page. Other kinds of address
  are only words.
- **Edit here:** `Enter`, or Edit here in the card of commands, opens the text at the selected row (else the row at
  the top), in the tile beside when it is there.
