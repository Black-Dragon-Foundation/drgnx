# Folding and colour

## Folding

A fold hides the lines of a block under its first line. The first line stays, and ends with a summary such as
`⋯ 3 lines`.

Three commands, in the palette:

| Command | What it does |
|---|---|
| `fold.toggle` | Folds the block at the cursor with the blocks inside it. When the block is folded, it unfolds it with them. |
| `fold.all` | Folds every block of the document. |
| `fold.none` | Unfolds every block. |

The blocks come from the language's pack (its `folds.scm`), or from the indentation when the pack has none.

Folding works on a read-only document. It changes no text.

A fold belongs to a pane, not to the document: two panes on one document fold on their own. A fold stays on its lines when
you edit above it. When you edit its first line, the fold goes.

## Colour

The text of a file is coloured from its language's grammar. The first paint is plain text; the colour comes when the
parse is done, in the background. A file with no grammar installed, or a file bigger than the setting
`view.highlight-above`, shows no colour; the editor tells you why, once per session.

| Setting | Default | What it does |
|---|---|---|
| `view.highlight-above` | 52428800 | The size in bytes above which a file shows no colour (50 MiB). |

How it works: [develop/display.md](../develop/display.md).
