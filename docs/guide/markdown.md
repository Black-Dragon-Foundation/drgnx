# Markdown as a page

`Ctrl+K Shift+V` (`C-c m` with the Emacs keys), or Show as page in the card of commands, shows a `.md` file as a page
in the same tab, and again shows its text. The page follows the text as it is in the editor, also before you save.
`Ctrl+K V` (`C-c M`) shows the page in a tile at the right of the text, so you read it while you write. The setting
`markdown.open-as` (`text` or `page`) says how a file that you open for the first time shows.
The book button at the end of the tab row does the same as `Ctrl+K Shift+V`. Both ways keep the place, and the text
beside a page moves with it. The tab of a page has the book and "(page)" in its name.

The editor gets nothing from the network for a page: a picture shows its name and address, and HTML shows as its own
text. The page is for reading.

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
