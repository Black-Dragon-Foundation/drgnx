; Adapted from queries/highlights.scm of tree-sitter-grammars/tree-sitter-properties.
; Copyright (c) 2023 ObserverOfTime. MIT: see LICENSE-queries.

; In ( ) stands a node of the parser. After @ stands the kind of text that it is.
(comment) @comment
(key) @type
(value) @string
(escape) @string.escape
["=" ":"] @operator
